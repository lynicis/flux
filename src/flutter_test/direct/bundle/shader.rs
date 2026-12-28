use super::{SdkArtifacts, Unsupported, cache, metadata, process};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

const SKSL: &str = "--sksl";
const TARGET: &str = "--runtime-stage-vulkan";
const FORMAT: &str = "--iplr";
const STAGE: &str = "--input-type=frag";

pub(super) struct Shader {
    pub(super) compiler: Rc<Compiler>,
    source: PathBuf,
}

impl Shader {
    pub(super) fn new(compiler: Rc<Compiler>, source: PathBuf) -> Self {
        Self { compiler, source }
    }

    pub(super) fn fingerprint(&self) -> Result<Option<cache::Fingerprint>> {
        let parent = self
            .source
            .parent()
            .context("missing shader source directory")?;
        let roots = [self.compiler.root.as_path(), parent, &self.compiler.library];
        let mut hash = Sha256::new();
        hash.update(self.compiler.identity);
        let mut pending = vec![self.source.to_owned()];
        let mut seen = HashSet::new();
        while let Some(path) = pending.pop() {
            process::check(None)?;
            if seen.contains(&path) {
                continue;
            }
            let resolved = path
                .canonicalize()
                .with_context(|| format!("resolving shader input {}", path.display()))?;
            let contents = fs::read(&path)
                .with_context(|| format!("reading shader input {}", path.display()))?;
            hash_path(&mut hash, &path);
            hash_path(&mut hash, &resolved);
            hash.update(Sha256::digest(&contents));
            seen.insert(path);

            let Ok(text) = std::str::from_utf8(&contents) else {
                return Ok(None);
            };
            // Check even inactive branches: SkSL and Vulkan can take different paths.
            // Don't cache syntax the scanner cannot prove, such as spliced directives.
            if text.contains(['\\', '\0']) || text.contains("%:") || text.contains("??=") {
                return Ok(None);
            }
            for line in text.split(['\n', '\r']) {
                for (start, _) in line.match_indices('#') {
                    let name = match include_name(&line[start + 1..]) {
                        Ok(Some(name)) => name,
                        Ok(None) => continue,
                        Err(()) => return Ok(None),
                    };
                    for directory in roots {
                        let candidate = directory.join(name);
                        match fs::metadata(&candidate) {
                            Ok(meta) if meta.is_file() && meta.len() > 0 => {
                                pending.push(candidate);
                                break;
                            }
                            Err(error)
                                if matches!(
                                    error.kind(),
                                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                                ) => {}
                            _ => return Ok(None),
                        }
                    }
                }
            }
        }
        Ok(Some(hash.finalize().into()))
    }

    pub(super) fn compile(&self, destination: &Path) -> Result<()> {
        self.compiler.compile(&self.source, destination)
    }
}

pub(super) struct Compiler {
    root: PathBuf,
    executable: PathBuf,
    library: PathBuf,
    versions: [PathBuf; 2],
    identity: cache::Fingerprint,
}

impl Compiler {
    pub(super) fn new(root: &Path, sdk: &SdkArtifacts) -> Result<Self> {
        let host = sdk
            .tester
            .parent()
            .context("missing host artifacts directory")?;
        let executable = host.join(if cfg!(windows) {
            "impellerc.exe"
        } else {
            "impellerc"
        });
        let library = host.join("shader_lib");
        if !metadata(&executable)?.is_some_and(|meta| meta.is_file())
            || !metadata(&library)?.is_some_and(|meta| meta.is_dir())
        {
            return Err(
                Unsupported("SDK shader compiler or include library is unavailable").into(),
            );
        }
        let identity = compiler_identity(root, &executable, &library, &sdk.versions)?;
        Ok(Self {
            root: root.to_owned(),
            executable,
            library,
            versions: sdk.versions.clone(),
            identity,
        })
    }

    pub(super) fn check_identity(&self) -> Result<()> {
        ensure!(
            compiler_identity(&self.root, &self.executable, &self.library, &self.versions)?
                == self.identity,
            "SDK shader compiler changed during Test Bundle preparation"
        );
        Ok(())
    }

    pub(super) fn compile(&self, source: &Path, destination: &Path) -> Result<()> {
        let parent = destination
            .parent()
            .context("missing shader output directory")?;
        let mut scratch = tempfile::tempdir_in(parent)?;
        let (status, first) = self.run(source, scratch.path(), true)?;
        if !status.success() {
            scratch = tempfile::tempdir_in(parent)?;
            let (status, second) = self.run(source, scratch.path(), false)?;
            if !status.success() {
                anyhow::bail!(
                    "Shader compilation of {} failed ({status}):\n{}",
                    source.display(),
                    second.trim_end()
                );
            }
            eprintln!(
                "warning: Shader `{}` is incompatible with SkSL. This shader will not load when running with the Skia backend.\nimpellerc failure: {}",
                source.display(),
                first.trim_end()
            );
        } else if !first.trim().is_empty() {
            eprintln!(
                "warning: Shader `{}`:\n{}",
                source.display(),
                first.trim_end()
            );
        }
        let output = scratch.path().join("shader");
        let mut header = [0; 8];
        File::open(&output)
            .and_then(|mut file| file.read_exact(&mut header))
            .with_context(|| {
                format!("missing or incomplete compiled shader {}", source.display())
            })?;
        ensure!(
            &header[4..] == b"IPLR",
            "invalid compiled shader {}",
            source.display()
        );
        fs::rename(output, destination)?;
        Ok(())
    }

    fn run(&self, source: &Path, scratch: &Path, sksl: bool) -> Result<(ExitStatus, String)> {
        let output = scratch.join("shader");
        let spirv = scratch.join("shader.spirv");
        let mut diagnostic = tempfile::tempfile_in(scratch)?;
        let args = [
            TARGET.into(),
            FORMAT.into(),
            path_arg("--sl=", &output),
            path_arg("--spirv=", &spirv),
            path_arg("--input=", source),
            STAGE.into(),
            path_arg(
                "--include=",
                source.parent().context("missing shader source directory")?,
            ),
            path_arg("--include=", &self.library),
        ];
        let mut command = Command::new(&self.executable);
        if sksl {
            command.arg(SKSL);
        }
        command
            .current_dir(&self.root)
            .args(&args)
            .stdin(Stdio::null());
        let mut child = process::Process::spawn(
            command
                .stdout(diagnostic.try_clone()?)
                .stderr(diagnostic.try_clone()?),
        )?;
        let status = child.wait(Instant::now() + Duration::from_secs(60))?;
        drop(child);
        diagnostic.rewind()?;
        let mut text = Vec::new();
        diagnostic.read_to_end(&mut text)?;
        Ok((status, String::from_utf8_lossy(&text).into_owned()))
    }
}

fn include_name(directive: &str) -> std::result::Result<Option<&Path>, ()> {
    let directive = directive.trim_start();
    let end = directive
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(directive.len());
    match &directive[..end] {
        "include" => {
            let argument = directive[end..].trim_start();
            let name = if let Some(tail) = argument.strip_prefix('<') {
                tail.split_once('>').ok_or(())?.0
            } else if let Some(tail) = argument.strip_prefix('"') {
                tail.split_once('"').ok_or(())?.0
            } else {
                return Err(());
            };
            let path = Path::new(name);
            if name.is_empty()
                || name.contains(char::is_whitespace)
                || name.contains("//")
                || name.contains("/*")
                || name.contains("*/")
                || !path
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
            {
                return Err(());
            }
            Ok(Some(path))
        }
        "define" | "undef" | "if" | "elif" | "else" | "endif" | "ifdef" | "ifndef" | "version"
        | "extension" | "line" | "pragma" | "error" => Ok(None),
        "" if directive.is_empty() => Ok(None),
        _ => Err(()),
    }
}

fn compiler_identity(
    root: &Path,
    executable: &Path,
    library: &Path,
    versions: &[PathBuf],
) -> Result<cache::Fingerprint> {
    let mut hash = Sha256::new();
    hash.update(b"flux-impellerc-1");
    for arg in [SKSL, TARGET, FORMAT, STAGE] {
        hash.update(arg.as_bytes());
    }
    for path in [root, library, executable] {
        hash_path(&mut hash, path);
    }
    for path in std::iter::once(executable).chain(versions.iter().map(PathBuf::as_path)) {
        hash.update(
            cache::hash_file(path)
                .with_context(|| format!("fingerprinting SDK artifact {}", path.display()))?,
        );
    }
    Ok(hash.finalize().into())
}

fn hash_path(hash: &mut Sha256, path: &Path) {
    let bytes = path.as_os_str().as_encoded_bytes();
    hash.update(bytes.len().to_le_bytes());
    hash.update(bytes);
}

fn path_arg(prefix: &str, path: &Path) -> OsString {
    let mut arg = OsString::from(prefix);
    arg.push(path);
    arg
}
