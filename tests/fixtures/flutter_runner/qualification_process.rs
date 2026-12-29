#[cfg(unix)]
use anyhow::Context;
use anyhow::{Result, ensure};
use std::collections::BTreeMap;

pub struct Process {
    pub parent: u32,
    #[cfg(unix)]
    rss_kib: u64,
}

pub type Snapshot = BTreeMap<u32, Process>;

#[cfg(unix)]
pub fn snapshot() -> Result<Snapshot> {
    let result = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,rss=,stat="])
        .output()?;
    ensure!(result.status.success(), "ps could not enumerate processes");
    std::str::from_utf8(&result.stdout)?
        .lines()
        .filter(|line| !line.trim().is_empty())
        .try_fold(BTreeMap::new(), |mut processes, line| {
            let mut columns = line.split_ascii_whitespace();
            let pid = columns.next().context("missing pid")?.parse()?;
            let parent = columns.next().context("missing parent pid")?.parse()?;
            let rss_kib = columns.next().context("missing process RSS")?.parse()?;
            let state = columns.next().context("missing process state")?;
            if !state.starts_with('Z') {
                processes.insert(pid, Process { parent, rss_kib });
            }
            Ok(processes)
        })
}

#[cfg(unix)]
pub fn rss(_: u32, process: &Process) -> Result<u64> {
    Ok(process.rss_kib * 1024)
}

#[cfg(windows)]
pub fn snapshot() -> Result<Snapshot> {
    use std::{io, mem::size_of};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::*,
    };
    // SAFETY: All calls receive the acquired snapshot handle and one initialized, sized entry.
    unsafe {
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        ensure!(
            handle != INVALID_HANDLE_VALUE,
            "acquiring process snapshot: {}",
            io::Error::last_os_error()
        );
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut processes = BTreeMap::new();
        let mut ok = Process32FirstW(handle, &mut entry);
        while ok != 0 {
            processes.insert(
                entry.th32ProcessID,
                Process {
                    parent: entry.th32ParentProcessID,
                },
            );
            ok = Process32NextW(handle, &mut entry);
        }
        let error = io::Error::last_os_error();
        CloseHandle(handle);
        ensure!(
            error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32),
            "iterating process snapshot: {error}"
        );
        Ok(processes)
    }
}

#[cfg(windows)]
pub fn rss(pid: u32, _: &Process) -> Result<u64> {
    use std::{io, mem::size_of};
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::{
            ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
    };
    // SAFETY: The handle is acquired for this PID and closed after querying an initialized buffer.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        ensure!(
            !handle.is_null(),
            "opening process {pid}: {}",
            io::Error::last_os_error()
        );
        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        let ok = K32GetProcessMemoryInfo(handle, &mut counters, counters.cb);
        let error = io::Error::last_os_error();
        CloseHandle(handle);
        ensure!(ok != 0, "querying process RSS for {pid}: {error}");
        Ok(counters.WorkingSetSize as u64)
    }
}
