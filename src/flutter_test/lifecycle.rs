use anyhow::{Context, Result, bail};
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};

pub(super) fn state_dir(root: &Path) -> PathBuf {
    root.join(".dart_tool/flux_test")
}

pub(crate) fn stop_daemon(root: &Path) -> Result<()> {
    super::direct::daemon::stop(root)
        .context("cannot confirm Compiler Daemon shutdown; nothing cleaned")
}

pub(crate) fn project_guard(root: &Path, exclusive: bool) -> Result<File> {
    let root = root.canonicalize().context("resolving project directory")?;
    let path = root.join(".flux-test.lock");
    let guard = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    let acquired = if exclusive {
        guard.try_lock()
    } else {
        guard.try_lock_shared()
    };
    match acquired {
        Ok(()) => Ok(guard),
        Err(TryLockError::WouldBlock) if exclusive => {
            bail!(
                "Flutter tests or another cleanup are active. Retry `flux clean` after they finish."
            )
        }
        Err(TryLockError::WouldBlock) => {
            bail!("Project cleanup is active. Retry after it finishes.")
        }
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("locking {}", path.display()))
        }
    }
}
