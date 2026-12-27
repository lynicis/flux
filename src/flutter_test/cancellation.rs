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
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;

            command.creation_flags(CREATE_NEW_PROCESS_GROUP);
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("running flutter test via {}", launcher.display()))?;
        let status = wait(&mut child).context("waiting for flutter test")?;
        Self::check()?;
        Ok(status)
    }

    fn check() -> Result<()> {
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

fn interrupt(child: &Child) {
    #[cfg(unix)]
    // SAFETY: the launcher is our child and has not yet been reaped.
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGINT);
    }
    #[cfg(windows)]
    // SAFETY: the launcher's process ID is also its console process group ID.
    unsafe {
        use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};

        GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, child.id());
    }
}
