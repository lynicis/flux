//! CLI command implementations.

use crate::cache::Cache;
use crate::lockfile::{LockSource, Lockfile};
use crate::package_config;
use crate::provider::NetworkProvider;
use crate::pubdev::{Client, PackageInfo, SharedHttp};
use crate::pubspec::{self, Pubspec, Source};
use crate::resolver::{LockedPackages, Resolution, ResolvedPackage, ResolvedSdks, Resolver};
use crate::scripts;
use crate::sdk::Sdk;
use crate::version::{Version, VersionConstraint};
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const MAX_CONCURRENT_REQUESTS: usize = 8;

pub struct Project {
    pub dir: PathBuf,
    pub pubspec: Pubspec,
    pub text: String,
    pub sdk: Sdk,
    pub cache: Cache,
    pub client: Client,
    pub lock: Option<Lockfile>,
}

impl Project {
    pub fn load(dir: Option<&Path>, offline: bool, verbose: bool) -> Result<Self> {
        let dir = find_project_dir(dir)?;
        let (pubspec, text) = Pubspec::load(&dir.join("pubspec.yaml"))?;
        let sdk = Sdk::detect()?;
        let http = SharedHttp::default();
        let cache = Cache::new_with_http(offline, http.clone())?;
        let client = Client::with_http(offline, http);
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
            sdk,
            cache,
            client,
            lock,
        })
    }

    fn resolve(&self, pubspec: &Pubspec, locked: LockedPackages) -> Result<Resolution> {
        let mut provider = NetworkProvider::new(&self.client, &self.sdk, &self.cache);
        let mut resolver =
            Resolver::new(&mut provider, &self.sdk, self.dir.clone(), pubspec, locked);
        resolver.resolve(pubspec)
    }

    fn locked_packages(&self) -> LockedPackages {
        self.lock.as_ref().map(Lockfile::locked).unwrap_or_default()
    }
}

fn find_project_dir(dir: Option<&Path>) -> Result<PathBuf> {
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

struct Plan {
    resolution: Resolution,
    lock: Lockfile,
}

fn plan(project: &Project, pubspec: &Pubspec, locked: LockedPackages) -> Result<Plan> {
    let resolution = project.resolve(pubspec, locked)?;
    let lock = Lockfile::from_resolution(&project.dir, &resolution);
    Ok(Plan { resolution, lock })
}

fn apply(
    project: &Project,
    plan: &Plan,
    new_text: Option<&str>,
    root_pubspec: &Pubspec,
    dry_run: bool,
) -> Result<()> {
    print_changes(project.lock.as_ref(), &plan.lock);

    if dry_run {
        println!("Dry run: no files were changed.");
        return Ok(());
    }

    let missing = count_missing_hosted(&project.cache, &plan.resolution);
    if missing > 0 {
        println!("Downloading packages...");
    }
    materialize(&project.cache, &plan.resolution)?;

    if let Some(text) = new_text {
        crate::cache::atomic_write(&project.dir.join("pubspec.yaml"), text)
            .context("writing pubspec.yaml")?;
    }
    plan.lock.write(&project.dir.join("pubspec.lock"))?;
    package_config::write(&project.dir, root_pubspec, &plan.resolution, &project.cache)?;
    println!("Got dependencies!");
    Ok(())
}

fn count_missing_hosted(cache: &Cache, resolution: &Resolution) -> usize {
    resolution
        .packages
        .values()
        .filter_map(|package| {
            let Source::Hosted { url } = &package.source else {
                return None;
            };
            Some((package, url))
        })
        .filter(|(package, host)| {
            cache
                .hosted_cached(&package.name, &package.version.to_string(), host.as_deref())
                .is_none()
        })
        .count()
}

fn materialize(cache: &Cache, resolution: &Resolution) -> Result<()> {
    let hosted: Vec<(&ResolvedPackage, Option<&str>)> = resolution
        .packages
        .values()
        .filter_map(|package| match &package.source {
            Source::Hosted { url } => Some((package, url.as_deref())),
            _ => None,
        })
        .collect();
    parallel_map(&hosted, |(package, host)| {
        let url = package
            .archive_url
            .as_deref()
            .with_context(|| format!("no archive URL for `{}`", package.name))?;
        cache.ensure_hosted(
            &package.name,
            &package.version.to_string(),
            *host,
            url,
            package.archive_sha256.as_deref(),
        )?;
        Ok(())
    })?;
    Ok(())
}

fn parallel_map<T, R, F>(items: &[T], f: F) -> Result<Vec<R>>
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

fn print_changes(old: Option<&Lockfile>, new: &Lockfile) {
    let empty = BTreeMap::new();
    let old_packages = old.map(|lock| &lock.packages).unwrap_or(&empty);
    for name in new.packages.keys() {
        match old_packages.get(name) {
            None => {
                let version = &new.packages[name].version;
                println!("+ {name} {version}");
            }
            Some(before) if before.version != new.packages[name].version => {
                let version = &new.packages[name].version;
                println!("> {name} {version} (was {})", before.version);
            }
            Some(_) => {}
        }
    }
    for (name, before) in old_packages {
        if !new.packages.contains_key(name) {
            println!("- {name} {}", before.version);
        }
    }
}

// --- get -------------------------------------------------------------------

pub fn get(dir: Option<&Path>, offline: bool, dry_run: bool, verbose: bool) -> Result<()> {
    let project = Project::load(dir, offline, verbose)?;
    if offline {
        let Some(lock) = project.lock.as_ref() else {
            bail!("no pubspec.lock; run `flux get` without --offline first");
        };
        crate::resolver::check_root_environment(&project.sdk, &project.pubspec)?;
        verify_lock_satisfies_pubspec(&project.dir, &project.pubspec, lock)?;
        let resolution = resolution_from_lock(&project, lock)?;
        if dry_run {
            println!("Dry run: no files were changed.");
            return Ok(());
        }
        package_config::write(&project.dir, &project.pubspec, &resolution, &project.cache)?;
        println!("Got dependencies!");
        return Ok(());
    }
    println!("Resolving dependencies...");
    let locked = project.locked_packages();
    let plan = plan(&project, &project.pubspec, locked)?;
    apply(&project, &plan, None, &project.pubspec, dry_run)
}

fn verify_lock_satisfies_pubspec(
    project_dir: &Path,
    pubspec: &Pubspec,
    lock: &Lockfile,
) -> Result<()> {
    for deps in [&pubspec.dependencies, &pubspec.dev_dependencies] {
        for (name, dep) in deps {
            let effective = pubspec.dependency_overrides.get(name).unwrap_or(dep);
            let Some(entry) = lock.packages.get(name) else {
                bail!("`{name}` is not in pubspec.lock; run `flux get` online");
            };
            if !effective.constraint.allows(&entry.version)
                || !same_lock_source(project_dir, &effective.source, &entry.source)
            {
                bail!("pubspec.lock is out of date for `{name}`; run `flux get` online");
            }
        }
    }
    Ok(())
}

fn same_lock_source(project_dir: &Path, source: &Source, locked: &LockSource) -> bool {
    match (source, locked) {
        (
            Source::Hosted { url },
            LockSource::Hosted {
                url: locked_url, ..
            },
        ) => {
            crate::resolver::normalize_host(url)
                == crate::resolver::normalize_host(&Some(locked_url.clone()))
        }
        (Source::Sdk { sdk }, LockSource::Sdk { name }) => sdk == name,
        (
            Source::Path { .. },
            LockSource::Path {
                path: locked_path, ..
            },
        ) => {
            let locked_source = Source::Path {
                path: locked_path.clone(),
            };
            match (
                crate::resolver::normalize_source(source, Some(project_dir)),
                crate::resolver::normalize_source(&locked_source, Some(project_dir)),
            ) {
                (Ok(a), Ok(b)) => crate::resolver::same_source(&a, &b),
                _ => false,
            }
        }
        (
            Source::Git {
                url,
                reference,
                path,
            },
            LockSource::Git {
                url: locked_url,
                reference: locked_ref,
                path: locked_path,
                ..
            },
        ) => {
            url == locked_url
                && reference == locked_ref
                && crate::resolver::normalized_git_path(path.as_deref())
                    == crate::resolver::normalized_git_path(locked_path.as_deref())
        }
        _ => false,
    }
}

fn resolution_from_lock(project: &Project, lock: &Lockfile) -> Result<Resolution> {
    let mut packages = BTreeMap::new();
    for (name, entry) in &lock.packages {
        let (source, dir, pubspec) = match &entry.source {
            LockSource::Hosted { url, .. } => {
                let dir = project
                    .cache
                    .hosted_cached(name, &entry.version.to_string(), Some(url))
                    .with_context(|| {
                        format!(
                            "`{name} {}` is not in the pub cache; run `flux get` online",
                            entry.version
                        )
                    })?;
                let (pubspec, _) = Pubspec::load(&dir.join("pubspec.yaml"))?;
                (
                    Source::Hosted {
                        url: (url != "https://pub.dev").then(|| url.clone()),
                    },
                    dir,
                    pubspec,
                )
            }
            LockSource::Sdk { name: sdk_name } => {
                let package = project
                    .sdk
                    .package(name)
                    .with_context(|| format!("the {sdk_name} SDK does not provide `{name}`"))?;
                (
                    Source::Sdk {
                        sdk: sdk_name.clone(),
                    },
                    package.root.clone(),
                    package.pubspec.clone(),
                )
            }
            LockSource::Git {
                url,
                reference,
                resolved_ref,
                path,
            } => {
                let resolved = resolved_ref
                    .as_deref()
                    .context("git lock entry has no resolved-ref")?;
                if !crate::cache::is_commit_hash(resolved) {
                    bail!("invalid git resolved-ref `{resolved}` for `{name}`");
                }
                let root = project
                    .cache
                    .root()
                    .join("git")
                    .join(format!("{name}-{resolved}"));
                let dir = crate::cache::resolve_git_subdir(&root, path.as_deref(), name)?;
                let (pubspec, _) = Pubspec::load(&dir.join("pubspec.yaml"))?;
                (
                    Source::Git {
                        url: url.clone(),
                        reference: reference.clone(),
                        path: path.clone(),
                    },
                    dir,
                    pubspec,
                )
            }
            LockSource::Path { path, .. } => {
                let dir = if Path::new(path).is_absolute() {
                    PathBuf::from(path)
                } else {
                    project.dir.join(path)
                };
                let (pubspec, _) = Pubspec::load(&dir.join("pubspec.yaml"))?;
                (
                    Source::Path {
                        path: dir.to_string_lossy().into_owned(),
                    },
                    dir,
                    pubspec,
                )
            }
            LockSource::Other { source, .. } => {
                bail!("unsupported lock source `{source}` for `{name}`")
            }
        };
        packages.insert(
            name.clone(),
            ResolvedPackage {
                name: name.clone(),
                version: entry.version.clone(),
                source,
                pubspec,
                label: static_label(entry.dependency.as_deref()),
                dir: Some(dir),
                archive_url: None,
                archive_sha256: match &entry.source {
                    LockSource::Hosted { sha256, .. } => sha256.clone(),
                    _ => None,
                },
                resolved_ref: match &entry.source {
                    LockSource::Git { resolved_ref, .. } => resolved_ref.clone(),
                    _ => None,
                },
            },
        );
    }
    Ok(Resolution {
        packages,
        sdks: ResolvedSdks {
            dart: lock.sdks.get("dart").cloned(),
            flutter: lock.sdks.get("flutter").cloned(),
        },
    })
}

fn static_label(label: Option<&str>) -> &'static str {
    match label {
        Some("direct main") => "direct main",
        Some("direct dev") => "direct dev",
        Some("direct overridden") => "direct overridden",
        _ => "transitive",
    }
}

// --- add / remove / upgrade -------------------------------------------------

pub fn add(
    dir: Option<&Path>,
    specs: &[String],
    dev: bool,
    dry_run: bool,
    verbose: bool,
) -> Result<()> {
    if specs.is_empty() {
        bail!("provide at least one package to add");
    }
    let project = Project::load(dir, false, verbose)?;
    let section = if dev {
        "dev_dependencies"
    } else {
        "dependencies"
    };
    let other = if dev {
        "dependencies"
    } else {
        "dev_dependencies"
    };
    let mut text = project.text.clone();

    for spec in specs {
        let (name, constraint) = parse_package_spec(spec)?;
        let constraint_text = match constraint {
            Some(constraint) => {
                VersionConstraint::parse(&constraint)
                    .with_context(|| format!("invalid constraint for `{name}`"))?;
                project.client.package_info(&name, None)?;
                constraint
            }
            None => {
                let info = project.client.package_info(&name, None)?;
                format!("^{}", latest_version(&info)?.version)
            }
        };
        text = pubspec::remove_dependency(&text, other, &name);
        text = pubspec::set_dependency(
            &text,
            section,
            &name,
            &pubspec::render_constraint(&constraint_text),
        );
    }

    let new_pubspec = Pubspec::parse(&text).context("editing pubspec.yaml")?;
    println!("Resolving dependencies...");
    let plan = plan(&project, &new_pubspec, project.locked_packages())?;
    apply(&project, &plan, Some(&text), &new_pubspec, dry_run)
}

pub fn remove(dir: Option<&Path>, names: &[String], dry_run: bool, verbose: bool) -> Result<()> {
    if names.is_empty() {
        bail!("provide at least one package to remove");
    }
    let project = Project::load(dir, false, verbose)?;
    let mut text = project.text.clone();
    for name in names {
        if !project.pubspec.dependencies.contains_key(name)
            && !project.pubspec.dev_dependencies.contains_key(name)
        {
            bail!("`{name}` is not a direct dependency");
        }
        text = pubspec::remove_dependency(&text, "dependencies", name);
        text = pubspec::remove_dependency(&text, "dev_dependencies", name);
    }
    let new_pubspec = Pubspec::parse(&text).context("editing pubspec.yaml")?;
    println!("Resolving dependencies...");
    let plan = plan(&project, &new_pubspec, project.locked_packages())?;
    apply(&project, &plan, Some(&text), &new_pubspec, dry_run)
}

pub fn upgrade(dir: Option<&Path>, names: &[String], dry_run: bool, verbose: bool) -> Result<()> {
    let project = Project::load(dir, false, verbose)?;
    let mut locked = project.locked_packages();
    if names.is_empty() {
        locked.versions.clear();
        locked.git.clear();
    } else {
        for name in names {
            if !locked.versions.contains_key(name) {
                bail!("`{name}` is not in pubspec.lock");
            }
            locked.versions.remove(name);
            locked.git.remove(name);
        }
    }
    println!("Resolving dependencies...");
    let plan = plan(&project, &project.pubspec, locked)?;
    apply(&project, &plan, None, &project.pubspec, dry_run)
}

fn parse_package_spec(spec: &str) -> Result<(String, Option<String>)> {
    let split = spec.find(['@', ':']);
    let (name, constraint) = match split {
        Some(index) => (&spec[..index], Some(spec[index + 1..].to_string())),
        None => (spec, None),
    };
    pubspec::validate_package_name(name)?;
    if let Some(constraint) = &constraint
        && constraint.trim().is_empty()
    {
        bail!("empty version constraint for `{name}`");
    }
    Ok((name.to_string(), constraint))
}

fn latest_version(info: &PackageInfo) -> Result<&crate::pubdev::VersionInfo> {
    info.versions
        .iter()
        .find(|version| !version.retracted && !version.version.is_prerelease())
        .or_else(|| info.versions.iter().find(|version| !version.retracted))
        .or_else(|| info.versions.first())
        .with_context(|| format!("package `{}` has no published versions", info.name))
}

fn upgradable_version(
    info: &PackageInfo,
    constraint: &VersionConstraint,
    sdk: &Sdk,
) -> Option<Version> {
    let matches = |version: &&crate::pubdev::VersionInfo| {
        !version.retracted
            && constraint.allows(&version.version)
            && version
                .pubspec()
                .map(|pubspec| sdk.supports(&pubspec))
                .unwrap_or(false)
    };
    info.versions
        .iter()
        .find(|version| !version.version.is_prerelease() && matches(version))
        .or_else(|| info.versions.iter().find(matches))
        .map(|version| version.version.clone())
}

// --- outdated / deps --------------------------------------------------------

struct OutdatedRow {
    name: String,
    current: String,
    upgradable: Option<Version>,
    latest: Version,
}

pub fn outdated(dir: Option<&Path>, json: bool, verbose: bool) -> Result<()> {
    let project = Project::load(dir, false, verbose)?;
    let Some(lock) = project.lock.as_ref() else {
        bail!("no pubspec.lock; run `flux get` first");
    };
    let hosted_deps: Vec<(&String, &pubspec::Dependency, Option<&str>)> = project
        .pubspec
        .dependencies
        .iter()
        .chain(project.pubspec.dev_dependencies.iter())
        .filter_map(|(name, dep)| match &dep.source {
            Source::Hosted { url } => Some((name, dep, url.as_deref())),
            _ => None,
        })
        .collect();
    let mut rows = parallel_map(&hosted_deps, |(name, dep, url)| {
        let info = project.client.package_info(name, *url)?;
        let latest = latest_version(&info)?.version.clone();
        let upgradable = upgradable_version(&info, &dep.constraint, &project.sdk);
        Ok(OutdatedRow {
            name: (*name).clone(),
            current: lock
                .packages
                .get(*name)
                .map(|package| package.version.to_string())
                .unwrap_or_else(|| "—".into()),
            upgradable,
            latest,
        })
    })?;
    rows.sort_by(|a, b| a.name.cmp(&b.name));

    if json {
        let value: Vec<serde_json::Value> = rows
            .iter()
            .map(|row| {
                serde_json::json!({
                    "name": row.name,
                    "current": row.current,
                    "upgradable": row.upgradable.as_ref().map(|v| v.to_string()),
                    "latest": row.latest.to_string(),
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }

    let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
    let name_width = names.iter().map(|n| n.len()).max().unwrap_or(7).max(7);
    println!(
        "{:<name_width$}  {:<10}  {:<10}  {:<10}",
        "Package", "Current", "Upgradable", "Latest"
    );
    for row in &rows {
        println!(
            "{:<name_width$}  {:<10}  {:<10}  {:<10}",
            row.name,
            row.current,
            row.upgradable
                .as_ref()
                .map(|v| v.to_string())
                .unwrap_or_else(|| "—".into()),
            row.latest
        );
    }
    Ok(())
}

pub fn deps(dir: Option<&Path>, include_dev: bool, json: bool, verbose: bool) -> Result<()> {
    let project = Project::load(dir, true, verbose)?;
    let Some(lock) = project.lock.as_ref() else {
        bail!("no pubspec.lock; run `flux get` first");
    };
    let children = lock_children(&project, lock);
    let main = &project.pubspec.dependencies;
    let dev = &project.pubspec.dev_dependencies;

    if json {
        let mut root = serde_json::Map::new();
        root.insert(
            "dependencies".into(),
            tree_json(
                &main.keys().cloned().collect::<Vec<_>>(),
                lock,
                &children,
                &mut Vec::new(),
            ),
        );
        if include_dev {
            root.insert(
                "devDependencies".into(),
                tree_json(
                    &dev.keys().cloned().collect::<Vec<_>>(),
                    lock,
                    &children,
                    &mut Vec::new(),
                ),
            );
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::Value::Object(root))?
        );
        return Ok(());
    }

    let main_names: Vec<String> = main.keys().cloned().collect();
    let dev_names: Vec<String> = dev.keys().cloned().collect();
    println!("dependencies:");
    print_tree(&main_names, lock, &children, 1, &mut Vec::new());
    if include_dev {
        println!("dev dependencies:");
        print_tree(&dev_names, lock, &children, 1, &mut Vec::new());
    }
    Ok(())
}

fn lock_children(project: &Project, lock: &Lockfile) -> BTreeMap<String, Vec<String>> {
    let mut children = BTreeMap::new();
    for (name, entry) in &lock.packages {
        let dir = match &entry.source {
            LockSource::Hosted { url, .. } => {
                project
                    .cache
                    .hosted_cached(name, &entry.version.to_string(), Some(url))
            }
            LockSource::Sdk { .. } => project.sdk.package(name).map(|p| p.root.clone()),
            LockSource::Path { path, .. } => {
                let dir = if Path::new(path).is_absolute() {
                    PathBuf::from(path)
                } else {
                    project.dir.join(path)
                };
                Some(dir)
            }
            LockSource::Git {
                resolved_ref, path, ..
            } => resolved_ref
                .as_deref()
                .filter(|sha| crate::cache::is_commit_hash(sha))
                .and_then(|sha| {
                    let root = project
                        .cache
                        .root()
                        .join("git")
                        .join(format!("{name}-{sha}"));
                    crate::cache::resolve_git_subdir(&root, path.as_deref(), name).ok()
                }),
            LockSource::Other { .. } => None,
        };
        let deps = dir
            .and_then(|dir| Pubspec::load(&dir.join("pubspec.yaml")).ok())
            .map(|(pubspec, _)| pubspec.dependencies.keys().cloned().collect())
            .unwrap_or_default();
        children.insert(name.clone(), deps);
    }
    children
}

fn print_tree(
    deps: &[String],
    lock: &Lockfile,
    children: &BTreeMap<String, Vec<String>>,
    depth: usize,
    ancestors: &mut Vec<String>,
) {
    for name in deps {
        let indent = "  ".repeat(depth);
        if ancestors.contains(name) {
            println!("{indent}{name} (circular)");
            continue;
        }
        match lock.packages.get(name) {
            Some(package) => println!("{indent}{name} {}", package.version),
            None => println!("{indent}{name} (not installed)"),
        }
        ancestors.push(name.clone());
        if let Some(nested) = children.get(name) {
            print_tree(nested, lock, children, depth + 1, ancestors);
        }
        ancestors.pop();
    }
}

fn tree_json(
    deps: &[String],
    lock: &Lockfile,
    children: &BTreeMap<String, Vec<String>>,
    ancestors: &mut Vec<String>,
) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for name in deps {
        let mut entry = serde_json::Map::new();
        let version = lock
            .packages
            .get(name)
            .map(|package| package.version.to_string());
        entry.insert(
            "version".into(),
            version
                .map(serde_json::Value::String)
                .unwrap_or(serde_json::Value::Null),
        );
        if ancestors.contains(name) {
            entry.insert("circular".into(), serde_json::Value::Bool(true));
        } else if let Some(nested) = children.get(name)
            && !nested.is_empty()
        {
            ancestors.push(name.clone());
            let sub = tree_json(nested, lock, children, ancestors);
            ancestors.pop();
            entry.insert("dependencies".into(), sub);
        }
        map.insert(name.clone(), serde_json::Value::Object(entry));
    }
    serde_json::Value::Object(map)
}

// --- search / info ----------------------------------------------------------

pub fn search(query: &str, limit: usize, json: bool) -> Result<()> {
    if query.trim().is_empty() {
        bail!("provide a search query");
    }
    let client = Client::new(false)?;
    let names: Vec<String> = client.search(query)?.into_iter().take(limit).collect();
    let results = parallel_map(&names, |name| {
        Ok(match client.package_info(name, None) {
            Ok(info) => {
                let version = latest_version(&info).map(|v| v.version.clone()).ok();
                (info.name, version, info.description)
            }
            Err(_) => (name.clone(), None, None),
        })
    })?;
    if json {
        let value: Vec<serde_json::Value> = results
            .iter()
            .map(|(name, version, description)| {
                serde_json::json!({
                    "name": name,
                    "version": version.as_ref().map(|v| v.to_string()),
                    "description": description,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    if results.is_empty() {
        println!("No packages found for `{query}`.");
        return Ok(());
    }
    for (name, version, description) in results {
        let version = version.map(|v| v.to_string()).unwrap_or_default();
        match description {
            Some(description) => println!("{name} {version} — {description}"),
            None => println!("{name} {version}"),
        }
    }
    Ok(())
}

pub fn info(package: &str, json: bool) -> Result<()> {
    let client = Client::new(false)?;
    let info = client.package_info(package, None)?;
    let latest = latest_version(&info)?;
    let latest_pubspec = latest.pubspec().ok();
    if json {
        let versions: Vec<String> = info
            .versions
            .iter()
            .map(|v| v.version.to_string())
            .collect();
        let value = serde_json::json!({
            "name": info.name,
            "latest": latest.version.to_string(),
            "description": info.description,
            "homepage": info.homepage,
            "repository": info.repository,
            "versions": versions,
            "environment": latest_pubspec.as_ref().map(|pubspec| serde_json::json!({
                "sdk": pubspec.environment_sdk.as_ref().map(|c| c.to_string()),
                "flutter": pubspec.environment_flutter.as_ref().map(|c| c.to_string()),
            })),
        });
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    println!("{} {}", info.name, latest.version);
    if let Some(description) = &info.description {
        println!("{description}");
    }
    if let Some(homepage) = &info.homepage {
        println!("Homepage: {homepage}");
    }
    if let Some(repository) = &info.repository {
        println!("Repository: {repository}");
    }
    if let Some(pubspec) = &latest_pubspec {
        if let Some(sdk) = &pubspec.environment_sdk {
            println!("Dart SDK: {sdk}");
        }
        if let Some(flutter) = &pubspec.environment_flutter {
            println!("Flutter SDK: {flutter}");
        }
    }
    let versions: Vec<String> = info
        .versions
        .iter()
        .take(10)
        .map(|v| v.version.to_string())
        .collect();
    println!("Versions: {}", versions.join(", "));
    Ok(())
}

// --- init / run -------------------------------------------------------------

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
            "no flux.yaml found in {} or any parent directory; run `flux init` first",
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lockfile::LockedPackage;
    use crate::pubdev::VersionInfo;

    fn fake_project(root: &Path, pubspec_yaml: &str, lock: Option<Lockfile>) -> Project {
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
            dir: root.to_path_buf(),
            pubspec,
            text: pubspec_yaml.to_string(),
            sdk,
            cache,
            client,
            lock,
        }
    }

    fn version_info(ver: &str, retracted: bool) -> VersionInfo {
        VersionInfo {
            version: Version::parse(ver).unwrap(),
            pubspec: serde_json::json!({
                "name": "demo",
                "version": ver,
                "environment": { "sdk": "^3.0.0" }
            }),
            archive_url: format!("https://pub.dev/api/archives/demo-{ver}.tar.gz"),
            archive_sha256: None,
            retracted,
        }
    }

    #[test]
    fn parses_package_specs() {
        assert_eq!(parse_package_spec("http").unwrap(), ("http".into(), None));
        assert_eq!(
            parse_package_spec("http@^1.2.0").unwrap(),
            ("http".into(), Some("^1.2.0".into()))
        );
        assert_eq!(
            parse_package_spec("http:>=1.0.0 <2.0.0").unwrap(),
            ("http".into(), Some(">=1.0.0 <2.0.0".into()))
        );
        assert!(parse_package_spec("../evil").is_err());
        assert!(parse_package_spec("BadName").is_err());
        assert!(parse_package_spec("http@").is_err());
        assert!(parse_package_spec("http:   ").is_err());
    }

    #[test]
    fn selects_latest_stable_version() {
        let info = PackageInfo {
            name: "demo".into(),
            description: None,
            homepage: None,
            repository: None,
            versions: vec![
                version_info("2.0.0-beta.1", false),
                version_info("1.5.0", true),
                version_info("1.4.0", false),
            ],
        };
        assert_eq!(
            latest_version(&info).unwrap().version,
            Version::new(1, 4, 0)
        );

        let dir = tempfile::tempdir().unwrap();
        let project = fake_project(dir.path(), "name: app\n", None);
        let constraint = VersionConstraint::parse("^1.0.0").unwrap();
        let info_with_pre = PackageInfo {
            name: "demo".into(),
            description: None,
            homepage: None,
            repository: None,
            versions: vec![
                version_info("1.6.0-beta.1", false),
                version_info("1.5.0", true),
                version_info("1.4.0", false),
            ],
        };
        assert_eq!(
            upgradable_version(&info_with_pre, &constraint, &project.sdk),
            Some(Version::new(1, 4, 0))
        );

        let pre_only = PackageInfo {
            name: "demo".into(),
            description: None,
            homepage: None,
            repository: None,
            versions: vec![version_info("0.1.0-dev.1", false)],
        };
        assert_eq!(
            latest_version(&pre_only).unwrap().version.to_string(),
            "0.1.0-dev.1"
        );

        let empty = PackageInfo {
            name: "demo".into(),
            description: None,
            homepage: None,
            repository: None,
            versions: vec![],
        };
        assert!(latest_version(&empty).is_err());
    }

    #[test]
    fn verifies_lock_against_pubspec() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("local_pkg")).unwrap();
        let pubspec = Pubspec::parse(
            "name: app\nenvironment:\n  sdk: ^3.0.0\ndependencies:\n  http: ^1.0.0\n  local_pkg:\n    path: ./local_pkg\ndependency_overrides:\n  http: ^2.0.0\n",
        )
        .unwrap();
        let mut lock = Lockfile::default();
        assert!(verify_lock_satisfies_pubspec(dir.path(), &pubspec, &lock).is_err());

        lock.packages.insert(
            "http".into(),
            LockedPackage {
                name: "http".into(),
                version: Version::new(2, 1, 0),
                dependency: Some("direct overridden".into()),
                source: LockSource::Hosted {
                    name: "http".into(),
                    url: "https://pub.dev".into(),
                    sha256: None,
                },
            },
        );
        lock.packages.insert(
            "local_pkg".into(),
            LockedPackage {
                name: "local_pkg".into(),
                version: Version::new(0, 1, 0),
                dependency: Some("direct main".into()),
                source: LockSource::Path {
                    path: "local_pkg".into(),
                    relative: true,
                },
            },
        );
        assert!(verify_lock_satisfies_pubspec(dir.path(), &pubspec, &lock).is_ok());

        // Switching hosted URL must be detected as stale.
        lock.packages.get_mut("http").unwrap().source = LockSource::Hosted {
            name: "http".into(),
            url: "https://custom.pub".into(),
            sha256: None,
        };
        assert!(verify_lock_satisfies_pubspec(dir.path(), &pubspec, &lock).is_err());
    }

    #[test]
    fn hydrates_resolution_from_lock_and_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cached_http = dir.path().join(".pub_cache/hosted/pub.dev/http-1.2.0");
        std::fs::create_dir_all(&cached_http).unwrap();
        std::fs::write(
            cached_http.join("pubspec.yaml"),
            "name: http\nversion: 1.2.0\ndependencies:\n  meta: ^1.0.0\n",
        )
        .unwrap();
        let local_pkg = dir.path().join("local_pkg");
        std::fs::create_dir_all(&local_pkg).unwrap();
        std::fs::write(
            local_pkg.join("pubspec.yaml"),
            "name: local_pkg\nversion: 0.1.0\n",
        )
        .unwrap();

        let mut lock = Lockfile::default();
        lock.packages.insert(
            "http".into(),
            LockedPackage {
                name: "http".into(),
                version: Version::new(1, 2, 0),
                dependency: Some("direct main".into()),
                source: LockSource::Hosted {
                    name: "http".into(),
                    url: "https://pub.dev".into(),
                    sha256: Some("abc".into()),
                },
            },
        );
        lock.packages.insert(
            "local_pkg".into(),
            LockedPackage {
                name: "local_pkg".into(),
                version: Version::new(0, 1, 0),
                dependency: Some("direct main".into()),
                source: LockSource::Path {
                    path: "local_pkg".into(),
                    relative: true,
                },
            },
        );
        lock.packages.insert(
            "flutter".into(),
            LockedPackage {
                name: "flutter".into(),
                version: Version::new(0, 0, 0),
                dependency: Some("direct main".into()),
                source: LockSource::Sdk {
                    name: "flutter".into(),
                },
            },
        );

        let project = fake_project(
            dir.path(),
            "name: app\nenvironment:\n  sdk: ^3.0.0\ndependencies:\n  http: ^1.0.0\n  local_pkg:\n    path: local_pkg\n  flutter:\n    sdk: flutter\n",
            Some(lock.clone()),
        );
        let res = resolution_from_lock(&project, &lock).unwrap();
        assert_eq!(res.packages.len(), 3);
        assert_eq!(
            res.packages["http"].dir.as_deref(),
            Some(cached_http.as_path())
        );
        assert_eq!(
            res.packages["local_pkg"].dir.as_deref(),
            Some(local_pkg.as_path())
        );

        let children = lock_children(&project, &lock);
        assert_eq!(children["http"], vec!["meta".to_string()]);
        let json = tree_json(&["http".into()], &lock, &children, &mut Vec::new());
        assert_eq!(json["http"]["version"], "1.2.0");
    }

    #[test]
    fn tree_json_recurses_deep_and_marks_cycles() {
        let mut lock = Lockfile::default();
        for name in ["a", "b", "c"] {
            lock.packages.insert(
                name.into(),
                LockedPackage {
                    name: name.into(),
                    version: Version::new(1, 0, 0),
                    dependency: Some("transitive".into()),
                    source: LockSource::Hosted {
                        name: name.into(),
                        url: "https://pub.dev".into(),
                        sha256: None,
                    },
                },
            );
        }
        let mut children = BTreeMap::new();
        children.insert("a".into(), vec!["b".into()]);
        children.insert("b".into(), vec!["c".into()]);
        children.insert("c".into(), vec!["a".into()]);

        let json = tree_json(&["a".into()], &lock, &children, &mut Vec::new());
        assert_eq!(
            json["a"]["dependencies"]["b"]["dependencies"]["c"]["version"],
            "1.0.0"
        );
        assert_eq!(
            json["a"]["dependencies"]["b"]["dependencies"]["c"]["dependencies"]["a"]["circular"],
            true
        );
    }

    #[test]
    fn offline_lock_rejects_git_path_escape_and_bad_ref() {
        let dir = tempfile::tempdir().unwrap();
        let project = fake_project(dir.path(), "name: app\n", None);
        let mut lock = Lockfile::default();
        lock.packages.insert(
            "evil".into(),
            LockedPackage {
                name: "evil".into(),
                version: Version::new(1, 0, 0),
                dependency: Some("direct main".into()),
                source: LockSource::Git {
                    url: "https://example.com/evil.git".into(),
                    reference: Some("main".into()),
                    resolved_ref: Some("../../escape".into()),
                    path: Some(".".into()),
                },
            },
        );
        assert!(resolution_from_lock(&project, &lock).is_err());

        let sha = "a".repeat(40);
        let checkout = dir.path().join(format!(".pub_cache/git/evil-{sha}"));
        std::fs::create_dir_all(&checkout).unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("pubspec.yaml"), "name: evil\n").unwrap();
        lock.packages.get_mut("evil").unwrap().source = LockSource::Git {
            url: "https://example.com/evil.git".into(),
            reference: Some("main".into()),
            resolved_ref: Some(sha),
            path: Some("../../../outside".into()),
        };
        let err = resolution_from_lock(&project, &lock)
            .unwrap_err()
            .to_string();
        assert!(err.contains("escapes its checkout"), "{err}");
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
