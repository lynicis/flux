use super::{Suite, process};
use anyhow::Result;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

type Durations = BTreeMap<PathBuf, u64>;

pub(super) fn run(
    suites: &[Suite],
    workers: Option<usize>,
    root: &Path,
    state: &Path,
    verbose: bool,
    execute: impl Fn(&Suite, &Path) -> Option<Duration> + Sync,
) -> Result<()> {
    let path = state.join("durations.json");
    let previous = read_durations(&path);
    let mut ordered = suites
        .iter()
        .map(|suite| {
            let path = suite.path.strip_prefix(root)?;
            Ok((
                Reverse(previous.get(path).copied().unwrap_or(0)),
                path,
                suite,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    ordered.sort_unstable_by_key(|&(duration, path, _)| (duration, path));
    let workers = workers
        .unwrap_or_else(|| thread::available_parallelism().map_or(1, |cpus| cpus.get().min(16)));
    let next = AtomicUsize::new(0);
    let run_worker = || {
        let mut completed = Vec::new();
        while process::check(None).is_ok() {
            let Some(&(_, relative, suite)) = ordered.get(next.fetch_add(1, Ordering::Relaxed))
            else {
                break;
            };
            if let Some(elapsed) = execute(suite, relative) {
                completed.push((relative, elapsed.as_millis().try_into().unwrap_or(u64::MAX)));
            }
        }
        completed
    };
    let completed = thread::scope(|scope| -> Result<Vec<_>> {
        let mut threads = Vec::new();
        for _ in 1..workers.min(ordered.len()) {
            threads.push(thread::Builder::new().spawn_scoped(scope, run_worker)?);
        }
        let mut completed = run_worker();
        for worker in threads {
            completed.extend(
                worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("Flutter suite worker thread panicked"))?,
            );
        }
        Ok(completed)
    })?;
    if !completed.is_empty()
        && let Err(error) = merge_durations(root, state, &path, completed)
        && verbose
    {
        eprintln!("flux: could not record Flutter test durations: {error:#}");
    }
    Ok(())
}

fn read_durations(path: &Path) -> Durations {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn merge_durations(
    root: &Path,
    state: &Path,
    path: &Path,
    completed: Vec<(&Path, u64)>,
) -> Result<()> {
    let guard = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state.join("durations.lock"))?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        process::check(Some(deadline))?;
        match guard.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) => thread::sleep(process::POLL),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
    let mut durations = read_durations(path);
    durations.retain(|path, _| {
        !path.as_os_str().is_empty()
            && path
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
            && root.join(path).is_file()
    });
    durations.extend(
        completed
            .into_iter()
            .map(|(path, elapsed)| (path.to_owned(), elapsed)),
    );
    crate::cache::atomic_write(path, serde_json::to_vec(&durations)?)
}
