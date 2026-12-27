use crate::scripts::ScriptExit;
use anyhow::{Context, Result};
use std::io;
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

pub(super) struct Cancellation {
    #[cfg(unix)]
    previous: libc::sigaction,
}

impl Cancellation {
    pub(super) fn install() -> io::Result<Self> {
        INTERRUPTED.store(false, Ordering::Relaxed);
        #[cfg(unix)]
        {
            extern "C" fn on_interrupt(_: libc::c_int) {
                INTERRUPTED.store(true, Ordering::Relaxed);
            }
            // SAFETY: sigaction is initialized, and the callback only accesses a lock-free atomic.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = on_interrupt as *const () as libc::sighandler_t;
                libc::sigemptyset(&mut action.sa_mask);
                let mut previous = std::mem::MaybeUninit::uninit();
                if libc::sigaction(libc::SIGINT, &action, previous.as_mut_ptr()) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Self {
                    previous: previous.assume_init(),
                })
            }
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;

            // SAFETY: the callback has the expected ABI and lives for the duration of the process.
            if unsafe { SetConsoleCtrlHandler(Some(on_console_interrupt), 1) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {})
        }
    }

    pub(super) fn run(&self, command: &mut Command, launcher: &Path) -> Result<ExitStatus> {
        Self::check()?;
        #[cfg(target_os = "linux")]
        let _subreaper = Subreaper::install().context("adopting orphaned Flutter descendants")?;
        #[cfg(unix)]
        let _foreground = TerminalForeground::configure(command);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;

            command.creation_flags(CREATE_NEW_PROCESS_GROUP);
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("running flutter test via {}", launcher.display()))?;
        #[cfg(unix)]
        _foreground.join(&child);
        let status = wait(&mut child).context("waiting for flutter test")?;
        Self::check()?;
        Ok(status)
    }

    pub(super) fn check() -> Result<()> {
        if INTERRUPTED.load(Ordering::Relaxed) {
            return Err(ScriptExit(130).into());
        }
        Ok(())
    }
}

impl Drop for Cancellation {
    fn drop(&mut self) {
        #[cfg(unix)]
        // SAFETY: previous was initialized by sigaction when this handler was installed.
        unsafe {
            libc::sigaction(libc::SIGINT, &self.previous, std::ptr::null_mut());
        }
        #[cfg(windows)]
        // SAFETY: remove the same process-lifetime callback that was installed above.
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleCtrlHandler(
                Some(on_console_interrupt),
                0,
            );
        }
    }
}

#[cfg(windows)]
extern "system" fn on_console_interrupt(event: u32) -> windows_sys::core::BOOL {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT};

    if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        INTERRUPTED.store(true, Ordering::Relaxed);
        return 1;
    }
    0
}

#[cfg(unix)]
fn wait(child: &mut Child) -> io::Result<ExitStatus> {
    let group = child.id() as libc::pid_t;
    // SAFETY: the launcher was spawned in its own group, with this positive PID as its ID.
    let signal_group = |signal| unsafe { libc::killpg(group, signal) };
    let mut result = None;
    let mut deadline = None;
    loop {
        if result.is_none() {
            result = match child.try_wait() {
                Ok(status) => status.map(Ok),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => None,
                Err(error) => {
                    leave_child_group();
                    signal_group(libc::SIGKILL);
                    let _ = child.wait();
                    Some(Err(error))
                }
            };
        }
        if let Some(status) = result.take() {
            #[cfg(target_os = "linux")]
            // SAFETY: the launcher was already reaped; only adopted children in this group match.
            while unsafe { libc::waitpid(-group, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
            if signal_group(0) == -1
                && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return status;
            }
            result = Some(status);
        }
        if result.is_some() || INTERRUPTED.load(Ordering::Relaxed) {
            let deadline = deadline.get_or_insert_with(|| {
                leave_child_group();
                signal_group(libc::SIGINT);
                Instant::now() + Duration::from_secs(1)
            });
            if Instant::now() >= *deadline {
                signal_group(libc::SIGKILL);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Moves Flux out of the delegated group so group-wide SIGKILL cannot kill it.
#[cfg(unix)]
fn leave_child_group() {
    // SAFETY: setpgid(0, 0) makes Flux its own group leader; joining a group
    // first is not required, and failure only repeats an earlier exit.
    unsafe {
        let _ = libc::setpgid(0, 0);
    }
}

#[cfg(unix)]
struct TerminalForeground(Option<libc::pid_t>);

#[cfg(unix)]
impl TerminalForeground {
    fn configure(command: &mut Command) -> Self {
        use std::os::unix::process::CommandExt;

        command.process_group(0);
        // SAFETY: these calls only query the foreground and current process groups.
        let (own, foreground) = unsafe { (libc::getpgrp(), libc::tcgetpgrp(libc::STDIN_FILENO)) };
        if foreground != own {
            return Self(None);
        }
        // SAFETY: the callback uses only async-signal-safe operations after fork.
        unsafe {
            command.pre_exec(|| Self::set(libc::getpgrp()));
        }
        Self(Some(own))
    }

    /// Joins the delegated group once it exists, so the terminal's Ctrl+C
    /// reaches Flux as well as the launcher it already gave the foreground.
    fn join(&self, child: &Child) {
        if self.0.is_none() {
            return;
        }
        // SAFETY: setpgid(0, group) joins a live group of this session; if the
        // launcher already exited, Flux keeps draining without the terminal.
        unsafe {
            let _ = libc::setpgid(0, child.id() as libc::pid_t);
        }
    }

    fn set(group: libc::pid_t) -> io::Result<()> {
        // SAFETY: block SIGTTOU around tcsetpgrp so the background caller is not stopped.
        unsafe {
            let mut mask = std::mem::zeroed();
            let mut previous = std::mem::zeroed();
            libc::sigemptyset(&mut mask);
            libc::sigaddset(&mut mask, libc::SIGTTOU);
            let error = libc::pthread_sigmask(libc::SIG_BLOCK, &mask, &mut previous);
            if error != 0 {
                return Err(io::Error::from_raw_os_error(error));
            }
            let result = if libc::tcsetpgrp(libc::STDIN_FILENO, group) == -1 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            };
            libc::pthread_sigmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut());
            result
        }
    }
}

#[cfg(unix)]
impl Drop for TerminalForeground {
    fn drop(&mut self) {
        if let Some(group) = self.0 {
            let _ = Self::set(group);
        }
    }
}

// Without a subreaper, a Linux container's PID 1 may leave orphaned zombies
// in the group indefinitely, preventing Flux from confirming that it drained.
#[cfg(target_os = "linux")]
pub(super) struct Subreaper(libc::c_int);

#[cfg(target_os = "linux")]
impl Subreaper {
    pub(super) fn install() -> io::Result<Self> {
        let mut previous: libc::c_int = 0;
        // SAFETY: PR_GET_CHILD_SUBREAPER writes one int; PR_SET takes an unsigned long.
        unsafe {
            if libc::prctl(libc::PR_GET_CHILD_SUBREAPER, &raw mut previous) == -1
                || libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1 as libc::c_ulong) == -1
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Self(previous))
    }
}

#[cfg(target_os = "linux")]
impl Drop for Subreaper {
    fn drop(&mut self) {
        // SAFETY: restore the original subreaper flag.
        unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, self.0 as libc::c_ulong) };
    }
}

#[cfg(windows)]
fn wait(child: &mut Child) -> io::Result<ExitStatus> {
    let mut deadline = None;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
        if INTERRUPTED.load(Ordering::Relaxed) {
            let deadline = deadline.get_or_insert_with(|| {
                interrupt(child);
                Instant::now() + Duration::from_secs(1)
            });
            if Instant::now() >= *deadline {
                let _ = child.kill();
                return child.wait();
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(windows)]
fn interrupt(child: &Child) {
    // SAFETY: the launcher's process ID is also its console process group ID.
    unsafe {
        use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};

        GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, child.id());
    }
}
