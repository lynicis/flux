//! CLI command implementations.

mod inspect;
mod install;

pub use inspect::{deps, info, outdated, search};
pub use install::{add, get, remove, upgrade};

use crate::MAX_CONCURRENT_REQUESTS;
use crate::cache::{self, Cache};
use crate::lockfile::{LockSource, LockedPackage, Lockfile};
use crate::provider::NetworkProvider;
use crate::pubdev::{Client, SharedHttp};
use crate::pubspec::{self, Pubspec};
use crate::resolver::{HostedVersionFloors, LockedPackages, Resolution, Resolver};
use crate::scripts;
use crate::sdk::Sdk;
use anyhow::{Context, Result, bail};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub struct Project {
    pub dir: PathBuf,
    pub pubspec: Pubspec,
    pub text: String,
    pub(crate) overrides: Option<String>,
    pub sdk: Sdk,
    pub cache: Cache,
    pub client: Client,
    pub lock: Option<Lockfile>,
}

impl Project {
    pub fn load(dir: Option<&Path>, offline: bool, verbose: bool) -> Result<Self> {
        let dir = find_project_dir(dir)?;
        let sdk = Sdk::detect()?;
        Self::load_at(dir, sdk, offline, verbose)
    }

    /// Load a project whose directory and SDK are already resolved.
    pub fn load_at(dir: PathBuf, sdk: Sdk, offline: bool, verbose: bool) -> Result<Self> {
        let (mut pubspec, text) = Pubspec::load(&dir.join("pubspec.yaml"))?;
        let overrides = Pubspec::read_dependency_overrides(&dir)?;
        pubspec.apply_dependency_overrides(overrides.as_deref())?;
        let http = SharedHttp::default();
        let cache = Cache::new_with_http(offline, http.clone())?;
        let client =
            Client::with_http_and_root(offline, http, crate::pubdev::default_metadata_cache())
                .always_revalidate();
        let lock = Lockfile::load(&dir.join("pubspec.lock"))?;
        if verbose {
            eprintln!("flux {}", env!("CARGO_PKG_VERSION"));
            eprintln!(
                "project: {} ({} {})",
                dir.display(),
                pubspec.name,
                pubspec
                    .version
                    .as_ref()
                    .map(|v| v.to_string())
                    .unwrap_or_default()
            );
            eprintln!(
                "Dart {} / Flutter {}",
                sdk.dart_version,
                sdk.flutter_version
                    .as_ref()
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "none".into())
            );
            eprintln!("pub cache: {}", cache.root().display());
        }
        Ok(Self {
            dir,
            pubspec,
            text,
            overrides,
            sdk,
            cache,
            client,
            lock,
        })
    }

    pub(crate) fn resolve(
        &self,
        pubspec: &Pubspec,
        locked: LockedPackages,
        upgrading: bool,
    ) -> Result<Resolution> {
        let mut floors = HostedVersionFloors::new();
        // The lockfile names most of the graph, so fetch it in one parallel
        // batch before PubGrub walks dependencies one package at a time.
        if let Some(lock) = &self.lock {
            let hosted = lock
                .packages
                .iter()
                .filter_map(|(name, entry)| match &entry.source {
                    LockSource::Hosted { url, .. } => {
                        let host = crate::pubdev::normalize_host(Some(url));
                        if upgrading {
                            floors.insert(name.clone(), (host.clone(), entry.version.clone()));
                        }
                        Some((name.clone(), host))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            self.client.prefetch(&hosted);
        }
        let mut provider = NetworkProvider::new(&self.client, &self.cache);
        let mut resolver = Resolver::new(&mut provider, &self.sdk, self.dir.clone(), locked);
        resolver.resolve_with_floors(pubspec, &floors)
    }

    pub(crate) fn locked_packages(&self) -> LockedPackages {
        self.lock.as_ref().map(Lockfile::locked).unwrap_or_default()
    }
}

/// Resolve the on-disk directory of a locked package entry, enforcing git subdir containment.
pub(crate) fn lock_entry_dir(
    project: &Project,
    name: &str,
    entry: &LockedPackage,
) -> Result<PathBuf> {
    match &entry.source {
        LockSource::Hosted { url, .. } => project
            .cache
            .hosted_cached(name, &entry.version.to_string(), Some(url))
            .with_context(|| {
                format!(
                    "`{name} {}` is not in the pub cache; run `flux get` online",
                    entry.version
                )
            }),
        LockSource::Sdk { name: sdk_name } => project
            .sdk
            .package(name)
            .map(|p| p.root.clone())
            .with_context(|| format!("the {sdk_name} SDK does not provide `{name}`")),
        LockSource::Git {
            resolved_ref, path, ..
        } => {
            let resolved = resolved_ref
                .as_deref()
                .context("git lock entry has no resolved-ref")?;
            if !cache::is_commit_hash(resolved) {
                bail!("invalid git resolved-ref `{resolved}` for `{name}`");
            }
            let root = project
                .cache
                .root()
                .join("git")
                .join(format!("{name}-{resolved}"));
            cache::resolve_git_subdir(&root, path.as_deref(), name)
        }
        LockSource::Path { path, .. } => Ok(if Path::new(path).is_absolute() {
            PathBuf::from(path)
        } else {
            project.dir.join(path)
        }),
        LockSource::Other { source, .. } => {
            bail!("unsupported lock source `{source}` for `{name}`")
        }
    }
}

pub(crate) fn parallel_map<T, R, F>(items: &[T], f: F) -> Result<Vec<R>>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> Result<R> + Sync,
{
    if items.len() <= 1 {
        return items.iter().map(f).collect();
    }
    let workers = items.len().min(MAX_CONCURRENT_REQUESTS);
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let slots: Vec<Mutex<Option<Result<R>>>> = (0..items.len()).map(|_| Mutex::new(None)).collect();

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    if failed.load(Ordering::Relaxed) {
                        break;
                    }
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= items.len() {
                        break;
                    }
                    let res = f(&items[index]);
                    if res.is_err() {
                        failed.store(true, Ordering::Relaxed);
                    }
                    *slots[index].lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
                }
            });
        }
    });

    let mut out = Vec::with_capacity(items.len());
    for slot in slots {
        if let Some(res) = slot.into_inner().unwrap_or_else(|e| e.into_inner()) {
            out.push(res?);
        }
    }
    Ok(out)
}

pub(crate) fn find_project_dir(dir: Option<&Path>) -> Result<PathBuf> {
    let start = match dir {
        Some(dir) => absolute(dir)?,
        None => std::env::current_dir().context("reading the current directory")?,
    };
    for ancestor in start.ancestors() {
        if ancestor.join("pubspec.yaml").is_file() {
            return Ok(ancestor.to_path_buf());
        }
    }
    bail!(
        "could not find pubspec.yaml in {} or any parent directory",
        start.display()
    )
}

fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).with_context(|| format!("resolving {}", path.display()))
}

pub fn init(dir: Option<&Path>, name: Option<String>) -> Result<()> {
    let dir = match dir {
        Some(dir) => absolute(dir)?,
        None => std::env::current_dir().context("reading the current directory")?,
    };
    let path = scripts::init(&dir, name)?;
    println!("Created {}", path.display());
    Ok(())
}

pub fn run(dir: Option<&Path>, list: bool, script: Option<&str>, args: &[String]) -> Result<()> {
    let start = match dir {
        Some(dir) => absolute(dir)?,
        None => std::env::current_dir().context("reading the current directory")?,
    };
    let Some((project_dir, config)) = scripts::find_config(&start)? else {
        bail!(
            "no flux.yaml or pubspec.yaml with flux: scripts found in {} or any parent directory",
            start.display()
        );
    };
    if list {
        scripts::print_list(&config);
        return Ok(());
    }
    let Some(script) = script else {
        bail!("provide a script name, or use `flux run --list`");
    };
    scripts::execute(&project_dir, &config, script, args)
}

pub fn test(dir: Option<&Path>, args: &[OsString], verbose: bool) -> Result<()> {
    let root = find_project_dir(dir)?;
    // The lock may record Flutter dependencies not visible in local manifests.
    let lock_path = root.join("pubspec.lock");
    let needs_flutter = pubspec::requires_flutter(&root)?
        || lock_path.is_file()
            && Lockfile::load(&lock_path)
                .ok()
                .flatten()
                .is_some_and(|lock| {
                    lock.sdks.contains_key("flutter")
                    || lock.packages.values().any(|package| {
                        matches!(&package.source, LockSource::Sdk { name } if name == "flutter")
                    })
                });
    if needs_flutter {
        return crate::flutter_test::run(&root, args, verbose);
    }

    let mut file = None;
    let mut options = true;
    for arg in args {
        if options && arg == "--" {
            options = false;
            continue;
        }
        let bytes = arg.as_encoded_bytes();
        if file.is_some() || options && bytes.len() > 1 && bytes.starts_with(b"-") {
            return Err(clap::Error::raw(
                clap::error::ErrorKind::UnknownArgument,
                "standalone Dart tests accept at most one file and no test options",
            )
            .into());
        }
        file = Some(root.join(arg));
    }
    crate::dart_test::run(&root, file)
}

#[doc(hidden)]
pub fn flutter_compiler_daemon() -> Result<()> {
    crate::flutter_test::compiler_daemon()
}

pub fn clean(dir: Option<&Path>, all: bool) -> Result<()> {
    let dir = find_project_dir(dir)?;
    let _guard = crate::flutter_test::lifecycle::project_guard(&dir, true)?;
    crate::flutter_test::lifecycle::stop_daemon(&dir)?;

    let mut targets: Vec<(&str, bool)> = vec![
        ("build", true),
        (".dart_tool", true),
        (".flutter-plugins", false),
        (".flutter-plugins-dependencies", false),
        (".packages", false),
    ];
    if all {
        targets.push(("pubspec.lock", false));
    }

    let mut total_freed: u64 = 0;
    let mut removed_count: usize = 0;

    for (name, _is_dir) in &targets {
        let path = dir.join(name);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let file_type = meta.file_type();
        let is_symlink = file_type.is_symlink();
        let size = if file_type.is_dir() && !is_symlink {
            dir_size(&path)?
        } else {
            meta.len()
        };
        if file_type.is_dir() && !is_symlink {
            std::fs::remove_dir_all(&path)
                .with_context(|| format!("removing {}", path.display()))?;
        } else {
            std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
        total_freed += size;
        removed_count += 1;
    }

    if removed_count == 0 {
        println!("Already clean.");
    } else {
        println!(
            "Removed {} item(s), freed {}.",
            removed_count,
            human_size(total_freed)
        );
    }
    Ok(())
}

fn dir_size(path: &Path) -> Result<u64> {
    let mut total = 0;
    for entry in std::fs::read_dir(path).with_context(|| format!("reading {}", path.display()))? {
        let entry = entry?;
        let meta = entry.metadata()?;
        if meta.is_dir() {
            total += dir_size(&entry.path())?;
        } else {
            total += meta.len();
        }
    }
    Ok(total)
}

fn human_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
pub(crate) mod test_helpers {
    use super::*;
    use crate::pubdev::VersionInfo;
    use crate::version::Version;

    pub(crate) fn fake_project(root: &Path, pubspec_yaml: &str, lock: Option<Lockfile>) -> Project {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("pubspec.yaml"), pubspec_yaml).unwrap();
        let sdk_dir = root.join(".fake_sdk");
        std::fs::create_dir_all(sdk_dir.join("bin/cache/dart-sdk")).unwrap();
        std::fs::write(sdk_dir.join("bin/cache/dart-sdk/version"), "3.14.2\n").unwrap();
        std::fs::write(
            sdk_dir.join("bin/cache/flutter.version.json"),
            r#"{"frameworkVersion":"3.50.2"}"#,
        )
        .unwrap();
        std::fs::create_dir_all(sdk_dir.join("packages/flutter")).unwrap();
        std::fs::write(
            sdk_dir.join("packages/flutter/pubspec.yaml"),
            "name: flutter\nenvironment:\n  sdk: ^3.13.0-0\n",
        )
        .unwrap();
        let sdk = Sdk::from_flutter_root(&sdk_dir).unwrap();
        let cache = Cache::with_root(root.join(".pub_cache"), true).unwrap();
        let client = Client::new(true).unwrap();
        let pubspec = Pubspec::parse(pubspec_yaml).unwrap();
        Project {
            overrides: None,
            dir: root.to_path_buf(),
            pubspec,
            text: pubspec_yaml.to_string(),
            sdk,
            cache,
            client,
            lock,
        }
    }

    pub(crate) fn version_info(ver: &str, retracted: bool) -> VersionInfo {
        VersionInfo {
            version: Version::parse(ver).unwrap(),
            lazy: std::sync::Arc::new(
                crate::pubdev::LazyPubspec::from_json(serde_json::json!({
                    "name": "demo",
                    "version": ver,
                    "environment": { "sdk": "^3.0.0" }
                }))
                .unwrap(),
            ),
            archive_url: format!("https://pub.dev/api/archives/demo-{ver}.tar.gz"),
            archive_sha256: None,
            retracted,
        }
    }

    #[test]
    fn parallel_map_preserves_order_and_propagates_errors() {
        let items: Vec<usize> = (0..16).collect();
        let doubled = parallel_map(&items, |x| Ok(x * 2)).unwrap();
        assert_eq!(doubled, items.iter().map(|x| x * 2).collect::<Vec<_>>());

        let err = parallel_map(&items, |x| {
            if *x == 5 {
                bail!("boom at 5");
            }
            Ok(*x)
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("boom at 5"), "{err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pubspec.yaml"), "name: test\n").unwrap();
        dir
    }

    #[test]
    fn clean_removes_build_and_dart_tool() {
        let dir = make_project();
        std::fs::create_dir(dir.path().join("build")).unwrap();
        std::fs::create_dir(dir.path().join(".dart_tool")).unwrap();
        std::fs::write(dir.path().join("build/app.bin"), "data").unwrap();
        std::fs::write(dir.path().join(".dart_tool/package_config.json"), "{}").unwrap();

        clean(Some(dir.path()), false).unwrap();

        assert!(!dir.path().join("build").exists());
        assert!(!dir.path().join(".dart_tool").exists());
    }

    #[test]
    fn clean_succeeds_on_empty_project() {
        let dir = make_project();
        clean(Some(dir.path()), false).unwrap();
    }

    #[test]
    fn clean_removes_flutter_plugin_files() {
        let dir = make_project();
        std::fs::write(dir.path().join(".flutter-plugins"), "").unwrap();
        std::fs::write(dir.path().join(".flutter-plugins-dependencies"), "{}").unwrap();
        std::fs::write(dir.path().join(".packages"), "").unwrap();

        clean(Some(dir.path()), false).unwrap();

        assert!(!dir.path().join(".flutter-plugins").exists());
        assert!(!dir.path().join(".flutter-plugins-dependencies").exists());
        assert!(!dir.path().join(".packages").exists());
    }

    #[test]
    fn clean_all_removes_lockfile() {
        let dir = make_project();
        std::fs::write(dir.path().join("pubspec.lock"), "data").unwrap();

        clean(Some(dir.path()), true).unwrap();

        assert!(!dir.path().join("pubspec.lock").exists());
    }

    #[test]
    fn clean_without_all_keeps_lockfile() {
        let dir = make_project();
        std::fs::write(dir.path().join("pubspec.lock"), "data").unwrap();

        clean(Some(dir.path()), false).unwrap();

        assert!(dir.path().join("pubspec.lock").exists());
    }
}
