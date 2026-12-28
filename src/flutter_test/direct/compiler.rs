use super::{
    SdkArtifacts,
    process::{self, Process},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::time::Instant;
use url::Url;

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Diagnostics {
    errors: usize,
    text: String,
    pub(super) test_sources: Option<BTreeSet<PathBuf>>,
}

impl std::fmt::Display for Diagnostics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "frontend_server reported {} compilation error(s)\n{}",
            self.errors, self.text
        )
    }
}

impl std::error::Error for Diagnostics {}

impl Diagnostics {
    pub(super) fn find_test_sources<'a>(
        &self,
        root: &Path,
        bootstrap: &Path,
        suite_at_line: impl Fn(usize) -> Option<&'a Path>,
    ) -> Option<BTreeSet<PathBuf>> {
        let base = Url::from_directory_path(root).ok()?;
        let test = root.join("test");
        let bootstrap = bootstrap.canonicalize().ok()?;
        let mut sources = BTreeSet::new();
        let mut lines = self.text.lines();
        while let Some(line) = lines.next() {
            if line.starts_with("Error:") {
                return None;
            }
            let Some((mut location, message)) = line.split_once(": ") else {
                continue;
            };
            if !["Error:", "Context:", "Warning:", "Info:"]
                .iter()
                .any(|level| message.starts_with(level))
            {
                continue;
            }
            // Source excerpts can themselves contain text resembling a diagnostic.
            if lines.clone().nth(1).is_some_and(|line| {
                let underline = line.trim();
                !underline.is_empty() && underline.bytes().all(|byte| byte == b'^')
            }) {
                lines.next();
                lines.next();
            }
            if !message.starts_with("Error:") {
                continue;
            }
            // CFE prints the URI relative to its working directory where possible,
            // including URI escapes for spaces. Read the line and column from the right.
            let mut line_number = None;
            for _ in 0..2 {
                let Some((path, position)) = location.rsplit_once(':') else {
                    break;
                };
                if !position.bytes().all(|byte| byte.is_ascii_digit()) {
                    break;
                }
                let Ok(position) = position.parse() else {
                    break;
                };
                location = path;
                line_number = Some(position);
            }
            let source = Path::new(location);
            let path = if source.is_absolute() && !location.starts_with('/') {
                // A native Windows absolute path has a drive prefix or a UNC host.
                source.to_path_buf()
            } else {
                base.join(location).ok()?.to_file_path().ok()?
            };
            let path = match path.canonicalize() {
                Ok(path) if path == bootstrap => suite_at_line(line_number?)?.to_path_buf(),
                Ok(path) if path.starts_with(&test) => path,
                Ok(_) => return None,
                Err(_) if path.starts_with(base.to_file_path().ok()?.join("test")) => path,
                Err(_) => return None,
            };
            sources.insert(path);
        }
        (!sources.is_empty()).then_some(sources)
    }
}

pub(super) const OPTIONS: &[&str] = &[
    "--incremental",
    "--target=flutter",
    "--experimental-emit-debug-metadata",
    "--track-creation-locations",
    "--enable-asserts",
    "--verbosity=error",
    "--enable-experiment=alternative-invalidation-strategy",
    "-Ddart.vm.profile=false",
    "-Ddart.vm.product=false",
];

pub(super) struct Compiled {
    pub kernel: PathBuf,
    pub dependencies: BTreeSet<Url>,
}

pub(super) struct Job<'a> {
    pub bootstrap: &'a Path,
    pub workspace: &'a Path,
    pub packages: &'a Path,
    pub defines: &'a [String],
    pub deadline: Option<Instant>,
    pub probe: bool,
}

pub(super) fn compile(sdk: &SdkArtifacts, cwd: &Path, job: Job<'_>) -> Result<Compiled> {
    let mut frontend = Frontend::start(sdk, cwd, job.workspace, job.packages, job.defines, None)?;
    let entry = entry_uri(job.bootstrap)?;
    let mut compiled = frontend.build(&entry, None, job.deadline)?;
    if job.probe {
        let changed = job.workspace.join("probe_marker.dart");
        let added = job.workspace.join("probe_ready.dart");
        fs::write(&added, "const probeReady = true;\n")?;
        fs::write(&changed, "export 'probe_ready.dart';\n")?;
        let changed = vec![entry_uri(&changed)?];
        frontend.accept()?;
        compiled = frontend.build(&entry, Some((changed, compiled.dependencies)), job.deadline)?;
        ensure!(
            compiled.dependencies.contains(&entry_uri(&added)?),
            "frontend_server did not report the recompiled dependency"
        );
    }
    frontend.finish(job.deadline)?;
    Ok(compiled)
}

pub(super) fn entry_uri(bootstrap: &Path) -> Result<Url> {
    Ok(Url::parse(&crate::package_config::file_uri(bootstrap)?)?)
}

// The Dart VM rejects verbatim paths in its positional snapshot or kernel argument.
pub(super) fn snapshot_argument(path: &Path) -> Result<Cow<'_, Path>> {
    let argument = snapshot_spelling(path);
    if let Cow::Owned(converted) = &argument {
        // Normal Win32 paths can resolve differently from verbatim paths.
        ensure!(
            converted
                .canonicalize()
                .context("resolving the Dart snapshot argument")?
                == path
                    .canonicalize()
                    .context("resolving the original snapshot")?,
            "the Dart snapshot argument resolves to a different file than the original snapshot"
        );
    }
    Ok(argument)
}

fn snapshot_spelling(path: &Path) -> Cow<'_, Path> {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use std::path::{Component, Prefix};

        let mut components = path.components();
        if let Some(Component::Prefix(component)) = components.next() {
            let rooted = matches!(components.next(), Some(Component::RootDir));
            let (skip, prefix): (usize, &[u16]) = match component.kind() {
                Prefix::VerbatimDisk(_) if rooted => (4, &[]),
                Prefix::VerbatimUNC(server, share) if !server.is_empty() && !share.is_empty() => {
                    (8, &[b'\\' as u16; 2])
                }
                _ => return Cow::Borrowed(path),
            };
            let wide: Vec<_> = prefix
                .iter()
                .copied()
                .chain(path.as_os_str().encode_wide().skip(skip))
                .collect();
            return Cow::Owned(PathBuf::from(OsString::from_wide(&wide)));
        }
    }
    Cow::Borrowed(path)
}

pub(super) struct Frontend {
    child: Option<Process>,
    commands: ChildStdin,
    stdout: BufReader<File>,
    kernel: PathBuf,
    incremental: PathBuf,
}

impl Frontend {
    pub(super) fn start(
        sdk: &SdkArtifacts,
        cwd: &Path,
        workspace: &Path,
        packages: &Path,
        defines: &[String],
        _daemon_locks: Option<[&File; 2]>,
    ) -> Result<Self> {
        let snapshot = snapshot_argument(&sdk.snapshot)?;
        let kernel = workspace.join("bootstrap.dill");
        let incremental = workspace.join("bootstrap.dill.incremental.dill");
        let stdout_path = workspace.join("compiler.out");
        let output_log = File::create(&stdout_path)?;
        let stdout = BufReader::new(File::open(stdout_path)?);
        let mut command = Command::new(&sdk.runtime);
        command
            .current_dir(cwd)
            .arg(snapshot.as_os_str())
            .arg("--sdk-root")
            .arg(sdk.patched.join(""))
            .arg("--output-dill")
            .arg(&kernel)
            .arg("--packages")
            .arg(packages)
            .args(OPTIONS)
            .args(&sdk.defines)
            .args(defines)
            .stdin(Stdio::piped())
            .stdout(output_log)
            .stderr(Stdio::null());
        // After daemon death the frontend sees EOF, but may still be compiling.
        // Inherit the Unix owner and compilation descriptions until it exits.
        #[cfg(unix)]
        if let Some(locks) = _daemon_locks {
            use std::os::{fd::AsRawFd, unix::process::CommandExt};
            let descriptors = locks.map(AsRawFd::as_raw_fd);
            // SAFETY: both files stay open until spawn returns; fcntl is async-signal-safe.
            unsafe {
                command.pre_exec(move || {
                    for descriptor in descriptors {
                        let flags = libc::fcntl(descriptor, libc::F_GETFD);
                        if flags == -1
                            || libc::fcntl(descriptor, libc::F_SETFD, flags & !libc::FD_CLOEXEC)
                                == -1
                        {
                            return Err(std::io::Error::last_os_error());
                        }
                    }
                    Ok(())
                });
            }
        }
        let mut child = Process::spawn(&mut command)?;
        let commands = child
            .child
            .stdin
            .take()
            .context("opening frontend_server stdin")?;
        Ok(Self {
            child: Some(child),
            commands,
            stdout,
            kernel,
            incremental,
        })
    }

    pub(super) fn build(
        &mut self,
        entry: &Url,
        delta: Option<(Vec<Url>, BTreeSet<Url>)>,
        deadline: Option<Instant>,
    ) -> Result<Compiled> {
        let recompile = delta.is_some();
        let mut dependencies = if let Some((changed, dependencies)) = delta {
            self.send_delta(entry, &changed, deadline)?;
            dependencies
        } else {
            writeln!(self.commands, "compile {entry}")?;
            BTreeSet::new()
        };
        let mut line = Vec::new();
        let mut lines = std::iter::from_fn(|| match self.read_line(&mut line, deadline) {
            Ok(false) => None,
            Ok(true) => Some(
                String::from_utf8(std::mem::take(&mut line))
                    .map(|mut line| {
                        line.truncate(line.trim_end_matches(['\r', '\n']).len());
                        line
                    })
                    .map_err(std::io::Error::other),
            ),
            Err(error) => Some(Err(std::io::Error::other(error))),
        });
        let kernel = result(&mut lines, &mut dependencies).context("compiling Test Bootstrap")?;
        ensure!(
            (kernel == self.kernel || (recompile && kernel == self.incremental))
                && dependencies.contains(entry),
            "frontend_server did not report the requested kernel and bootstrap dependency"
        );
        ensure!(
            fs::symlink_metadata(&kernel).is_ok_and(|meta| meta.is_file()),
            "frontend_server did not produce a kernel file"
        );
        let mut magic = [0; 4];
        File::open(&kernel)?
            .read_exact(&mut magic)
            .context("truncated kernel header")?;
        ensure!(magic == [0x90, 0xab, 0xcd, 0xef], "invalid kernel header");
        Ok(Compiled {
            kernel,
            dependencies,
        })
    }

    fn send_delta(
        &mut self,
        entry: &Url,
        changed: &[Url],
        deadline: Option<Instant>,
    ) -> Result<()> {
        // A large URI list can fill the SDK's stdin pipe. Keep cancellation
        // checkpoints on the owning thread and close the blocked pipe on stop.
        let commands = &mut self.commands;
        std::thread::scope(|scope| {
            let (written, receive) = std::sync::mpsc::sync_channel(1);
            std::thread::Builder::new().spawn_scoped(scope, move || {
                let result = (|| -> std::io::Result<()> {
                    // Valid URI lines cannot equal this bare delimiter.
                    writeln!(commands, "recompile {entry} FLUX_RECOMPILE_END")?;
                    for uri in changed {
                        writeln!(commands, "{uri}")?;
                    }
                    writeln!(commands, "FLUX_RECOMPILE_END")
                })();
                let _ = written.send(result);
            })?;
            loop {
                if let Err(error) = process::check(deadline) {
                    drop(self.child.take());
                    return Err(error);
                }
                match receive.recv_timeout(process::POLL) {
                    Ok(result) => return Ok(result?),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(error) => return Err(error.into()),
                }
            }
        })
    }

    pub(super) fn accept(&mut self) -> Result<()> {
        // A reset tells the incremental compiler to emit a complete standalone kernel.
        self.commands.write_all(b"accept\nreset\n")?;
        Ok(())
    }

    pub(super) fn finish(mut self, deadline: Option<Instant>) -> Result<()> {
        writeln!(self.commands, "quit")?;
        let status = self
            .child
            .as_mut()
            .context("frontend_server was stopped")?
            .wait_until(deadline)?;
        ensure!(status.success(), "frontend_server exited with {status}");
        Ok(())
    }

    // Poll the compiler's private output file instead of blocking on a pipe reader.
    fn read_line(&mut self, line: &mut Vec<u8>, deadline: Option<Instant>) -> Result<bool> {
        loop {
            process::check(deadline)?;
            let previous = line.len();
            self.stdout.read_until(b'\n', line)?;
            if line.ends_with(b"\n") {
                return Ok(true);
            }
            if line.len() == previous {
                if self
                    .child
                    .as_mut()
                    .context("frontend_server was stopped")?
                    .child
                    .try_wait()?
                    .is_some()
                {
                    ensure!(line.is_empty(), "frontend_server truncated a result line");
                    return Ok(false);
                }
                std::thread::sleep(process::POLL);
            }
        }
    }
}

fn result(
    lines: &mut impl Iterator<Item = std::io::Result<String>>,
    dependencies: &mut BTreeSet<Url>,
) -> Result<PathBuf> {
    let mut preamble = String::new();
    let boundary = loop {
        let line = lines.next().transpose()?.with_context(|| {
            format!("frontend_server exited before reporting a result\n{preamble}")
        })?;
        if let Some(boundary) = line.strip_prefix("result ").filter(|key| !key.is_empty()) {
            break boundary.to_owned();
        }
        preamble.push_str(&line);
        preamble.push('\n');
    };
    let mut diagnostics = String::new();
    loop {
        let line = lines
            .next()
            .transpose()?
            .context("frontend_server truncated its diagnoses")?;
        if line == boundary {
            break;
        }
        diagnostics.push_str(&line);
        diagnostics.push('\n');
    }
    for line in lines {
        let line = line?;
        if let Some(footer) = line
            .strip_prefix(&boundary)
            .and_then(|s| s.strip_prefix(' '))
        {
            let (path, errors) = footer
                .rsplit_once(' ')
                .context("invalid frontend_server result footer")?;
            let errors: usize = errors
                .parse()
                .context("invalid frontend_server error count")?;
            if errors != 0 {
                return Err(Diagnostics {
                    errors,
                    text: diagnostics,
                    test_sources: None,
                }
                .into());
            }
            return Ok(PathBuf::from(path));
        }
        let uri = line
            .strip_prefix(['+', '-'])
            .context("invalid frontend_server dependency delta")?;
        let uri = Url::parse(uri).context("invalid frontend_server dependency URI")?;
        if line.starts_with('+') {
            dependencies.insert(uri);
        } else {
            dependencies.remove(&uri);
        }
    }
    bail!("frontend_server truncated its result\n{diagnostics}")
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn snapshot_argument_rejects_a_different_file_after_conversion() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let snapshot = root.join("frontend.snapshot");
        let verbatim_only = root.join("frontend.snapshot.");
        fs::write(&snapshot, b"regular").unwrap();
        fs::write(&verbatim_only, b"verbatim only").unwrap();

        let argument = snapshot_argument(&snapshot).unwrap();
        assert_ne!(argument.as_os_str(), snapshot.as_os_str());
        assert_eq!(argument.canonicalize().unwrap(), snapshot);
        assert_eq!(
            fs::read(snapshot_spelling(&verbatim_only)).unwrap(),
            b"regular"
        );
        assert_eq!(fs::read(&verbatim_only).unwrap(), b"verbatim only");
        assert!(snapshot_argument(&verbatim_only).is_err());
    }

    #[test]
    fn snapshot_argument_removes_only_verbatim_drive_and_unc_prefixes() {
        for (path, expected) in [
            (
                r"\\?\c:\Flutter SDK\éditions\frontend.snapshot",
                r"c:\Flutter SDK\éditions\frontend.snapshot",
            ),
            (
                r"\\?\UNC\server\共享\frontend.snapshot",
                r"\\server\共享\frontend.snapshot",
            ),
            (r"C:\sdk\frontend.snapshot", r"C:\sdk\frontend.snapshot"),
            (
                r"\\server\sdk\frontend.snapshot",
                r"\\server\sdk\frontend.snapshot",
            ),
            (
                r"\\?\Volume{guid}\frontend.snapshot",
                r"\\?\Volume{guid}\frontend.snapshot",
            ),
            (r"\\.\pipe\frontend", r"\\.\pipe\frontend"),
            (r"\\?\UNC\server", r"\\?\UNC\server"),
        ] {
            assert_eq!(
                snapshot_spelling(Path::new(path)).as_os_str(),
                std::ffi::OsStr::new(expected),
            );
        }
    }
}
