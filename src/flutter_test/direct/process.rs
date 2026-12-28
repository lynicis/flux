use crate::flutter_test::{
    cancellation::Cancellation,
    launch::{BUNDLE, COMPILER, Gate},
};
use anyhow::{Context, Result, ensure};
use std::cell::RefCell;
use std::io;
#[cfg(windows)]
use std::os::windows::{
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::CommandExt,
};
use std::process::{Child, Command, ExitStatus};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) const POLL: Duration = Duration::from_millis(10);

type RemoteCheck = Box<dyn FnMut() -> Result<()>>;

thread_local! {
    // Compiler pipe polling and SDK waits use the same cancellation checkpoint.
    static PREPARATION: RefCell<Option<Arc<Gate>>> = const { RefCell::new(None) };
    static REMOTE_CHECK: RefCell<Option<RemoteCheck>> = const { RefCell::new(None) };
}

pub(super) fn with_remote_check<T>(
    check: impl FnMut() -> Result<()> + 'static,
    work: impl FnOnce() -> T,
) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            REMOTE_CHECK.with(|slot| slot.replace(None));
        }
    }
    REMOTE_CHECK.with(|slot| slot.replace(Some(Box::new(check))));
    let _reset = Reset;
    work()
}

pub(super) fn prepare<T: Send, U>(
    gate: &Arc<Gate>,
    compile: impl FnOnce() -> Result<T> + Send,
    bundle: impl FnOnce() -> Result<U>,
) -> Result<(T, U)> {
    fn branch<T>(gate: &Arc<Gate>, id: u8, work: impl FnOnce() -> Result<T>) -> Result<T> {
        PREPARATION.with(|slot| slot.replace(Some(Arc::clone(gate))));
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                PREPARATION.with(|slot| slot.replace(None));
            }
        }
        let _reset = Reset;
        let result = (|| {
            check(None)?;
            work()
        })();
        if result.is_err() {
            gate.failure(id);
        }
        result
    }

    std::thread::scope(|scope| {
        let compiler = std::thread::Builder::new()
            .name("flux-test-compiler".into())
            .spawn_scoped(scope, move || branch(gate, COMPILER, compile))
            .context("starting Test Bootstrap preparation")?;
        let bundle = branch(gate, BUNDLE, bundle);
        let compiler = compiler
            .join()
            .map_err(|_| anyhow::anyhow!("Test Bootstrap preparation panicked"))?;
        Cancellation::check()?;
        // Keep the initiating diagnostic, not the interruption reported by its sibling.
        if gate.failed_branch() == BUNDLE {
            let bundle = bundle?;
            Ok((compiler?, bundle))
        } else {
            Ok((compiler?, bundle?))
        }
    })
}

pub(super) fn check(deadline: Option<Instant>) -> Result<()> {
    Cancellation::check()?;
    REMOTE_CHECK.with(|slot| slot.borrow_mut().as_mut().map_or(Ok(()), |check| check()))?;
    ensure!(
        PREPARATION.with(|slot| slot
            .borrow()
            .as_ref()
            .is_none_or(|gate| gate.failed_branch() == 0)),
        "parallel Flutter preparation was cancelled"
    );
    ensure!(
        deadline.is_none_or(|time| Instant::now() < time),
        "SDK operation timed out"
    );
    Ok(())
}

pub(in crate::flutter_test) struct Process {
    pub child: Child,
    #[cfg(windows)]
    job: Job,
}

impl Process {
    pub(super) fn spawn(command: &mut Command) -> Result<Self> {
        Self::spawn_at(command, None, false)
    }

    pub(super) fn spawn_project(command: &mut Command, gate: &Gate) -> Result<Self> {
        Self::spawn_at(command, Some(gate), false)
    }

    pub(super) fn spawn_build_hook(command: &mut Command) -> Result<Self> {
        PREPARATION.with(|slot| {
            let gate = slot.borrow();
            let gate = gate
                .as_deref()
                .context("build hook launched outside preparation")?;
            Self::spawn_project(command, gate)
        })
    }

    #[cfg(windows)]
    pub(in crate::flutter_test) fn delegate(
        command: &mut Command,
        interrupted: impl Fn() -> bool,
    ) -> Result<ExitStatus> {
        use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};

        let mut process = Self::spawn_at(command, None, true)?;
        let mut status = None;
        let mut deadline = None;
        loop {
            if status.is_none() {
                status = process.child.try_wait()?;
            }
            if let Some(status) = status
                && process.job.active()? == 0
            {
                return Ok(status);
            }
            if status.is_some() || interrupted() {
                let stop = deadline.get_or_insert_with(|| {
                    // SAFETY: the launcher was created as its own console group.
                    unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, process.child.id()) };
                    Instant::now() + Duration::from_secs(1)
                });
                if Instant::now() >= *stop {
                    process.job.terminate()?;
                }
            }
            std::thread::sleep(POLL);
        }
    }

    fn spawn_at(
        command: &mut Command,
        gate: Option<&Gate>,
        #[cfg_attr(not(windows), allow(unused_variables))] delegated: bool,
    ) -> Result<Self> {
        check(None)?;
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(command, 0);
        #[cfg(windows)]
        let job = {
            use windows_sys::Win32::System::Threading::{
                CREATE_NEW_PROCESS_GROUP, CREATE_SUSPENDED,
            };
            command.creation_flags(
                CREATE_SUSPENDED
                    | if delegated {
                        CREATE_NEW_PROCESS_GROUP
                    } else {
                        0
                    },
            );
            Job::new()?
        };
        if let Some(gate) = gate {
            gate.project_launch()?;
            check(None)?;
        }
        let child = command
            .spawn()
            .with_context(|| format!("starting {}", command.get_program().display()))?;
        #[cfg(windows)]
        let child = job
            .attach(child)
            .context("assigning SDK child to a Windows job")?;
        let process = Self {
            child,
            #[cfg(windows)]
            job,
        };
        #[cfg(windows)]
        {
            check(None)?;
            resume_primary_thread(process.child.id()).context("resuming the Windows SDK child")?;
        }
        Ok(process)
    }

    pub(super) fn wait(&mut self, deadline: Instant) -> Result<ExitStatus> {
        self.wait_until(Some(deadline))
    }

    pub(super) fn wait_until(&mut self, deadline: Option<Instant>) -> Result<ExitStatus> {
        loop {
            check(deadline)?;
            if let Some(status) = self.child.try_wait()? {
                return Ok(status);
            }
            std::thread::sleep(POLL);
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let group = self.child.id() as libc::pid_t;
            // SAFETY: this child's positive PID identifies the dedicated process group.
            unsafe { libc::killpg(group, libc::SIGKILL) };
            let _ = self.child.wait();
            loop {
                #[cfg(target_os = "linux")]
                // SAFETY: reap only adopted descendants in this process group.
                while unsafe { libc::waitpid(-group, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
                // SAFETY: signal zero only checks whether the dedicated group still exists.
                if unsafe { libc::killpg(group, 0) } == -1
                    && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                {
                    break;
                }
                std::thread::sleep(POLL);
            }
        }
        #[cfg(windows)]
        {
            if self.job.terminate().is_err() {
                let _ = self.child.kill();
            }
            let _ = self.child.wait();
            while self.job.active().is_ok_and(|count| count != 0) {
                std::thread::sleep(POLL);
            }
        }
    }
}

#[cfg(windows)]
struct Job(OwnedHandle);

#[cfg(windows)]
impl Job {
    fn new() -> io::Result<Self> {
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        // SAFETY: null arguments request an unnamed job with default security attributes.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateJobObjectW returned a fresh, owned handle.
        let job = Self(unsafe { OwnedHandle::from_raw_handle(handle) });
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the buffer contains the type and size required for extended job limits.
        if unsafe {
            SetInformationJobObject(
                job.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    fn attach(&self, mut child: Child) -> io::Result<Child> {
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        // SAFETY: both handles are owned and live, and the child has not run yet.
        if unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(child)
    }

    fn terminate(&self) -> io::Result<()> {
        // SAFETY: this handle uniquely refers to the job for this SDK child.
        if unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0.as_raw_handle(), 1)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn active(&self) -> io::Result<u32> {
        use windows_sys::Win32::System::JobObjects::{
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JobObjectBasicAccountingInformation,
            QueryInformationJobObject,
        };

        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: the buffer has the type and size required for this job query.
        if unsafe {
            QueryInformationJobObject(
                self.0.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(info.ActiveProcesses)
    }
}

#[cfg(windows)]
fn resume_primary_thread(pid: u32) -> Result<()> {
    use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessIdOfThread, OpenThread, ResumeThread, THREAD_QUERY_LIMITED_INFORMATION,
        THREAD_SUSPEND_RESUME,
    };

    // Stable Rust keeps the primary thread handle private. Find the only thread of the
    // new suspended process; refuse to run the child if its initial thread is ambiguous.
    // SAFETY: requesting a system thread snapshot takes no pointers.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: the successful snapshot call returned an owned handle.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let size = size_of::<THREADENTRY32>() as u32;
    let mut entry = THREADENTRY32 {
        dwSize: size,
        ..Default::default()
    };
    let mut thread_id = None;
    // SAFETY: the snapshot is live and each call receives the correctly sized output buffer.
    unsafe {
        let mut found = Thread32First(snapshot.as_raw_handle(), &raw mut entry);
        while found != 0 {
            if entry.dwSize >= size && entry.th32OwnerProcessID == pid {
                ensure!(
                    thread_id.replace(entry.th32ThreadID).is_none(),
                    "suspended SDK child has multiple threads"
                );
            }
            entry.dwSize = size;
            found = Thread32Next(snapshot.as_raw_handle(), &raw mut entry);
        }
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(error.into());
    }
    let thread_id = thread_id.context("suspended SDK child has no primary thread")?;
    // SAFETY: opening the thread by ID takes no pointers.
    let thread = unsafe {
        OpenThread(
            THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            thread_id,
        )
    };
    if thread.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: OpenThread returned a fresh, owned handle.
    let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
    // SAFETY: the live handle has query and resume rights; verify ownership before resuming.
    unsafe {
        ensure!(
            GetProcessIdOfThread(thread.as_raw_handle()) == pid,
            "SDK thread ownership changed"
        );
        match ResumeThread(thread.as_raw_handle()) {
            1 => Ok(()),
            u32::MAX => Err(io::Error::last_os_error().into()),
            _ => anyhow::bail!("unexpected suspend count for SDK child"),
        }
    }
}
