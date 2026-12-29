use super::{Library, cache, file_digest, process};
use crate::flutter_test::direct::bundle::Unsupported;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const SIGN: [&str; 4] = ["--force", "--sign", "-", "--timestamp=none"];

pub(super) struct Tools {
    xcrun: PathBuf,
    pub(super) identity: cache::Fingerprint,
}

impl Tools {
    pub(super) fn discover(root: &Path, scratch: &Path) -> Result<Self> {
        let missing = || Unsupported("Apple native installation tools are unavailable");
        let path = std::env::var_os("PATH").ok_or_else(missing)?;
        let xcrun = std::env::split_paths(&path)
            .map(|dir| root.join(dir).join("xcrun"))
            .find(|path| path.is_file())
            .ok_or_else(missing)?;
        let mut digest = Sha256::new_with_prefix(serde_json::to_vec(&SIGN)?);
        fingerprint(&mut digest, &xcrun)?;
        for key in ["DEVELOPER_DIR", "TOOLCHAINS", "SDKROOT"] {
            feed(
                &mut digest,
                std::env::var_os(key)
                    .as_deref()
                    .unwrap_or_default()
                    .as_encoded_bytes(),
            );
        }
        let locate = |args: &[&str]| -> Result<PathBuf> {
            let (status, stdout, stderr) = run(
                &xcrun,
                root,
                scratch,
                args,
                Instant::now() + Duration::from_secs(5),
            )?;
            let path = PathBuf::from(stdout.trim_end_matches(['\n', '\r']));
            if !status.success() || !path.is_absolute() {
                return Err(
                    anyhow::Error::new(missing()).context(format!("xcrun {args:?}: {stderr}"))
                );
            }
            Ok(path)
        };
        for tool in ["lipo", "otool", "install_name_tool", "codesign"] {
            let path = locate(&["--find", tool])?;
            if !path.is_file() {
                return Err(
                    anyhow::Error::new(missing()).context(format!("missing {}", path.display()))
                );
            }
            fingerprint(&mut digest, &path)?;
        }
        let sdk = locate(&["--show-sdk-path", "--sdk", "macosx"])?;
        let platform = match locate(&["--show-sdk-platform-path", "--sdk", "macosx"]) {
            Ok(path) => Some(path),
            // Command Line Tools has an SDK and installers without an Xcode platform bundle.
            Err(error) if error.is::<Unsupported>() => None,
            Err(error) => return Err(error),
        };
        for dir in std::iter::once(&sdk).chain(platform.as_ref()) {
            feed(&mut digest, dir.as_os_str().as_encoded_bytes());
            feed(
                &mut digest,
                dir.canonicalize()?.as_os_str().as_encoded_bytes(),
            );
        }
        for name in [
            "SDKSettings.json",
            "SDKSettings.plist",
            "System/Library/CoreServices/SystemVersion.plist",
        ] {
            let path = sdk.join(name);
            let present = path.try_exists()?;
            digest.update([u8::from(present)]);
            if present {
                fingerprint(&mut digest, &path)?;
            }
        }
        Ok(Self {
            xcrun,
            identity: digest.finalize().into(),
        })
    }

    pub(super) fn install(
        &self,
        root: &Path,
        scratch: &Path,
        dir: &Path,
        libraries: &[Library<'_>],
    ) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(120);
        let command = |tool: &str, args: &[&OsStr]| -> Result<String> {
            let (status, stdout, stderr) = run(
                &self.xcrun,
                root,
                scratch,
                std::iter::once(OsStr::new(tool)).chain(args.iter().copied()),
                deadline,
            )
            .with_context(|| format!("running xcrun {tool}"))?;
            ensure!(
                status.success(),
                "xcrun {tool} exited with {status}\n{stderr}"
            );
            Ok(stdout)
        };
        let destinations = libraries
            .iter()
            .map(|library| dir.join(library.name))
            .collect::<Vec<_>>();
        let mut names = Vec::<(String, &Path)>::new();
        for (library, destination) in libraries.iter().zip(&destinations) {
            ensure!(
                !destination.try_exists()?,
                "conflicting native library destination {}",
                destination.display()
            );
            command(
                "lipo",
                &[
                    "-create".as_ref(),
                    "-output".as_ref(),
                    destination.as_os_str(),
                    library.source.as_os_str(),
                ],
            )?;
            let names_output = command("otool", &["-D".as_ref(), destination.as_os_str()])?;
            for name in install_names(&names_output, destination)? {
                if let Some((_, path)) = names.iter_mut().find(|(old, _)| old == name) {
                    *path = destination;
                } else {
                    names.push((name.to_owned(), destination));
                }
            }
        }
        // All old IDs must be known before any dependent library is rewritten.
        for destination in &destinations {
            let mut args = vec!["-id".as_ref(), destination.as_os_str()];
            for (old, path) in &names {
                args.extend(["-change".as_ref(), old.as_ref(), path.as_os_str()]);
            }
            args.push(destination.as_os_str());
            command("install_name_tool", &args)?;
            let [force, sign, identity, timestamp] = SIGN.map(OsStr::new);
            command(
                "codesign",
                &[force, sign, identity, timestamp, destination.as_os_str()],
            )?;
        }
        Ok(())
    }
}

fn install_names<'a>(output: &'a str, path: &Path) -> Result<Vec<&'a str>> {
    let path = path.to_str().context("non-UTF-8 installed library path")?;
    let mut names = Vec::new();
    let mut lines = output.lines();
    while let Some(header) = lines.next() {
        ensure!(
            header.strip_prefix(path).is_some_and(|suffix| {
                suffix == ":" || suffix.starts_with(" (architecture ") && suffix.ends_with("):")
            }),
            "unexpected otool -D output for {path}"
        );
        names.push(
            lines
                .next()
                .filter(|name| !name.is_empty())
                .context("otool -D did not report an install name")?,
        );
    }
    ensure!(!names.is_empty(), "otool -D did not report an install name");
    Ok(names)
}

fn run(
    xcrun: &Path,
    root: &Path,
    scratch: &Path,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
    deadline: Instant,
) -> Result<(ExitStatus, String, String)> {
    let mut stdout = tempfile::tempfile_in(scratch)?;
    let mut stderr = tempfile::tempfile_in(scratch)?;
    let mut child = process::Process::spawn(
        Command::new(xcrun)
            .current_dir(root)
            .args(args)
            .stdin(Stdio::null())
            .stdout(stdout.try_clone()?)
            .stderr(stderr.try_clone()?),
    )?;
    let status = child.wait(deadline)?;
    drop(child);
    stdout.rewind()?;
    stderr.rewind()?;
    let mut out = String::new();
    let mut err = Vec::new();
    stdout.read_to_string(&mut out)?;
    stderr.read_to_end(&mut err)?;
    Ok((status, out, String::from_utf8_lossy(&err).into_owned()))
}

fn fingerprint(digest: &mut Sha256, path: &Path) -> Result<()> {
    feed(digest, path.as_os_str().as_encoded_bytes());
    let canonical = fs::canonicalize(path)?;
    feed(digest, canonical.as_os_str().as_encoded_bytes());
    digest.update(file_digest(&canonical)?);
    Ok(())
}

fn feed(digest: &mut Sha256, bytes: &[u8]) {
    digest.update((bytes.len() as u64).to_le_bytes());
    digest.update(bytes);
}
