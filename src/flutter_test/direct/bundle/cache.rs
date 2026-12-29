use super::{Bundle, Evidence, Output, hooks, native, process};
use anyhow::{Context, Result, ensure};
use ring::digest;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, TryLockError};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const VERSION: u32 = 1;
const GENERATION: &str = "generation-";
pub(in crate::flutter_test::direct) type Fingerprint = [u8; 32];

#[derive(Deserialize, Serialize)]
struct Manifest {
    version: u32,
    entries: BTreeMap<String, Entry>,
}

#[derive(Deserialize, Serialize, Clone)]
struct Entry {
    input: Fingerprint,
    content: Fingerprint,
}

pub(in crate::flutter_test::direct) struct Pin {
    lock: Option<File>,
    cache: PathBuf,
}

impl Drop for Pin {
    fn drop(&mut self) {
        drop(self.lock.take());
        if let Ok(writer) = lock_file(&self.cache.join("writer.lock"))
            && writer.try_lock().is_ok()
        {
            reap(&self.cache);
        }
    }
}

pub(in crate::flutter_test::direct) fn writer(cache: &Path) -> Result<File> {
    fs::create_dir_all(cache)?;
    let writer = lock_file(&cache.join("writer.lock"))?;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        process::check(Some(deadline))?;
        match writer.try_lock() {
            Ok(()) => return Ok(writer),
            Err(TryLockError::WouldBlock) => std::thread::sleep(process::POLL),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

pub(super) fn prepare(
    cache: &Path,
    refresh: bool,
    verbose: bool,
    evidence: &Evidence,
    discover: impl FnOnce() -> Result<(BTreeMap<String, Output>, hooks::Hooks, native::Installation)>,
) -> Result<Bundle> {
    let _writer = writer(cache)?;
    // Keep hooks pinned until their data has been copied, and native libraries until worker exit.
    let (outputs, _hooks, native) = discover()?;
    let _phase = evidence.phase("assembly");
    let mut bundle = assemble(cache, refresh, verbose, &outputs, evidence)?;
    evidence.cache(
        "bundle_storage",
        if bundle._pin.is_some() {
            "pinned"
        } else {
            "private"
        },
    );
    bundle.native = Some(native);
    Ok(bundle)
}

fn assemble(
    cache: &Path,
    refresh: bool,
    verbose: bool,
    outputs: &BTreeMap<String, Output>,
    evidence: &Evidence,
) -> Result<Bundle> {
    let mut inputs = BTreeMap::new();
    for (key, output) in outputs {
        let input = match output {
            Output::File(path) => Some(
                hash_file(path)
                    .with_context(|| format!("fingerprinting asset {}", path.display()))?,
            ),
            Output::Bytes(bytes) => Some(Sha256::digest(bytes).into()),
            Output::Notices(text) => Some(Sha256::digest(text.as_bytes()).into()),
            Output::Shader(shader) => shader.fingerprint()?,
        };
        inputs.insert(key.as_str(), input);
    }
    let current = (!refresh).then(|| current_path(cache)).flatten();
    let mut reusable = BTreeMap::<String, Entry>::new();
    if let Some(dir) = &current
        && let Ok(bytes) = fs::read(dir.join("manifest.json"))
        && let Ok(manifest) = serde_json::from_slice::<Manifest>(&bytes)
        && manifest.version == VERSION
    {
        let Some(files) = output_files(dir) else {
            evidence.cache_miss("bundle", refresh);
            return rebuild(cache, outputs, inputs, None, &reusable, verbose);
        };
        let exact_tree = files.len() == inputs.len() && manifest.entries.len() == inputs.len();
        for (key, record) in manifest.entries {
            process::check(None)?;
            let path = dir.join(&key);
            if inputs.get(key.as_str()).copied().flatten() == Some(record.input)
                && (record.content == record.input
                    || matches!(outputs[&key], Output::Notices(_) | Output::Shader(_)))
                && files.contains(&path)
                && hash_file(&path).is_ok_and(|digest| digest == record.content)
            {
                reusable.insert(key, record);
            }
        }
        if exact_tree
            && reusable.len() == inputs.len()
            && let Ok(bundle) = pinned(cache, dir)
        {
            if verbose {
                eprintln!("flux: Flutter Test Bundle cache hit");
            }
            evidence.cache("bundle", "hit");
            reap(cache);
            return Ok(bundle);
        }
    }
    evidence.cache_miss("bundle", refresh);
    rebuild(
        cache,
        outputs,
        inputs,
        current.as_deref(),
        &reusable,
        verbose,
    )
}

fn rebuild(
    cache: &Path,
    outputs: &BTreeMap<String, Output>,
    inputs: BTreeMap<&str, Option<Fingerprint>>,
    current: Option<&Path>,
    reusable: &BTreeMap<String, Entry>,
    verbose: bool,
) -> Result<Bundle> {
    let cacheable = inputs.values().all(Option::is_some);
    let generation = if cacheable {
        generation(cache)?
    } else {
        tempfile::Builder::new()
            .prefix("private-")
            .tempdir_in(cache)?
    };
    let dir = generation.path();
    let mut entries = BTreeMap::new();
    for (key, input) in inputs {
        process::check(None)?;
        let destination = dir.join(key);
        fs::create_dir_all(destination.parent().context("asset output has no parent")?)?;
        ensure!(
            !destination.try_exists()?,
            "conflicting Test Bundle output {key:?}"
        );
        if let Some(previous) = current
            && let Some(record) = reusable.get(key)
        {
            let source = previous.join(key);
            if fs::hard_link(&source, &destination).is_err() {
                fs::copy(&source, &destination)?;
            }
            entries.insert(key.to_owned(), record.clone());
        } else {
            let output = &outputs[key];
            output.write(&destination)?;
            if let Some(input) = input {
                let content = hash_file(&destination)?;
                ensure!(
                    matches!(output, Output::Notices(_) | Output::Shader(_)) || content == input,
                    "asset changed while building {key:?}"
                );
                entries.insert(key.to_owned(), Entry { input, content });
            }
        }
    }
    let mut shaders = outputs
        .iter()
        .filter_map(|(key, output)| match output {
            Output::Shader(shader) => Some((key, shader)),
            _ => None,
        })
        .peekable();
    if let Some((_, shader)) = shaders.peek() {
        shader.compiler.check_identity()?;
    }
    for (key, shader) in shaders {
        if let Some(entry) = entries.get(key) {
            ensure!(
                shader.fingerprint()? == Some(entry.input),
                "asset changed while building {key:?}"
            );
        }
    }
    if !cacheable {
        if verbose {
            eprintln!(
                "flux: using private Flutter Test Bundle (shader include inputs could not be verified)"
            );
        }
        return Ok(Bundle {
            assets: dir.join("bundle"),
            font_config: dir.join("fonts.conf"),
            _pin: None,
            _private: Some(generation),
            native: None,
        });
    }
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec(&Manifest {
            version: VERSION,
            entries,
        })?,
    )?;
    let bundle = pinned(cache, dir)?;
    publish(cache, generation)?;
    if verbose {
        eprintln!("flux: prepared Flutter Test Bundle");
    }
    Ok(bundle)
}

#[cfg(test)]
#[test]
fn missing_pin_does_not_allow_reaping_a_live_generation() {
    let cache = tempfile::tempdir().unwrap();
    let first = generation(cache.path()).unwrap();
    let path = first.path().to_owned();
    let _pin = Pin::acquire(cache.path(), &path).unwrap();
    publish(cache.path(), first).unwrap();
    fs::remove_file(path.join("pin.lock")).unwrap();
    assert!(Pin::acquire(cache.path(), &path).is_err());
    let replacement = generation(cache.path()).unwrap();
    publish(cache.path(), replacement).unwrap();
    assert!(path.is_dir(), "refresh removed a live generation");
}

pub(in crate::flutter_test::direct) fn generation(cache: &Path) -> Result<tempfile::TempDir> {
    let dir = tempfile::Builder::new()
        .prefix(GENERATION)
        .tempdir_in(cache)?;
    File::create_new(dir.path().join("pin.lock"))?;
    Ok(dir)
}

pub(in crate::flutter_test::direct) fn publish(
    cache: &Path,
    generation: tempfile::TempDir,
) -> Result<()> {
    let name = generation
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .context("invalid bundle generation name")?;
    process::check(None)?;
    crate::cache::atomic_write(&cache.join("current"), name)?;
    let _ = generation.keep();
    reap(cache);
    Ok(())
}

impl Pin {
    pub(in crate::flutter_test::direct) fn acquire(cache: &Path, dir: &Path) -> Result<Self> {
        let lock = open_pin(dir)?;
        lock.try_lock_shared().map_err(|error| match error {
            TryLockError::WouldBlock => anyhow::anyhow!("bundle generation pin is busy"),
            TryLockError::Error(error) => error.into(),
        })?;
        Ok(Self {
            lock: Some(lock),
            cache: cache.to_owned(),
        })
    }
}

fn pinned(cache: &Path, dir: &Path) -> Result<Bundle> {
    Ok(Bundle {
        assets: dir.join("bundle"),
        font_config: dir.join("fonts.conf"),
        _pin: Some(Pin::acquire(cache, dir)?),
        _private: None,
        native: None,
    })
}

pub(in crate::flutter_test::direct) fn hash_file(path: &Path) -> Result<Fingerprint> {
    hash_file_until(path, None)
}

pub(super) fn hash_file_until(path: &Path, deadline: Option<Instant>) -> Result<Fingerprint> {
    let mut file = File::open(path)?;
    // Use the same hardware-accelerated SHA-256 as the kernel cache for large SDK and tool files.
    let mut sha = digest::Context::new(&digest::SHA256);
    let mut buf = [0; 64 * 1024];
    loop {
        process::check(deadline)?;
        let count = file.read(&mut buf)?;
        if count == 0 {
            break;
        }
        sha.update(&buf[..count]);
    }
    let mut fingerprint = Fingerprint::default();
    fingerprint.copy_from_slice(sha.finish().as_ref());
    Ok(fingerprint)
}

fn output_files(dir: &Path) -> Option<BTreeSet<PathBuf>> {
    let mut result = BTreeSet::new();
    let mut pending = vec![dir.join("bundle")];
    let fonts = dir.join("fonts.conf");
    if fs::symlink_metadata(&fonts).is_ok_and(|meta| meta.is_file()) {
        result.insert(fonts);
    }
    while let Some(path) = pending.pop() {
        if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir()) {
            continue;
        }
        for entry in fs::read_dir(path).ok()? {
            let entry = entry.ok()?;
            let kind = entry.file_type().ok()?;
            if kind.is_dir() {
                pending.push(entry.path());
            } else {
                // Include unexpected entries in the count, but never open them.
                result.insert(entry.path());
                if !kind.is_file() {
                    return None;
                }
            }
        }
    }
    Some(result)
}

fn lock_file(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

fn is_generation(name: &str) -> bool {
    name.strip_prefix(GENERATION).is_some_and(|suffix| {
        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

pub(in crate::flutter_test::direct) fn current_path(cache: &Path) -> Option<PathBuf> {
    let name = fs::read_to_string(cache.join("current")).ok()?;
    if !is_generation(&name) {
        return None;
    }
    let dir = cache.join(name);
    fs::symlink_metadata(&dir)
        .is_ok_and(|meta| meta.is_dir())
        .then_some(dir)
}

fn open_pin(dir: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .write(true)
        .open(dir.join("pin.lock"))
}

fn reap(cache: &Path) {
    let current = current_path(cache);
    if let Ok(entries) = fs::read_dir(cache) {
        for entry in entries.flatten() {
            if !entry.file_name().to_str().is_some_and(is_generation) {
                continue;
            }
            let path = entry.path();
            if Some(&path) != current.as_ref()
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
                && let Ok(pin) = open_pin(&path)
                && pin.try_lock().is_ok()
            {
                let _ = fs::remove_dir_all(path);
            }
        }
    }
}
