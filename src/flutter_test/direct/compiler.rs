use super::{
    SdkArtifacts,
    process::{self, Process},
};
use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;
use url::Url;

#[derive(Debug)]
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
    pub deadline: Instant,
    pub probe: bool,
}

pub(super) fn compile(sdk: &SdkArtifacts, cwd: &Path, job: Job<'_>) -> Result<Compiled> {
    let Job {
        bootstrap,
        workspace,
        packages,
        defines,
        deadline,
        probe,
    } = job;
    let entry = crate::package_config::file_uri(bootstrap)?;
    let entry = Url::parse(&entry)?;
    let kernel = workspace.join("bootstrap.dill");
    let stdout_path = workspace.join("compiler.out");
    let stderr_path = workspace.join("compiler.err");

    let mut command = Command::new(&sdk.runtime);
    command
        .current_dir(cwd)
        .arg(&sdk.snapshot)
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
        .stdout(File::create(&stdout_path)?)
        .stderr(File::create(&stderr_path)?);
    let mut child = Process::spawn(&mut command)?;
    let mut commands = child
        .child
        .stdin
        .take()
        .context("opening frontend_server stdin")?;
    let parsed = (|| {
        let mut lines = BufReader::new(Output {
            file: File::open(stdout_path)?,
            child: &mut child,
            deadline,
        })
        .lines();
        writeln!(commands, "compile {entry}")?;
        let mut dependencies = BTreeSet::new();
        let output = result(&mut lines, &mut dependencies)?;
        ensure!(
            output == kernel && dependencies.contains(&entry),
            "frontend_server did not report the requested kernel and bootstrap dependency"
        );
        let output = if probe {
            let changed = workspace.join("probe_marker.dart");
            let added = workspace.join("probe_ready.dart");
            fs::write(&added, "const probeReady = true;\n")?;
            fs::write(&changed, "export 'probe_ready.dart';\n")?;
            let change_uri = crate::package_config::file_uri(&changed)?;
            let ready_uri = crate::package_config::file_uri(&added)?;
            // Reset forces a standalone kernel rather than a hot-reload delta.
            writeln!(
                commands,
                "accept\nreset\nrecompile {entry} FLUX_RECOMPILE_END\n{change_uri}\nFLUX_RECOMPILE_END"
            )?;
            let output = result(&mut lines, &mut dependencies)?;
            ensure!(
                dependencies.contains(&Url::parse(&ready_uri)?),
                "frontend_server did not report the recompiled dependency"
            );
            output
        } else {
            output
        };
        // Incremental frontend_server may suffix its second output with `.incremental.dill`.
        ensure!(
            output == kernel
                || (probe && output == workspace.join("bootstrap.dill.incremental.dill")),
            "frontend_server reported an unexpected kernel path"
        );
        writeln!(commands, "quit")?;
        let status = child.wait(deadline)?;
        ensure!(status.success(), "frontend_server exited with {status}");
        ensure!(
            fs::symlink_metadata(&output).is_ok_and(|meta| meta.is_file()),
            "frontend_server did not produce a kernel file"
        );
        let mut magic = [0; 4];
        File::open(&output)?
            .read_exact(&mut magic)
            .context("truncated kernel header")?;
        ensure!(magic == [0x90, 0xab, 0xcd, 0xef], "invalid kernel header");
        Ok(Compiled {
            kernel: output,
            dependencies,
        })
    })();
    drop(commands);
    // A diagnostic invalidates compiler state; reap it before returning to isolation.
    drop(child);
    parsed.with_context(|| {
        let stderr = fs::read_to_string(stderr_path).unwrap_or_default();
        if stderr.trim().is_empty() {
            "compiling Test Bootstrap".into()
        } else {
            format!("compiling Test Bootstrap: {}", stderr.trim())
        }
    })
}

// Read the private log as the SDK writes it, without a blocking pipe reader on cancellation.
struct Output<'a> {
    file: File,
    child: &'a mut Process,
    deadline: Instant,
}

impl Read for Output<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        loop {
            process::check(Some(self.deadline)).map_err(io::Error::other)?;
            if self.child.child.try_wait()?.is_some() {
                return self.file.read(bytes);
            }
            let len = self.file.read(bytes)?;
            if len != 0 {
                return Ok(len);
            }
            std::thread::sleep(process::POLL);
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
