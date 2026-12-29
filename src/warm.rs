//! Repeat-`get` fast path.
//!
//! Once `pubspec.lock` is up to date, `get` only restores the install outputs
//! in `.dart_tool/`. Cache those outputs to avoid parsing every package's
//! pubspec again.
//!
//! Mutable sources (`path:`, `git:`, and SDK packages) can change without
//! touching the lock, so their pubspec mtime and length are recorded and
//! re-checked on every hit.

use crate::cache::{self, Cache};
use crate::package_config::{Entry, ROOT_URI};
use crate::pubdev::default_metadata_cache;
use crate::pubspec::{Pubspec, Source};
use crate::resolver::Resolution;
use crate::sdk::Sdk;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use url::Url;

const CACHE_FORMAT: &str = "flux-warm-2";

/// Install outputs that would otherwise require parsing package pubspecs.
pub(crate) struct WarmData {
    pub packages: Vec<Entry>,
    pub package_graph: String,
}

#[derive(Serialize, Deserialize)]
struct WarmEntry {
    /// Hash of the input snapshot and cached payload.
    key: String,
    /// The finished `package_config.json` package list.
    packages: Vec<Entry>,
    /// Non-hosted package pubspecs, revalidated on every hit.
    volatile: Vec<Volatile>,
    /// Pre-serialized `package_graph.json` content.
    package_graph: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Volatile {
    path: String,
    len: u64,
    mtime_ns: u64,
}

#[derive(PartialEq, Eq)]
pub(crate) struct InputSnapshot {
    pubspec: Vec<u8>,
    lock: Vec<u8>,
    overrides: Option<String>,
}

impl InputSnapshot {
    pub(crate) fn new(pubspec: Vec<u8>, lock: Vec<u8>, overrides: Option<String>) -> Self {
        Self {
            pubspec,
            lock,
            overrides,
        }
    }

    pub(crate) fn read(project_dir: &Path) -> Result<Self> {
        Ok(Self {
            pubspec: std::fs::read(project_dir.join("pubspec.yaml"))
                .context("reading pubspec.yaml for the warm cache")?,
            lock: std::fs::read(project_dir.join("pubspec.lock"))
                .context("reading pubspec.lock for the warm cache")?,
            overrides: crate::pubspec::Pubspec::read_dependency_overrides(project_dir)?,
        })
    }
}

pub(crate) fn warm_dir() -> Option<PathBuf> {
    Some(default_metadata_cache()?.join("warm"))
}

/// One entry per project, so stale inputs overwrite rather than accumulate.
fn cache_file(warm_dir: &Path, project_dir: &Path) -> PathBuf {
    let name = cache::sha256_hex(project_dir.as_os_str().as_encoded_bytes());
    warm_dir.join(format!("{name}.json"))
}

fn cache_key(
    project_dir: &Path,
    sdk: &Sdk,
    inputs: &InputSnapshot,
    graph: &str,
    packages: &[Entry],
    volatile: &[Volatile],
) -> Result<String> {
    let cache = Cache::new(false)?;
    let dart = sdk.dart_version.to_string();
    let flutter = sdk.flutter_version.as_ref().map(ToString::to_string);
    let mut hash = Sha256::new();
    for part in [
        CACHE_FORMAT.as_bytes(),
        project_dir.as_os_str().as_encoded_bytes(),
        env!("CARGO_PKG_VERSION").as_bytes(),
        cache.root().as_os_str().as_encoded_bytes(),
        dart.as_bytes(),
        sdk.flutter_root
            .as_deref()
            .map_or(&[], |root| root.as_os_str().as_encoded_bytes()),
        flutter.as_deref().unwrap_or_default().as_bytes(),
        &inputs.pubspec,
        &inputs.lock,
    ] {
        hash.update(part);
        hash.update([0]);
    }
    if let Some(overrides) = &inputs.overrides {
        hash.update([1]);
        hash.update(overrides.len().to_le_bytes());
        hash.update(overrides.as_bytes());
    }
    // Bind the whole payload to its inputs so partial entries also miss.
    serde_json::to_writer(&mut hash, &(packages, volatile))?;
    hash.update(graph.as_bytes());
    Ok(format!("{:x}", hash.finalize()))
}

/// Return the cached package list when the inputs and every recorded package
/// still match what is on disk.
pub(crate) fn lookup_in(
    warm_dir: &Path,
    project_dir: &Path,
    sdk: &Sdk,
) -> Result<Option<WarmData>> {
    let file = cache_file(warm_dir, project_dir);
    let Ok(inputs) = InputSnapshot::read(project_dir) else {
        return Ok(None);
    };
    let Ok(text) = std::fs::read(&file) else {
        return Ok(None);
    };
    let Ok(entry) = serde_json::from_slice::<WarmEntry>(&text) else {
        return Ok(None);
    };
    if entry.key
        != cache_key(
            project_dir,
            sdk,
            &inputs,
            &entry.package_graph,
            &entry.packages,
            &entry.volatile,
        )?
        || !volatile_matches(&entry.volatile)
        || !packages_present(&entry.packages)
    {
        return Ok(None);
    }
    Ok(Some(WarmData {
        packages: entry.packages,
        package_graph: entry.package_graph,
    }))
}

/// Record the result of a successful `get` so the next run can skip the work.
/// Best-effort: a failure here must never fail the command.
pub(crate) fn record(
    warm_dir: Option<&Path>,
    project_dir: &Path,
    sdk: &Sdk,
    inputs: Option<&InputSnapshot>,
    resolution: &Resolution,
    packages: Vec<Entry>,
    package_graph: String,
) {
    if let (Some(dir), Some(inputs)) = (warm_dir, inputs) {
        let _ = record_in(
            dir,
            project_dir,
            sdk,
            inputs,
            resolution,
            packages,
            package_graph,
        );
    }
}

pub(crate) fn record_in(
    warm_dir: &Path,
    project_dir: &Path,
    sdk: &Sdk,
    inputs: &InputSnapshot,
    resolution: &Resolution,
    packages: Vec<Entry>,
    package_graph: String,
) -> Result<()> {
    let file = cache_file(warm_dir, project_dir);
    let current = InputSnapshot::read(project_dir)?;
    if &current != inputs {
        return Ok(());
    }

    let mut volatile = Vec::new();
    for package in resolution.packages.values() {
        if !matches!(
            package.source,
            Source::Path { .. } | Source::Git { .. } | Source::Sdk { .. }
        ) {
            continue;
        }
        let Some(entry) = resolved_volatile(package) else {
            return Ok(());
        };
        volatile.push(entry);
    }

    let key = cache_key(
        project_dir,
        sdk,
        inputs,
        &package_graph,
        &packages,
        &volatile,
    )?;
    let entry = WarmEntry {
        key,
        packages,
        volatile,
        package_graph,
    };
    let text = serde_json::to_vec(&entry)?;
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    cache::atomic_write(&file, text)?;
    Ok(())
}

fn resolved_volatile(package: &crate::resolver::ResolvedPackage) -> Option<Volatile> {
    let path = package.dir.as_ref()?.join("pubspec.yaml");
    let before = stat_volatile(&path)?;
    let (current, _) = Pubspec::load(&path).ok()?;
    if current != package.pubspec {
        return None;
    }
    let after = stat_volatile(&path)?;
    (before == after).then_some(after)
}

fn packages_present(packages: &[Entry]) -> bool {
    packages.iter().all(|entry| {
        // The root entry is the project's own pubspec, already read.
        if entry.root_uri == ROOT_URI {
            return true;
        }
        entry_path(&entry.root_uri).is_some_and(|dir| dir.join("pubspec.yaml").is_file())
    })
}

fn entry_path(root_uri: &str) -> Option<PathBuf> {
    let url = Url::parse(root_uri).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    url.to_file_path().ok()
}

fn volatile_matches(entries: &[Volatile]) -> bool {
    entries
        .iter()
        .all(|entry| stat_volatile(Path::new(&entry.path)).as_ref() == Some(entry))
}

fn stat_volatile(path: &Path) -> Option<Volatile> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime_ns = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0);
    Some(Volatile {
        path: path.to_string_lossy().into_owned(),
        len: meta.len(),
        mtime_ns,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package_config::{self, Entry};
    use crate::resolver::{ResolvedPackage, ResolvedSdks};
    use crate::version::Version;
    use std::collections::BTreeMap;

    fn fake_sdk(root: &Path) -> Sdk {
        std::fs::create_dir_all(root.join("bin/cache/dart-sdk")).unwrap();
        std::fs::write(root.join("bin/cache/dart-sdk/version"), "3.14.2\n").unwrap();
        std::fs::write(
            root.join("bin/cache/flutter.version.json"),
            r#"{"frameworkVersion":"3.50.2"}"#,
        )
        .unwrap();
        Sdk::from_flutter_root(root).unwrap()
    }

    fn write_entry(
        warm: &Path,
        project_dir: &Path,
        sdk: &Sdk,
        packages: Vec<Entry>,
        volatile: Vec<Volatile>,
    ) {
        let inputs = InputSnapshot::read(project_dir).unwrap();
        let graph = r#"{"configVersion":1,"roots":["app"],"packages":[{"name":"app","version":"","dependencies":["pkg"]},{"name":"pkg","version":"1.0.0","dependencies":[]}]}"#.to_owned();
        let key = cache_key(project_dir, sdk, &inputs, &graph, &packages, &volatile).unwrap();
        let entry = WarmEntry {
            key,
            packages,
            volatile,
            package_graph: graph,
        };
        std::fs::create_dir_all(warm).unwrap();
        cache::atomic_write(
            &cache_file(warm, project_dir),
            serde_json::to_vec(&entry).unwrap(),
        )
        .unwrap();
    }

    fn setup(tmp: &Path) -> (PathBuf, PathBuf, Sdk, PathBuf, Vec<Entry>) {
        let project = tmp.join("app");
        let pkg = tmp.join("pkg");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(project.join("pubspec.yaml"), "name: app\n").unwrap();
        std::fs::write(project.join("pubspec.lock"), "packages: {}\n").unwrap();
        std::fs::write(pkg.join("pubspec.yaml"), "name: pkg\n").unwrap();
        let sdk = fake_sdk(&tmp.join("flutter"));
        let packages = vec![
            Entry {
                name: "pkg".into(),
                root_uri: package_config::file_uri(&pkg).unwrap(),
                package_uri: "lib/".into(),
                language_version: "3.0".into(),
            },
            Entry {
                name: "app".into(),
                root_uri: ROOT_URI.into(),
                package_uri: "lib/".into(),
                language_version: "3.14".into(),
            },
        ];
        (project, pkg, sdk, tmp.join("warm"), packages)
    }

    #[test]
    fn hits_until_inputs_or_packages_change() {
        let tmp = tempfile::tempdir().unwrap();
        let (project, pkg, sdk, warm, packages) = setup(tmp.path());
        write_entry(&warm, &project, &sdk, packages, vec![]);
        assert!(lookup_in(&warm, &project, &sdk).unwrap().is_some());

        // Any pubspec byte change invalidates the entry.
        std::fs::write(project.join("pubspec.yaml"), "name: app\n# edit\n").unwrap();
        assert!(lookup_in(&warm, &project, &sdk).unwrap().is_none());
        std::fs::write(project.join("pubspec.yaml"), "name: app\n").unwrap();
        assert!(lookup_in(&warm, &project, &sdk).unwrap().is_some());

        // A deleted cached package invalidates the entry.
        std::fs::remove_file(pkg.join("pubspec.yaml")).unwrap();
        assert!(lookup_in(&warm, &project, &sdk).unwrap().is_none());
    }

    #[test]
    fn volatile_pubspecs_are_revalidated() {
        let tmp = tempfile::tempdir().unwrap();
        let (project, pkg, sdk, warm, packages) = setup(tmp.path());
        let volatile = vec![stat_volatile(&pkg.join("pubspec.yaml")).unwrap()];
        write_entry(&warm, &project, &sdk, packages, volatile);
        assert!(lookup_in(&warm, &project, &sdk).unwrap().is_some());

        std::fs::write(pkg.join("pubspec.yaml"), "name: pkg\n# changed\n").unwrap();
        assert!(lookup_in(&warm, &project, &sdk).unwrap().is_none());
    }

    #[test]
    fn a_missing_lockfile_disables_the_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let (project, _pkg, sdk, warm, packages) = setup(tmp.path());
        write_entry(&warm, &project, &sdk, packages, vec![]);
        std::fs::remove_file(project.join("pubspec.lock")).unwrap();
        assert!(lookup_in(&warm, &project, &sdk).unwrap().is_none());
    }

    fn resolution_for(pkg: &Path, source: Source) -> Resolution {
        let mut resolved = BTreeMap::new();
        resolved.insert(
            "pkg".to_string(),
            ResolvedPackage {
                name: "pkg".into(),
                version: Version::parse("1.0.0").unwrap(),
                source,
                pubspec: Pubspec::parse("name: pkg\n").unwrap(),
                label: "direct main",
                dir: Some(pkg.to_path_buf()),
                archive_url: None,
                archive_sha256: None,
                resolved_ref: None,
            },
        );
        Resolution {
            packages: resolved,
            sdks: ResolvedSdks::default(),
        }
    }

    #[test]
    fn record_in_then_lookup_in_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let (project, pkg, sdk, warm, packages) = setup(tmp.path());
        let resolution = resolution_for(
            &pkg,
            Source::Path {
                path: pkg.to_string_lossy().into_owned(),
            },
        );
        let inputs = InputSnapshot::read(&project).unwrap();
        let root = Pubspec::parse("name: app\n").unwrap();
        let graph = package_config::serialize_graph(&root, &resolution).unwrap();

        record_in(
            &warm,
            &project,
            &sdk,
            &inputs,
            &resolution,
            packages.clone(),
            graph,
        )
        .unwrap();
        let data = lookup_in(&warm, &project, &sdk).unwrap().unwrap();
        assert_eq!(data.packages, packages);

        // A path package's pubspec is stat-checked on every hit.
        std::fs::write(pkg.join("pubspec.yaml"), "name: pkg\n# changed\n").unwrap();
        assert!(lookup_in(&warm, &project, &sdk).unwrap().is_none());
    }

    #[test]
    fn recording_skips_mutable_pubspecs_changed_since_resolution() {
        let tmp = tempfile::tempdir().unwrap();
        let (project, pkg, sdk, warm, packages) = setup(tmp.path());
        let resolution = resolution_for(
            &pkg,
            Source::Path {
                path: pkg.to_string_lossy().into_owned(),
            },
        );
        let inputs = InputSnapshot::read(&project).unwrap();
        let root = Pubspec::parse("name: app\n").unwrap();
        let graph = package_config::serialize_graph(&root, &resolution).unwrap();
        std::fs::write(
            pkg.join("pubspec.yaml"),
            "name: pkg\nenvironment:\n  sdk: ^3.0.0\n",
        )
        .unwrap();

        record_in(&warm, &project, &sdk, &inputs, &resolution, packages, graph).unwrap();
        assert!(!cache_file(&warm, &project).exists());
    }

    #[test]
    fn recording_skips_missing_mutable_pubspecs() {
        let tmp = tempfile::tempdir().unwrap();
        let (project, pkg, sdk, warm, packages) = setup(tmp.path());
        let resolution = resolution_for(
            &pkg,
            Source::Path {
                path: pkg.to_string_lossy().into_owned(),
            },
        );
        let inputs = InputSnapshot::read(&project).unwrap();
        let root = Pubspec::parse("name: app\n").unwrap();
        let graph = package_config::serialize_graph(&root, &resolution).unwrap();
        std::fs::remove_file(pkg.join("pubspec.yaml")).unwrap();

        record_in(&warm, &project, &sdk, &inputs, &resolution, packages, graph).unwrap();
        assert!(!cache_file(&warm, &project).exists());
    }

    #[test]
    fn sdk_pubspecs_are_revalidated() {
        let tmp = tempfile::tempdir().unwrap();
        let (project, pkg, sdk, warm, packages) = setup(tmp.path());
        let resolution = resolution_for(
            &pkg,
            Source::Sdk {
                sdk: "flutter".into(),
            },
        );
        let inputs = InputSnapshot::read(&project).unwrap();
        let root = Pubspec::parse("name: app\n").unwrap();
        let graph = package_config::serialize_graph(&root, &resolution).unwrap();

        record_in(&warm, &project, &sdk, &inputs, &resolution, packages, graph).unwrap();
        assert!(lookup_in(&warm, &project, &sdk).unwrap().is_some());

        std::fs::write(pkg.join("pubspec.yaml"), "name: pkg\n# changed\n").unwrap();
        assert!(lookup_in(&warm, &project, &sdk).unwrap().is_none());
    }

    #[test]
    fn recording_skips_inputs_changed_since_the_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let (project, pkg, sdk, warm, packages) = setup(tmp.path());
        let resolution = resolution_for(
            &pkg,
            Source::Path {
                path: pkg.to_string_lossy().into_owned(),
            },
        );
        let inputs = InputSnapshot::read(&project).unwrap();
        let root = Pubspec::parse("name: app\n").unwrap();
        let graph = package_config::serialize_graph(&root, &resolution).unwrap();
        std::fs::write(project.join("pubspec.yaml"), "name: app\n# edited\n").unwrap();

        record_in(&warm, &project, &sdk, &inputs, &resolution, packages, graph).unwrap();
        assert!(!cache_file(&warm, &project).exists());
    }
}
