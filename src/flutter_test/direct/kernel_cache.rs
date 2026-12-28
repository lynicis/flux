use super::{SdkArtifacts, Suite, compiler, process};
use crate::flutter_test::lifecycle;
use anyhow::{Context, Result, ensure};
use ring::digest::{Context as Sha256, SHA256};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, TryLockError};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};
use url::Url;

const VERSION: u32 = 3;
const MAX_KERNELS: usize = 5;
const MAX_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
pub(super) struct Selection<'a> {
    pub sdk: Cow<'a, SdkArtifacts>,
    pub suites: Cow<'a, [Suite]>,
    pub defines: Cow<'a, [String]>,
    pub source: Cow<'a, str>,
    pub call_sites: Cow<'a, [usize]>,
    pub refresh: bool,
    pub refresh_id: Option<[u8; 16]>,
    pub verbose: bool,
}

pub(super) struct Kernel {
    path: PathBuf,
    _pin: Option<File>,
}

impl Kernel {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn cached(&self) -> bool {
        self._pin.is_some()
    }

    pub(super) fn take(root: &Path, workspace: &Path, path: PathBuf, cached: bool) -> Result<Self> {
        let state = lifecycle::state_dir(root);
        if cached {
            let dir = path.parent().context("missing cached kernel generation")?;
            ensure!(
                path.file_name().is_some_and(|name| name == "test.dill")
                    && dir
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(generation_name)
                    && dir.parent().and_then(Path::parent) == Some(state.join("kernels").as_path()),
                "invalid cached kernel handoff"
            );
            let pin = pin(dir)?;
            ensure!(
                fs::symlink_metadata(&path)?.is_file(),
                "missing cached kernel"
            );
            Ok(Self {
                path,
                _pin: Some(pin),
            })
        } else {
            ensure!(
                path.file_name().is_some_and(|name| name == "test.dill")
                    && path.parent().and_then(Path::parent) == Some(state.join("tmp").as_path())
                    && fs::symlink_metadata(&path)?.is_file(),
                "invalid private kernel handoff"
            );
            let private = workspace.join("test.dill");
            fs::rename(path, &private)?;
            Ok(Self {
                path: private,
                _pin: None,
            })
        }
    }
}

#[derive(Deserialize, PartialEq, Eq, Serialize)]
pub(super) struct Base {
    key: String,
    generation: String,
    manifest_sha256: String,
}

pub(super) struct Delta {
    pub changed: Vec<Url>,
    pub dependencies: BTreeSet<Url>,
}

pub(super) struct Prepared {
    pub kernel: Kernel,
    pub base: Option<Base>,
}

pub(super) struct CompilationLock {
    file: File,
    path: PathBuf,
}

impl CompilationLock {
    pub(super) fn open(root: &Path) -> Result<Self> {
        let path = lifecycle::state_dir(root).join("compilation.lock");
        let file = open_lock(&path)?;
        Ok(Self { file, path })
    }

    pub(super) fn acquire(&self) -> Result<CompilationLease<'_>> {
        wait_exclusive(&self.file, &self.path)?;
        Ok(CompilationLease(&self.file))
    }
}

pub(super) struct CompilationLease<'a>(pub(super) &'a File);

impl Drop for CompilationLease<'_> {
    fn drop(&mut self) {
        // A Unix frontend retains the descriptor, not the lock, between requests.
        let _ = self.0.unlock();
    }
}

pub(super) fn lookup(root: &Path, selection: &Selection<'_>) -> Result<Option<Kernel>> {
    if selection.refresh {
        return Ok(None);
    }
    let state = lifecycle::state_dir(root);
    Cache { state: &state }.lookup(&Inputs::read(root, selection)?, selection.verbose, None)
}

pub(super) fn remember(root: &Path, base: &Base) -> Result<()> {
    crate::cache::atomic_write(
        &lifecycle::state_dir(root).join("resident-base.json"),
        serde_json::to_vec(base)?,
    )
}

// The caller may isolate diagnostics by retrying with a different selection; each call
// gets at most one compiler attempt, under the caller's project compilation lock.
pub(super) fn prepare(
    root: &Path,
    selection: &Selection<'_>,
    workspace: &Path,
    resident: Option<&Base>,
    use_daemon: bool,
    compile: impl FnOnce(&Path, Option<Delta>) -> Result<compiler::Compiled>,
) -> Result<Prepared> {
    let state = lifecycle::state_dir(root);
    let cache = Cache { state: &state };
    let inputs = Inputs::read(root, selection)?;
    let Selection {
        source,
        refresh,
        verbose,
        ..
    } = selection;
    let (refresh, verbose) = (*refresh, *verbose);
    // Recovery of a refresh can reuse only the generation published for that request.
    if (!refresh || (!use_daemon && selection.refresh_id.is_some()))
        && let Some(kernel) = cache.lookup(&inputs, verbose, selection.refresh_id)?
    {
        return Ok(Prepared { kernel, base: None });
    }
    if verbose {
        if refresh {
            eprintln!("flux: Flutter kernel cache bypassed (--no-cache)");
        } else {
            eprintln!("flux: Flutter kernel cache miss");
        }
    }
    if !use_daemon {
        match fs::remove_file(state.join("resident-base.json")) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("invalidating resident Flutter compiler base"),
        }
    }
    let key_dir = KeyDirectory(cache.key_dir(&inputs.key));
    let bootstrap = key_dir.0.join("bootstrap.dart");
    if fs::read(&bootstrap).as_deref().ok() != Some(source.as_bytes()) {
        crate::cache::atomic_write(&bootstrap, source.as_bytes())?;
    }
    let started = SystemTime::now();
    let delta = resident
        .filter(|_| !refresh)
        .and_then(|resident| cache.delta(&inputs, resident, &bootstrap).ok());
    process::check(None)?;
    let compiled = compile(&bootstrap, delta).map_err(|mut error| {
        if let Some(diagnostics) = error.downcast_mut::<compiler::Diagnostics>() {
            diagnostics.test_sources = diagnostics.find_test_sources(root, &bootstrap, |line| {
                let suite = selection.call_sites.binary_search(&line).ok()?;
                Some(selection.suites.get(suite)?.path.as_path())
            });
        }
        error
    })?;
    ensure!(
        Inputs::read(root, selection)?.key == inputs.key,
        "Flutter compilation inputs changed during compilation; rerun the tests"
    );
    let packages = packages(root);
    for path in input_artifacts(&selection.sdk).iter().chain([
        &packages,
        &root.join("pubspec.yaml"),
        &bootstrap,
    ]) {
        unchanged(path, started)?;
    }
    for suite in selection.suites.iter() {
        unchanged(&suite.path, started)?;
        if let Some(config) = &suite.config {
            unchanged(config, started)?;
        }
        ensure!(
            super::suite_configuration(root, suite.path.clone())?.config == suite.config,
            "nearest Flutter test configuration changed during compilation; rerun the tests"
        );
    }
    let published = if fs::metadata(&compiled.kernel)?.len() > MAX_BYTES {
        Err(anyhow::anyhow!(
            "kernel exceeds the Flutter cache byte limit"
        ))
    } else {
        Manifest::new(
            &inputs,
            compiled.dependencies,
            &compiled.kernel,
            &bootstrap,
            started,
            verbose,
            selection.refresh_id,
        )?
        .context("compiler dependencies could not be validated for publication")
        .and_then(|manifest| cache.publish(workspace, &compiled.kernel, &manifest))
    };
    let (kernel, base) = match published {
        Ok((kernel, base)) => (kernel, Some(base)),
        Err(error) => {
            process::check(None)?;
            if verbose {
                eprintln!("flux: using private Flutter kernel: {error:#}");
            }
            (
                Kernel {
                    path: compiled.kernel,
                    _pin: None,
                },
                None,
            )
        }
    };
    Ok(Prepared { kernel, base })
}

pub(super) fn packages(root: &Path) -> PathBuf {
    root.join(".dart_tool/package_config.json")
}

struct Cache<'a> {
    state: &'a Path,
}

type Index = BTreeMap<String, Entry>;

#[derive(Deserialize, Serialize)]
struct Entry {
    generation: String,
    manifest_sha256: String,
    bytes: u64,
    last_use: u64,
}

impl Cache<'_> {
    fn key_dir(&self, key: &str) -> PathBuf {
        self.state.join("kernels").join(key)
    }

    fn lock(&self) -> Result<File> {
        lock(&self.state.join("index.lock"))
    }

    fn read_index(&self) -> Result<Index> {
        let path = self.state.join("index.json");
        match fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes).unwrap_or_default()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Index::new()),
            Err(error) => Err(error).context("reading Flutter kernel index"),
        }
    }

    fn write_index(&self, index: &Index) -> Result<()> {
        crate::cache::atomic_write(&self.state.join("index.json"), serde_json::to_vec(index)?)
    }

    fn lookup(
        &self,
        inputs: &Inputs,
        verbose: bool,
        refresh_id: Option<[u8; 16]>,
    ) -> Result<Option<Kernel>> {
        let (entry, dir, pin) = {
            let _index_guard = self.lock()?;
            let mut index = self.read_index()?;
            let Some(entry) = index.remove(&inputs.key) else {
                return Ok(None);
            };
            if !generation_name(&entry.generation) {
                return Ok(None);
            }
            let dir = self.key_dir(&inputs.key).join(&entry.generation);
            let Ok(pin) = pin(&dir) else {
                return Ok(None);
            };
            (entry, dir, pin)
        };
        let path = dir.join("test.dill");
        if let Err(error) = validate(&dir, &path, &entry, inputs, refresh_id) {
            process::check(None)?;
            if verbose {
                eprintln!("flux: Flutter kernel cache entry rejected: {error:#}");
            }
            return Ok(None);
        }
        {
            let _index_guard = self.lock()?;
            let mut index = self.read_index()?;
            let last_use = next_use(&index);
            if let Some(current) = index.get_mut(&inputs.key)
                && current.generation == entry.generation
            {
                current.last_use = last_use;
                if let Err(error) = self.write_index(&index)
                    && verbose
                {
                    eprintln!("flux: could not update Flutter kernel last use: {error:#}");
                }
            }
        }
        if verbose {
            eprintln!("flux: Flutter kernel cache hit");
        }
        Ok(Some(Kernel {
            path,
            _pin: Some(pin),
        }))
    }

    fn delta(&self, inputs: &Inputs, base: &Base, bootstrap: &Path) -> Result<Delta> {
        ensure!(base.key == inputs.key, "resident compiler key changed");
        let stored: Base =
            serde_json::from_slice(&fs::read(self.state.join("resident-base.json"))?)?;
        ensure!(*base == stored, "resident base was refreshed");
        let entry = self
            .read_index()?
            .remove(&inputs.key)
            .context("resident base was evicted")?;
        ensure!(
            entry.generation == base.generation && entry.manifest_sha256 == base.manifest_sha256,
            "resident generation changed"
        );
        let dir = self.key_dir(&inputs.key).join(&entry.generation);
        let _pin = pin(&dir)?;
        let manifest = load_manifest(&dir, &entry, inputs)?;
        let bootstrap = crate::package_config::file_uri(bootstrap)?;
        let mut digester = Digester::default();
        validate_kernel(&dir.join("test.dill"), &entry, &manifest, &mut digester)?;
        let mut changed = Vec::new();
        let mut dependencies = BTreeSet::new();
        for (uri, dependency) in manifest.dependencies {
            let url = Url::parse(&uri)?;
            let path = inputs.resolve(&url)?.canonicalize()?;
            ensure!(path == dependency.path, "resident dependency moved");
            if digester.file(&path)? != dependency.fingerprint {
                ensure!(uri != bootstrap, "resident bootstrap changed");
                changed.push(url.clone());
            }
            dependencies.insert(url);
        }
        ensure!(
            !changed.is_empty(),
            "no validated source edits for resident compilation"
        );
        Ok(Delta {
            changed,
            dependencies,
        })
    }

    fn publish(
        &self,
        workspace: &Path,
        kernel: &Path,
        manifest: &Manifest,
    ) -> Result<(Kernel, Base)> {
        let stage = tempfile::Builder::new()
            .prefix("gen-")
            .tempdir_in(workspace)?;
        let generation = stage.path().file_name().context("kernel generation name")?;
        let generation = generation
            .to_str()
            .context("non-UTF-8 kernel generation name")?;
        let dir = self.key_dir(&manifest.key).join(generation);
        let staged_kernel = stage.path().join("test.dill");
        let bytes = serde_json::to_vec(manifest)?;
        fs::write(stage.path().join("manifest.json"), &bytes)?;
        let manifest_sha256 = crate::cache::sha256_hex(&bytes);
        // Keep an independent name for the lock inode if the generation's pin is removed.
        let staged_pin = stage.path().join("pin");
        File::create(&staged_pin)?;
        fs::hard_link(&staged_pin, stage.path().join("pin.lock"))?;
        let _index_guard = self.lock()?;
        let mut index = self.read_index()?;
        let last_use = next_use(&index);
        let obsolete = self.admit(&mut index, manifest)?;
        index.insert(
            manifest.key.clone(),
            Entry {
                generation: generation.to_owned(),
                manifest_sha256: manifest_sha256.clone(),
                bytes: manifest.kernel.bytes,
                last_use,
            },
        );
        fs::hard_link(kernel, staged_kernel)?;
        process::check(None)?;
        fs::rename(stage.path(), &dir)?;
        let pin = match pin(&dir).and_then(|pin| {
            self.write_index(&index)?;
            Ok(pin)
        }) {
            Ok(pin) => pin,
            Err(error) => {
                let _ = fs::remove_dir_all(&dir);
                return Err(error);
            }
        };
        for generation in obsolete {
            if fs::remove_dir_all(&generation).is_ok()
                && let Some(key_dir) = generation.parent()
            {
                retire_bootstrap(key_dir);
            }
        }
        Ok((
            Kernel {
                path: dir.join("test.dill"),
                _pin: Some(pin),
            },
            Base {
                key: manifest.key.clone(),
                generation: generation.to_owned(),
                manifest_sha256,
            },
        ))
    }

    fn admit(&self, index: &mut Index, manifest: &Manifest) -> Result<Vec<PathBuf>> {
        // Count retired generations too: a reader can outlive its index entry.
        let mut generations = self.generations(index)?;
        let mut count = generations.len() + 1;
        let mut bytes = generations
            .iter()
            .fold(manifest.kernel.bytes, |sum, generation| {
                sum.saturating_add(generation.bytes)
            });
        generations.sort_unstable_by(|a, b| {
            let rank = |generation: &Generation| {
                (
                    generation.last_use.is_some() && generation.key != manifest.key,
                    generation.last_use.unwrap_or_default(),
                )
            };
            rank(a).cmp(&rank(b)).then_with(|| a.dir.cmp(&b.dir))
        });
        let mut obsolete = Vec::new();
        for generation in generations {
            if count <= MAX_KERNELS
                && bytes <= MAX_BYTES
                && generation.last_use.is_some()
                && generation.key != manifest.key
            {
                break;
            }
            if !inactive(&generation.dir) {
                continue;
            }
            if generation.last_use.is_some() {
                index.remove(&generation.key);
            }
            count -= 1;
            bytes -= generation.bytes;
            obsolete.push(generation.dir);
        }
        ensure!(
            count <= MAX_KERNELS && bytes <= MAX_BYTES,
            "active readers prevent Flutter kernel cache admission"
        );
        Ok(obsolete)
    }

    fn generations(&self, index: &Index) -> Result<Vec<Generation>> {
        let mut generations = Vec::new();
        for item in fs::read_dir(self.state.join("kernels"))? {
            let item = item?;
            let Ok(key) = item.file_name().into_string() else {
                continue;
            };
            if key.len() != 64
                || !key.bytes().all(|b| b.is_ascii_hexdigit())
                || !item.file_type()?.is_dir()
            {
                continue;
            }
            let indexed = index.get(&key);
            for generation in fs::read_dir(item.path())? {
                let generation = generation?;
                let Ok(name) = generation.file_name().into_string() else {
                    continue;
                };
                if !generation_name(&name) || !generation.file_type()?.is_dir() {
                    continue;
                }
                let dir = generation.path();
                let bytes = match fs::symlink_metadata(dir.join("test.dill")) {
                    Ok(meta) if meta.is_file() => meta.len(),
                    Ok(_) => 0,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
                    Err(error) => return Err(error.into()),
                };
                generations.push(Generation {
                    key: key.clone(),
                    dir,
                    bytes,
                    last_use: indexed
                        .filter(|entry| entry.generation == name)
                        .map(|entry| entry.last_use),
                });
            }
        }
        Ok(generations)
    }
}

struct Generation {
    key: String,
    dir: PathBuf,
    bytes: u64,
    last_use: Option<u64>,
}

struct KeyDirectory(PathBuf);

impl Drop for KeyDirectory {
    fn drop(&mut self) {
        retire_bootstrap(&self.0);
    }
}

fn retire_bootstrap(dir: &Path) {
    if let Ok(mut entries) = fs::read_dir(dir)
        && entries
            .next()
            .is_some_and(|entry| entry.is_ok_and(|e| e.file_name() == "bootstrap.dart"))
        && entries.next().is_none()
    {
        let _ = fs::remove_file(dir.join("bootstrap.dart"));
        let _ = fs::remove_dir(dir);
    }
}

fn generation_name(name: &str) -> bool {
    name.strip_prefix("gen-")
        .is_some_and(|id| id.len() == 6 && id.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn next_use(index: &Index) -> u64 {
    index
        .values()
        .map(|entry| entry.last_use)
        .max()
        .unwrap_or(0)
        .saturating_add(1)
}

fn lock(path: &Path) -> Result<File> {
    let file = open_lock(path)?;
    wait_exclusive(&file, path)?;
    Ok(file)
}

fn open_lock(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

fn wait_exclusive(file: &File, path: &Path) -> Result<()> {
    loop {
        process::check(None)?;
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) => std::thread::sleep(process::POLL),
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("locking {}", path.display()));
            }
        }
    }
}

fn pin(dir: &Path) -> Result<File> {
    ensure!(
        fs::symlink_metadata(dir)?.is_dir(),
        "invalid kernel generation directory"
    );
    ensure!(
        fs::symlink_metadata(dir.join("pin"))?.is_file(),
        "invalid kernel generation pin"
    );
    let file = File::open(dir.join("pin.lock"))?;
    file.try_lock_shared()?;
    Ok(file)
}

fn inactive(dir: &Path) -> bool {
    // The caller holds the index lock, so no new reader can pin before eviction.
    let open = |name: &str| File::options().read(true).write(true).open(dir.join(name));
    open("pin.lock")
        .or_else(|error| match error.kind() {
            // Either hard link can preserve the inode. Never recreate a lost lock.
            io::ErrorKind::NotFound => open("pin"),
            _ => Err(error),
        })
        .is_ok_and(|file| file.try_lock().is_ok())
}

struct Inputs {
    key: String,
    packages: BTreeMap<String, Url>,
}

impl Inputs {
    fn read(root: &Path, selection: &Selection<'_>) -> Result<Self> {
        let sdk = &selection.sdk;
        let packages = packages(root);
        let config = fs::read(&packages).context("reading Flutter package configuration")?;
        let manifest = fs::read(root.join("pubspec.yaml")).context("reading Flutter pubspec")?;
        let mut hash = Sha256::new(&SHA256);
        for bytes in [
            b"flux-flutter-kernel".as_slice(),
            &VERSION.to_le_bytes(),
            root.as_os_str().as_encoded_bytes(),
            std::env::consts::OS.as_bytes(),
            std::env::consts::ARCH.as_bytes(),
            sdk.root.as_os_str().as_encoded_bytes(),
            &config,
            &manifest,
            selection.source.as_bytes(),
        ] {
            hash_part(&mut hash, bytes);
        }
        for option in compiler::OPTIONS {
            hash_part(&mut hash, option.as_bytes());
        }
        let defines: BTreeMap<_, _> = sdk
            .defines
            .iter()
            .chain(selection.defines.iter())
            .filter_map(|define| define.split_once('='))
            .collect();
        for (name, value) in defines {
            hash_part(&mut hash, name.as_bytes());
            hash_part(&mut hash, value.as_bytes());
        }
        let mut digester = Digester::default();
        for path in &input_artifacts(sdk) {
            hash_part(&mut hash, path.as_os_str().as_encoded_bytes());
            hash_part(&mut hash, digester.file(path)?.sha256.as_bytes());
        }
        let base = Url::parse(&crate::package_config::file_uri(&packages)?)?;
        let config: PackageConfig = serde_json::from_slice(&config)?;
        let packages = config
            .packages
            .into_iter()
            .filter_map(|package| {
                let root = as_directory(base.join(&package.root_uri).ok()?).ok()?;
                let library = as_directory(root.join(&package.package_uri).ok()?).ok()?;
                Some((package.name, library))
            })
            .collect();
        Ok(Self {
            key: hex_digest(hash),
            packages,
        })
    }

    fn resolve(&self, uri: &Url) -> Result<PathBuf> {
        let file;
        let uri = match uri.scheme() {
            "file" => uri,
            "package" => {
                let (name, relative) = uri
                    .path()
                    .split_once('/')
                    .context("invalid package dependency URI")?;
                let library = self
                    .packages
                    .get(name)
                    .context("unresolved package dependency URI")?;
                file = library.join(relative)?;
                &file
            }
            _ => anyhow::bail!("untracked compiler dependency scheme {}", uri.scheme()),
        };
        uri.to_file_path()
            .map_err(|()| anyhow::anyhow!("invalid compiler file URI"))
    }
}

fn input_artifacts(sdk: &SdkArtifacts) -> [PathBuf; 6] {
    [
        sdk.runtime.clone(),
        sdk.snapshot.clone(),
        sdk.patched.join("platform_strong.dill"),
        sdk.patched.join("vm_outline_strong.dill"),
        sdk.versions[0].clone(),
        sdk.versions[1].clone(),
    ]
}

fn as_directory(mut uri: Url) -> Result<Url> {
    if !uri.path().ends_with('/') {
        uri.path_segments_mut()
            .ok()
            .context("invalid package directory URI")?
            .push("");
    }
    Ok(uri)
}

#[derive(Deserialize)]
struct PackageConfig {
    packages: Vec<PackageLocation>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackageLocation {
    name: String,
    root_uri: String,
    #[serde(default)]
    package_uri: String,
}

#[derive(Deserialize, Serialize)]
struct Manifest {
    version: u32,
    key: String,
    kernel: Fingerprint,
    dependencies: BTreeMap<String, Dependency>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh_id: Option<[u8; 16]>,
}

#[derive(Deserialize, Serialize)]
struct Dependency {
    path: PathBuf,
    fingerprint: Fingerprint,
}

impl Manifest {
    fn new(
        inputs: &Inputs,
        uris: BTreeSet<Url>,
        kernel: &Path,
        bootstrap: &Path,
        started: SystemTime,
        verbose: bool,
        refresh_id: Option<[u8; 16]>,
    ) -> Result<Option<Self>> {
        let mut digester = Digester::default();
        let mut dependencies = BTreeMap::new();
        let mut route = BTreeSet::new();
        let bootstrap_uri = crate::package_config::file_uri(bootstrap)?;
        for uri in uris {
            let Ok(resolved) = inputs.resolve(&uri) else {
                return Ok(None);
            };
            let path = resolved.canonicalize()?;
            let fingerprint = digester.file(&path)?;
            unchanged(&resolved, started)?;
            ensure!(
                resolved.canonicalize()? == path,
                "Flutter compiler dependency moved during compilation"
            );
            // Only the generated bootstrap lives under our own mutable cache directories.
            if uri.as_str() != bootstrap_uri {
                record_parents(&path, &mut route);
                if (cfg!(windows) || resolved != path)
                    && let Err(error) = record_link_route(&resolved, &path, &mut route)
                {
                    if verbose {
                        eprintln!(
                            "flux: could not trace compiler dependency {}: {error:#}",
                            resolved.display()
                        );
                    }
                    return Ok(None);
                }
            }
            dependencies.insert(uri.into(), Dependency { path, fingerprint });
        }
        let kernel = digester.file(kernel)?;
        // A directory or an intermediate link can move without changing the source timestamp.
        if let Some(path) = route
            .iter()
            .find(|path| !changed_at(path).is_ok_and(|changed| changed < started))
        {
            if verbose {
                eprintln!(
                    "flux: could not verify unchanged compiler dependency path: {}",
                    path.display()
                );
            }
            return Ok(None);
        }
        Ok(Some(Self {
            version: VERSION,
            key: inputs.key.clone(),
            kernel,
            dependencies,
            refresh_id,
        }))
    }
}

fn load_manifest(dir: &Path, entry: &Entry, inputs: &Inputs) -> Result<Manifest> {
    let bytes = fs::read(dir.join("manifest.json"))?;
    ensure!(
        crate::cache::sha256_hex(&bytes) == entry.manifest_sha256,
        "kernel manifest integrity check failed"
    );
    let manifest: Manifest = serde_json::from_slice(&bytes)?;
    ensure!(
        manifest.version == VERSION && manifest.key == inputs.key,
        "invalid kernel manifest identity"
    );
    let bootstrap = dir
        .parent()
        .context("missing kernel key directory")?
        .join("bootstrap.dart");
    let bootstrap = crate::package_config::file_uri(&bootstrap)?;
    ensure!(
        manifest.dependencies.contains_key(&bootstrap),
        "missing bootstrap dependency"
    );
    Ok(manifest)
}

fn validate(
    dir: &Path,
    kernel: &Path,
    entry: &Entry,
    inputs: &Inputs,
    refresh_id: Option<[u8; 16]>,
) -> Result<()> {
    let manifest = load_manifest(dir, entry, inputs)?;
    ensure!(
        refresh_id.is_none() || refresh_id == manifest.refresh_id,
        "kernel was not published by this refresh"
    );
    let mut digester = Digester::default();
    for (uri, dependency) in &manifest.dependencies {
        let path = inputs.resolve(&Url::parse(uri)?)?.canonicalize()?;
        ensure!(
            path == dependency.path && digester.file(&path)? == dependency.fingerprint,
            "Flutter compiler dependency changed: {}",
            path.display()
        );
    }
    validate_kernel(kernel, entry, &manifest, &mut digester)
}

fn validate_kernel(
    kernel: &Path,
    entry: &Entry,
    manifest: &Manifest,
    digester: &mut Digester,
) -> Result<()> {
    let meta = fs::symlink_metadata(kernel)?;
    ensure!(
        meta.is_file()
            && meta.len() == entry.bytes
            && entry.bytes == manifest.kernel.bytes
            && digester.file(kernel)? == manifest.kernel,
        "kernel integrity check failed"
    );
    Ok(())
}

#[derive(Deserialize, PartialEq, Eq, Serialize)]
struct Fingerprint {
    bytes: u64,
    sha256: String,
}

fn record_parents(path: &Path, parents: &mut BTreeSet<PathBuf>) {
    for dir in path.ancestors().skip(1) {
        if parents.contains(dir) {
            break;
        }
        parents.insert(dir.to_owned());
    }
}

fn record_link_route(path: &Path, canonical: &Path, route: &mut BTreeSet<PathBuf>) -> Result<()> {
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

// A newly reported URI has no precompile digest. Check its filesystem change time
// before associating a postcompile digest with that build.
fn unchanged(path: &Path, started: SystemTime) -> Result<()> {
    let resolved = path.canonicalize()?;
    ensure!(
        changed_at(path)? < started && (resolved == path || changed_at(&resolved)? < started),
        "Flutter compilation input changed during compilation: {}. Rerun the tests.",
        path.display()
    );
    Ok(())
}

#[cfg(unix)]
fn changed_at(path: &Path) -> Result<SystemTime> {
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
fn changed_at(path: &Path) -> Result<SystemTime> {
    use std::mem::{MaybeUninit, size_of};
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FileBasicInfo,
        GetFileInformationByHandleEx,
    };
    let handle = File::options()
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
        return Err(io::Error::last_os_error().into());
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

struct Digester([u8; 65536]);

impl Default for Digester {
    fn default() -> Self {
        Self([0; 65536])
    }
}

impl Digester {
    fn file(&mut self, path: &Path) -> Result<Fingerprint> {
        let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file(),
            "not a regular Flutter compilation input: {}",
            path.display()
        );
        let mut hash = Sha256::new(&SHA256);
        let mut bytes = 0;
        loop {
            process::check(None)?;
            let size = file.read(&mut self.0)?;
            if size == 0 {
                break;
            }
            hash.update(&self.0[..size]);
            bytes += size as u64;
        }
        ensure!(
            bytes == meta.len(),
            "Flutter compilation input changed while reading {}",
            path.display()
        );
        Ok(Fingerprint {
            bytes,
            sha256: hex_digest(hash),
        })
    }
}

fn hash_part(hash: &mut Sha256, part: &[u8]) {
    hash.update(&(part.len() as u64).to_le_bytes());
    hash.update(part);
}

fn hex_digest(hash: Sha256) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = hash.finish();
    let mut hex = String::with_capacity(digest.as_ref().len() * 2);
    for &byte in digest.as_ref() {
        hex.push(HEX[(byte >> 4) as usize] as char);
        hex.push(HEX[(byte & 15) as usize] as char);
    }
    hex
}
