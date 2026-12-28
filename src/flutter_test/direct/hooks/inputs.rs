use super::{SdkArtifacts, cache, process};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub(super) type Fingerprints = BTreeMap<PathBuf, Option<cache::Fingerprint>>;

pub(super) fn basis<'a>(
    sdk_digest: cache::Fingerprint,
    pubspec_digest: cache::Fingerprint,
    metadata: [&Path; 2],
    config: &Value,
    environment: &BTreeMap<OsString, OsString>,
    packages: impl Iterator<Item = &'a Path>,
    tools: &[PathBuf],
) -> Result<cache::Fingerprint> {
    let mut sha = Sha256::new();
    sha.update(sdk_digest);
    sha.update(pubspec_digest);
    feed(&mut sha, &serde_json::to_vec(config)?);
    for (name, value) in environment {
        feed(&mut sha, name.as_encoded_bytes());
        feed(&mut sha, value.as_encoded_bytes());
    }
    for file in metadata {
        feed(&mut sha, file.as_os_str().as_encoded_bytes());
        sha.update(
            cache::hash_file(file).with_context(|| format!("fingerprinting {}", file.display()))?,
        );
    }
    for path in tools {
        feed(&mut sha, path.as_os_str().as_encoded_bytes());
        if let Some(hash) = fingerprint(path)? {
            sha.update(hash);
        }
    }
    let mut sources = BTreeSet::new();
    for package in packages {
        feed(&mut sha, package.as_os_str().as_encoded_bytes());
        sources.extend(source_tree(package)?);
    }
    for path in sources {
        feed(&mut sha, path.as_os_str().as_encoded_bytes());
        sha.update(
            cache::hash_file(&path)
                .with_context(|| format!("fingerprinting hook source {}", path.display()))?,
        );
    }
    Ok(sha.finalize().into())
}

pub(super) fn dart_identity(sdk: &SdkArtifacts) -> Result<cache::Fingerprint> {
    let mut sha = Sha256::new();
    for file in std::iter::once(&sdk.dart).chain(&sdk.versions) {
        feed(&mut sha, file.as_os_str().as_encoded_bytes());
        sha.update(
            cache::hash_file(file).with_context(|| format!("fingerprinting {}", file.display()))?,
        );
    }
    // SDK distributions may use different Dart CLI/compiler snapshots.
    let snapshots = sdk.dart.with_file_name("snapshots");
    for name in [
        "dartdev.dart.snapshot",
        "dartdev_aot.dart.snapshot",
        "kernel-service.dart.snapshot",
        "gen_kernel.dart.snapshot",
        "gen_kernel_aot.dart.snapshot",
    ] {
        if let Some(hash) = fingerprint(&snapshots.join(name))? {
            feed(&mut sha, name.as_bytes());
            sha.update(hash);
        }
    }
    Ok(sha.finalize().into())
}

fn source_tree(package: &Path) -> Result<BTreeSet<PathBuf>> {
    let mut sources = BTreeSet::new();
    let mut pending = vec![(package.to_owned(), Vec::new())];
    while let Some((dir, mut parents)) = pending.pop() {
        process::check(None)?;
        let real = dir.canonicalize()?;
        if parents.contains(&real) {
            continue;
        }
        parents.push(real);
        for item in fs::read_dir(&dir)
            .with_context(|| format!("scanning hook sources in {}", dir.display()))?
        {
            let item = item?;
            let name = item.file_name();
            if name == ".dart_tool" || name == ".git" || name == ".flux-test.lock" {
                continue;
            }
            let path = item.path();
            let metadata = match fs::metadata(&path) {
                Ok(metadata) => metadata,
                Err(error)
                    if error.kind() == ErrorKind::NotFound && item.file_type()?.is_symlink() =>
                {
                    continue;
                }
                Err(error) => {
                    return Err(error).with_context(|| format!("scanning {}", path.display()));
                }
            };
            if metadata.is_dir() {
                pending.push((path, parents.clone()));
            } else if metadata.is_file() {
                sources.insert(path);
            }
        }
    }
    Ok(sources)
}

pub(super) fn depfile(depfile: &Path, cwd: &Path) -> Result<BTreeSet<PathBuf>> {
    let text = fs::read_to_string(depfile)?;
    let (_, paths) = text.split_once(": ").context("invalid Dart hook depfile")?;
    let mut paths_out = BTreeSet::new();
    let mut path = String::new();
    let mut chars = paths.trim_end_matches(['\r', '\n']).chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some(ch @ ('\\' | ' ')) => path.push(ch),
                _ => bail!("invalid escape in Dart hook depfile"),
            },
            ' ' if !path.is_empty() => {
                paths_out.insert(cwd.join(&path));
                path.clear();
            }
            ' ' => {}
            _ => path.push(ch),
        }
    }
    if !path.is_empty() {
        paths_out.insert(cwd.join(path));
    }
    ensure!(
        !paths_out.is_empty(),
        "Dart hook depfile reported no sources"
    );
    Ok(paths_out)
}

pub(super) fn observe(inputs: &mut Fingerprints, path: PathBuf) -> Result<()> {
    let digest =
        fingerprint(&path).with_context(|| format!("validating hook file {}", path.display()))?;
    if let Some(previous) = inputs.insert(path, digest) {
        ensure!(previous == digest, "hook file changed during preparation");
    }
    Ok(())
}

pub(super) fn matches(inputs: &Fingerprints) -> bool {
    inputs
        .iter()
        .all(|(path, expected)| fingerprint(path).is_ok_and(|digest| digest == *expected))
}

pub(super) fn fingerprint(path: &Path) -> Result<Option<cache::Fingerprint>> {
    process::check(None)?;
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if metadata.is_file() {
        return cache::hash_file(path).map(Some);
    }
    ensure!(
        metadata.is_dir(),
        "unsupported hook input {}",
        path.display()
    );
    let names = fs::read_dir(path)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<BTreeSet<_>>>()?;
    let mut sha = Sha256::new();
    sha.update(b"directory\0");
    for name in names {
        feed(&mut sha, name.as_encoded_bytes());
    }
    Ok(Some(sha.finalize().into()))
}

fn feed(sha: &mut Sha256, bytes: &[u8]) {
    sha.update((bytes.len() as u64).to_le_bytes());
    sha.update(bytes);
}
