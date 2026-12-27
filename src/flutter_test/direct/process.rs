use crate::flutter_test::cancellation::Cancellation;
use anyhow::{Context, Result, ensure};
use std::io;
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

pub(super) const POLL: Duration = Duration::from_millis(10);

pub(super) fn check(deadline: Option<Instant>) -> Result<()> {
    Cancellation::check()?;
    ensure!(
        deadline.is_none_or(|time| Instant::now() < time),
        "SDK operation timed out"
    );
    Ok(())
}

pub(super) struct Process {
    pub child: Child,
    #[cfg(target_os = "linux")]
    _subreaper: crate::flutter_test::cancellation::Subreaper,
    #[cfg(windows)]
    job: Job,
}

impl Process {
    pub(super) fn spawn(command: &mut Command) -> Result<Self> {
        check(None)?;
        #[cfg(target_os = "linux")]
        let subreaper = crate::flutter_test::cancellation::Subreaper::install()?;
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(command, 0);
        #[cfg(windows)]
        let job = Job::new()?;
        let child = command
            .spawn()
            .with_context(|| format!("starting {}", command.get_program().display()))?;
        #[cfg(windows)]
        let child = job
            .attach(child)
            .context("assigning SDK child to a Windows job")?;
        Ok(Self {
            child,
            #[cfg(target_os = "linux")]
            _subreaper: subreaper,
            #[cfg(windows)]
            job,
        })
    }

    pub(super) fn wait(&mut self, deadline: Instant) -> Result<ExitStatus> {
        loop {
            check(Some(deadline))?;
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
struct Job(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Job {
    fn new() -> io::Result<Self> {
        use windows_sys::Win32::System::JobObjects::CreateJobObjectW;
        // SAFETY: null arguments request an unnamed job with default security attributes.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(handle))
        }
    }

    fn attach(&self, mut child: Child) -> io::Result<Child> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        // SAFETY: both handles are owned and live.
        if unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(child)
    }

    fn terminate(&self) -> io::Result<()> {
        // SAFETY: this handle uniquely refers to the job for this SDK child.
        if unsafe { windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0, 1) } == 0 {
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
                self.0,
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
impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: release our owned job handle exactly once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}
