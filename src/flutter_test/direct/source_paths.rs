use anyhow::{Result, ensure};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

pub(super) fn record_route(
    path: &Path,
    canonical: &Path,
    route: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    for dir in canonical.ancestors().skip(1) {
        if route.contains(dir) {
            break;
        }
        route.insert(dir.to_owned());
    }
    if !cfg!(windows) && path == canonical {
        return Ok(());
    }

    fn walk(
        path: &Path,
        resolved: &mut PathBuf,
        route: &mut BTreeSet<PathBuf>,
        depth: u8,
    ) -> Result<()> {
        ensure!(depth <= 40, "too many nested compiler dependency links");
        #[cfg(windows)]
        ensure!(
            path.is_absolute()
                || (!path.has_root()
                    && !matches!(path.components().next(), Some(Component::Prefix(_)))),
            "compiler dependency link has an ambiguous Windows root"
        );
        for component in path.components() {
            match component {
                Component::Prefix(_) => {
                    resolved.clear();
                    resolved.push(component);
                    continue;
                }
                Component::RootDir | Component::Normal(_) => resolved.push(component),
                Component::CurDir => continue,
                Component::ParentDir => {
                    // On Unix, `..` applies after following links, not to the link's spelling.
                    #[cfg(windows)]
                    anyhow::bail!("cannot verify Windows dependency link with parent traversal");
                    #[cfg(not(windows))]
                    {
                        resolved.pop();
                        continue;
                    }
                }
            }
            let meta = fs::symlink_metadata(&resolved)?;
            let link = meta.is_symlink();
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt as _;
                use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

                ensure!(
                    link || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                    "unrecognized reparse point in Flutter compiler dependency"
                );
            }
            if (link || meta.is_dir()) && !route.contains(resolved.as_path()) {
                route.insert(resolved.clone());
            }
            if link {
                let target = fs::read_link(&resolved)?;
                resolved.pop();
                walk(&target, resolved, route, depth + 1)?;
            }
        }
        Ok(())
    }

    let mut resolved = PathBuf::new();
    walk(path, &mut resolved, route, 0)?;
    ensure!(
        resolved.canonicalize()? == canonical,
        "Flutter compiler dependency moved during compilation"
    );
    Ok(())
}

#[cfg(unix)]
pub(super) fn changed_at(path: &Path) -> Result<SystemTime> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path)?;
    let nanos = i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec());
    let elapsed = Duration::from_nanos(nanos.unsigned_abs().try_into()?);
    Ok(if nanos >= 0 {
        SystemTime::UNIX_EPOCH + elapsed
    } else {
        SystemTime::UNIX_EPOCH - elapsed
    })
}

#[cfg(windows)]
pub(super) fn changed_at(path: &Path) -> Result<SystemTime> {
    use anyhow::Context as _;
    use std::mem::{MaybeUninit, size_of};
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FileBasicInfo,
        GetFileInformationByHandleEx,
    };
    let handle = fs::File::options()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut info = MaybeUninit::<FILE_BASIC_INFO>::uninit();
    // SAFETY: handle is live and info has the size and alignment required by FileBasicInfo.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileBasicInfo,
            info.as_mut_ptr().cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: success initialized the FILE_BASIC_INFO.
    let ticks = unsafe { info.assume_init() }.ChangeTime;
    let unix_ticks = ticks - 116_444_736_000_000_000;
    let nanos = unix_ticks
        .unsigned_abs()
        .checked_mul(100)
        .context("invalid compiler input change time")?;
    let elapsed = Duration::from_nanos(nanos);
    Ok(if unix_ticks >= 0 {
        SystemTime::UNIX_EPOCH + elapsed
    } else {
        SystemTime::UNIX_EPOCH - elapsed
    })
}
