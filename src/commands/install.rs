//! Dependency installation and manifest-editing commands (`get`, `add`, `remove`, `upgrade`).

use super::{Project, find_project_dir, lock_entry_dir, parallel_map};
use crate::cache::{self, Cache};
use crate::lockfile::{LockSource, LockedPackage, Lockfile};
use crate::package_config;
use crate::pubdev::normalize_host;
use crate::pubspec::{self, DepKind, Pubspec, Source};
use crate::resolver::{
    LockedPackages, Resolution, ResolvedPackage, ResolvedSdks, check_root_environment,
    normalize_source, normalized_git_path, same_source,
};
use crate::sdk::Sdk;
use crate::version::VersionConstraint;
use crate::warm;
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

struct Plan {
    resolution: Resolution,
    lock: Lockfile,
}

fn plan(
    project: &Project,
    pubspec: &Pubspec,
    locked: LockedPackages,
    upgrading: bool,
) -> Result<Plan> {
    let resolution = project.resolve(pubspec, locked, upgrading)?;
    let lock = Lockfile::from_resolution(&project.dir, &resolution);
    Ok(Plan { resolution, lock })
}

fn apply(
    project: &Project,
    plan: &Plan,
    new_text: Option<&str>,
    root_pubspec: &Pubspec,
    dry_run: bool,
    warm_dir: Option<&Path>,
) -> Result<()> {
    print_changes(project.lock.as_ref(), &plan.lock);

    if dry_run {
        println!("Dry run: no files were changed.");
        return Ok(());
    }

    let warm_inputs = warm::InputSnapshot::new(
        new_text.unwrap_or(&project.text).as_bytes().to_vec(),
        plan.lock.render().into_bytes(),
        project.overrides.clone(),
    );
    let missing = missing_hosted(&project.cache, &plan.resolution);
    if !missing.is_empty() {
        println!("Downloading packages...");
        materialize(&project.cache, &missing)?;
    }

    if let Some(text) = new_text {
        cache::atomic_write(&project.dir.join("pubspec.yaml"), text)
            .context("writing pubspec.yaml")?;
    }
    plan.lock.write(&project.dir.join("pubspec.lock"))?;
    write_outputs(
        project,
        root_pubspec,
        &plan.resolution,
        warm_dir,
        Some(&warm_inputs),
    )?;
    println!("Got dependencies!");
    Ok(())
}

/// Write the project outputs and record those same outputs for the next `get`.
fn write_outputs(
    project: &Project,
    root: &Pubspec,
    resolution: &Resolution,
    warm_dir: Option<&Path>,
    warm_inputs: Option<&warm::InputSnapshot>,
) -> Result<()> {
    let packages = package_config::entries(root, resolution, &project.cache)?;
    let package_graph =
        package_config::write_entries(&project.dir, root, resolution, &project.sdk, &packages)?;
    warm::record(
        warm_dir,
        &project.dir,
        &project.sdk,
        warm_inputs,
        resolution,
        packages,
        package_graph,
    );
    Ok(())
}

/// Hosted packages in `resolution` whose contents are not in the cache yet.
fn missing_hosted<'a>(
    cache: &Cache,
    resolution: &'a Resolution,
) -> Vec<(&'a ResolvedPackage, Option<&'a str>)> {
    resolution
        .packages
        .values()
        .filter_map(|package| match &package.source {
            Source::Hosted { url } => {
                let host = url.as_deref();
                cache
                    .hosted_cached(&package.name, &package.version.to_string(), host)
                    .is_none()
                    .then_some((package, host))
            }
            _ => None,
        })
        .collect()
}

fn materialize(cache: &Cache, hosted: &[(&ResolvedPackage, Option<&str>)]) -> Result<()> {
    parallel_map(hosted, |(package, host)| {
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

pub fn get(
    dir: Option<&Path>,
    offline: bool,
    dry_run: bool,
    verbose: bool,
    dart_version: Option<crate::version::Version>,
) -> Result<()> {
    let project_dir = find_project_dir(dir)?;
    let sdk = match dart_version {
        Some(version) => Sdk::dart_only(version),
        None => Sdk::detect()?,
    };
    run_get(
        warm::warm_dir(),
        project_dir,
        sdk,
        offline,
        dry_run,
        verbose,
    )
}

fn run_get(
    warm_dir: Option<PathBuf>,
    project_dir: PathBuf,
    sdk: Sdk,
    offline: bool,
    dry_run: bool,
    verbose: bool,
) -> Result<()> {
    // Warm repeat runs only need the finished package list; checking that cache
    // first avoids parsing the manifest, the lockfile, and every package.
    // `--dry-run` and `-v` take the normal path so their output never depends on
    // cache state.
    if !verbose
        && !dry_run
        && let Some(dir) = warm_dir.as_deref()
        && let Ok(Some(warm_data)) = warm::lookup_in(dir, &project_dir, &sdk)
    {
        package_config::write_install_outputs(
            &project_dir,
            &warm_data.packages,
            &warm_data.package_graph,
            &sdk,
        )?;
        println!("Got dependencies!");
        return Ok(());
    }
    let warm_inputs = warm::InputSnapshot::read(&project_dir).ok();
    let project = Project::load_at(project_dir, sdk, offline, verbose)?;
    if offline {
        let Some(lock) = project.lock.as_ref() else {
            bail!("no pubspec.lock; run `flux get` without --offline first");
        };
        check_root_environment(&project.sdk, &project.pubspec)?;
        verify_lock_satisfies_pubspec(&project.dir, &project.pubspec, lock)?;
        let resolution = resolution_from_lock(&project, lock)?;
        if !lock_resolution_valid(&project, &project.pubspec, lock, &resolution) {
            bail!("pubspec.lock is out of date; run `flux get` online");
        }
        if dry_run {
            println!("Dry run: no files were changed.");
            return Ok(());
        }
        write_outputs(
            &project,
            &project.pubspec,
            &resolution,
            warm_dir.as_deref(),
            warm_inputs.as_ref(),
        )?;
        println!("Got dependencies!");
        return Ok(());
    }
    // The common case: `pubspec.lock` already satisfies the manifest. Skip
    // PubGrub and pub.dev entirely and hydrate from the local cache.
    if let Some(resolution) = lock_fast_path(&project, dry_run)? {
        if dry_run {
            println!("Dry run: no files were changed.");
            return Ok(());
        }
        write_outputs(
            &project,
            &project.pubspec,
            &resolution,
            warm_dir.as_deref(),
            warm_inputs.as_ref(),
        )?;
        println!("Got dependencies!");
        return Ok(());
    }
    println!("Resolving dependencies...");
    let locked = project.locked_packages();
    let plan = plan(&project, &project.pubspec, locked, false)?;
    apply(
        &project,
        &plan,
        None,
        &project.pubspec,
        dry_run,
        warm_dir.as_deref(),
    )
}

/// Satisfy the manifest from `pubspec.lock` without resolving anything, when
/// the lock is complete and every package is (or can be fetched into) the
/// cache. Returns `None` when full resolution is required.
fn lock_fast_path(project: &Project, dry_run: bool) -> Result<Option<Resolution>> {
    let Some(lock) = project.lock.as_ref() else {
        return Ok(None);
    };
    check_root_environment(&project.sdk, &project.pubspec)?;
    // Direct dependencies must agree with the lock before any download.
    if verify_lock_satisfies_pubspec(&project.dir, &project.pubspec, lock).is_err() {
        return Ok(None);
    }
    let missing = missing_archives(project, lock);
    if !missing.is_empty() && (dry_run || download_archives(project, &missing).is_err()) {
        // Let full resolution report (and recover from) a stale lock.
        return Ok(None);
    }
    let Ok(resolution) = resolution_from_lock(project, lock) else {
        return Ok(None);
    };
    if !lock_resolution_valid(project, &project.pubspec, lock, &resolution) {
        return Ok(None);
    }
    Ok(Some(resolution))
}

/// A hosted archive the lock pins but the cache lacks.
struct MissingArchive {
    name: String,
    version: String,
    host: Option<String>,
    archive_url: String,
    sha256: Option<String>,
}

fn missing_archives(project: &Project, lock: &Lockfile) -> Vec<MissingArchive> {
    lock.packages
        .values()
        .filter_map(|entry| match &entry.source {
            LockSource::Hosted { url, sha256, .. } => {
                let host = normalize_host(Some(url));
                let version = entry.version.to_string();
                if project
                    .cache
                    .hosted_cached(&entry.name, &version, host.as_deref())
                    .is_some()
                {
                    return None;
                }
                // pub's canonical archive URL; the lock's sha256 verifies it.
                let base = host.as_deref().unwrap_or(crate::pubdev::DEFAULT_HOST);
                Some(MissingArchive {
                    name: entry.name.clone(),
                    archive_url: format!("{base}/api/archives/{}-{version}.tar.gz", entry.name),
                    version,
                    host,
                    sha256: sha256.clone(),
                })
            }
            _ => None,
        })
        .collect()
}

fn download_archives(project: &Project, missing: &[MissingArchive]) -> Result<()> {
    println!("Downloading packages...");
    parallel_map(missing, |missing| {
        project
            .cache
            .ensure_hosted(
                &missing.name,
                &missing.version,
                missing.host.as_deref(),
                &missing.archive_url,
                missing.sha256.as_deref(),
            )
            .map(|_| ())
    })?;
    Ok(())
}

/// Re-check the whole lockfile-derived graph: every edge's constraint, source,
/// SDK support, path pubspec version, and that no lock entries are orphaned.
fn lock_resolution_valid(
    project: &Project,
    root: &Pubspec,
    lock: &Lockfile,
    resolution: &Resolution,
) -> bool {
    let overrides = &root.dependency_overrides;
    let mut visited = BTreeSet::new();
    let mut stack: Vec<String> = Vec::new();
    for (name, dep) in root.dependencies.iter().chain(root.dev_dependencies.iter()) {
        if !lock_edge_ok(project, overrides, name, dep, lock) {
            return false;
        }
        stack.push(name.clone());
    }
    while let Some(name) = stack.pop() {
        if !visited.insert(name.clone()) {
            continue;
        }
        let Some(package) = resolution.packages.get(&name) else {
            return false;
        };
        if !project.sdk.supports(&package.pubspec) {
            return false;
        }
        // A path or SDK package's pubspec version must still match its lock
        // entry; otherwise the lock is stale.
        if matches!(&package.source, Source::Path { .. } | Source::Sdk { .. })
            && package
                .pubspec
                .version
                .as_ref()
                .is_some_and(|version| version != &package.version)
        {
            return false;
        }
        for (dep_name, dep) in &package.pubspec.dependencies {
            if !lock_edge_ok(project, overrides, dep_name, dep, lock) {
                return false;
            }
            stack.push(dep_name.clone());
        }
    }
    // Removed direct dependencies leave orphans; the lock must describe
    // exactly the reachable graph.
    lock.packages.len() == visited.len() && lock.packages.keys().all(|name| visited.contains(name))
}

fn lock_edge_ok(
    project: &Project,
    overrides: &BTreeMap<String, crate::pubspec::Dependency>,
    name: &str,
    dep: &crate::pubspec::Dependency,
    lock: &Lockfile,
) -> bool {
    let effective = overrides.get(name).unwrap_or(dep);
    let Some(entry) = lock.packages.get(name) else {
        return false;
    };
    effective.constraint.allows(&entry.version)
        && same_lock_source(&project.dir, &effective.source, &entry.source)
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
            let expected = if pubspec.dependency_overrides.contains_key(name) {
                DepKind::Override.lock_label()
            } else if pubspec.dependencies.contains_key(name) {
                DepKind::Main.lock_label()
            } else {
                DepKind::Dev.lock_label()
            };
            if entry.dependency.as_deref() != Some(expected) {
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
        ) => normalize_host(url.as_deref()) == normalize_host(Some(locked_url)),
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
                normalize_source(source, Some(project_dir)),
                normalize_source(&locked_source, Some(project_dir)),
            ) {
                (Ok(a), Ok(b)) => same_source(&a, &b),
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
                && normalized_git_path(path.as_deref())
                    == normalized_git_path(locked_path.as_deref())
        }
        _ => false,
    }
}

fn resolution_from_lock(project: &Project, lock: &Lockfile) -> Result<Resolution> {
    // Only `environment.sdk` (for package_config) comes from these pubspecs, so
    // parse them in parallel; a large lockfile is mostly file reads.
    let entries: Vec<(&String, &LockedPackage)> = lock.packages.iter().collect();
    let resolved = parallel_map(&entries, |(name, entry)| {
        let dir = lock_entry_dir(project, name, entry)?;
        let (source, pubspec) = match &entry.source {
            LockSource::Hosted { url, .. } => {
                let (pubspec, _) = Pubspec::load(&dir.join("pubspec.yaml"))?;
                (
                    Source::Hosted {
                        url: normalize_host(Some(url)),
                    },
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
                    package.pubspec.clone(),
                )
            }
            LockSource::Git {
                url,
                reference,
                path,
                ..
            } => {
                let (pubspec, _) = Pubspec::load(&dir.join("pubspec.yaml"))?;
                (
                    Source::Git {
                        url: url.clone(),
                        reference: reference.clone(),
                        path: path.clone(),
                    },
                    pubspec,
                )
            }
            LockSource::Path { .. } => {
                let (pubspec, _) = Pubspec::load(&dir.join("pubspec.yaml"))?;
                (
                    Source::Path {
                        path: dir.to_string_lossy().into_owned(),
                    },
                    pubspec,
                )
            }
            LockSource::Other { source, .. } => {
                bail!("unsupported lock source `{source}` for `{name}`")
            }
        };
        Ok((
            name.to_string(),
            ResolvedPackage {
                name: name.to_string(),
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
        ))
    })?;
    Ok(Resolution {
        packages: resolved.into_iter().collect(),
        sdks: ResolvedSdks {
            dart: lock.sdks.get("dart").cloned(),
            flutter: lock.sdks.get("flutter").cloned(),
        },
    })
}

fn static_label(label: Option<&str>) -> &'static str {
    match label {
        Some("direct main") => DepKind::Main.lock_label(),
        Some("direct dev") => DepKind::Dev.lock_label(),
        Some("direct overridden") => DepKind::Override.lock_label(),
        _ => "transitive",
    }
}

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
    let (target_kind, other_kind) = if dev {
        (DepKind::Dev, DepKind::Main)
    } else {
        (DepKind::Main, DepKind::Dev)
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
                let latest = info.latest().with_context(|| {
                    format!("package `{}` has no published versions", info.name)
                })?;
                format!("^{}", latest.version)
            }
        };
        text = pubspec::remove_dependency(&text, other_kind.section(), &name);
        text = pubspec::set_dependency(
            &text,
            target_kind.section(),
            &name,
            &pubspec::render_constraint(&constraint_text),
        );
    }

    let mut new_pubspec = Pubspec::parse(&text).context("editing pubspec.yaml")?;
    new_pubspec.apply_dependency_overrides(project.overrides.as_deref())?;
    println!("Resolving dependencies...");
    let plan = plan(&project, &new_pubspec, project.locked_packages(), false)?;
    let warm = warm::warm_dir();
    apply(
        &project,
        &plan,
        Some(&text),
        &new_pubspec,
        dry_run,
        warm.as_deref(),
    )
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
        text = pubspec::remove_dependency(&text, DepKind::Main.section(), name);
        text = pubspec::remove_dependency(&text, DepKind::Dev.section(), name);
    }
    let mut new_pubspec = Pubspec::parse(&text).context("editing pubspec.yaml")?;
    new_pubspec.apply_dependency_overrides(project.overrides.as_deref())?;
    println!("Resolving dependencies...");
    let plan = plan(&project, &new_pubspec, project.locked_packages(), false)?;
    let warm = warm::warm_dir();
    apply(
        &project,
        &plan,
        Some(&text),
        &new_pubspec,
        dry_run,
        warm.as_deref(),
    )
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
    let plan = plan(&project, &project.pubspec, locked, true)?;
    let warm = warm::warm_dir();
    apply(
        &project,
        &plan,
        None,
        &project.pubspec,
        dry_run,
        warm.as_deref(),
    )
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_helpers::fake_project;
    use crate::lockfile::LockedPackage;
    use crate::package_config::{Entry, ROOT_URI};
    use crate::version::Version;

    fn hosted_lock_entry(name: &str, version: &str) -> LockedPackage {
        LockedPackage {
            name: name.into(),
            version: Version::parse(version).unwrap(),
            dependency: Some("direct main".into()),
            source: LockSource::Hosted {
                name: name.into(),
                url: "https://pub.dev".into(),
                sha256: Some("deadbeef".into()),
            },
        }
    }

    fn cache_hosted(project_root: &Path, name: &str, version: &str, body: &str) {
        let dir = project_root.join(format!(".pub_cache/hosted/pub.dev/{name}-{version}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pubspec.yaml"), body).unwrap();
    }

    #[test]
    fn lock_fast_path_hydrates_a_complete_lock_without_network() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        cache_hosted(
            root,
            "http",
            "1.2.0",
            "name: http\nversion: 1.2.0\nenvironment:\n  sdk: '>=3.0.0 <4.0.0'\ndependencies:\n  meta: ^1.0.0\n",
        );
        cache_hosted(
            root,
            "meta",
            "1.5.0",
            "name: meta\nversion: 1.5.0\nenvironment:\n  sdk: '>=3.0.0 <4.0.0'\n",
        );
        let local = root.join("local_pkg");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(
            local.join("pubspec.yaml"),
            "name: local_pkg\nversion: 0.1.0\nenvironment:\n  sdk: '>=3.0.0 <4.0.0'\n",
        )
        .unwrap();

        let mut lock = Lockfile::default();
        lock.packages
            .insert("http".into(), hosted_lock_entry("http", "1.2.0"));
        lock.packages
            .insert("meta".into(), hosted_lock_entry("meta", "1.5.0"));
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

        let project = fake_project(
            root,
            "name: app\nenvironment:\n  sdk: '>=3.0.0 <4.0.0'\ndependencies:\n  http: ^1.0.0\n  local_pkg:\n    path: local_pkg\n",
            Some(lock.clone()),
        );
        let resolution = lock_fast_path(&project, false).unwrap().unwrap();
        assert_eq!(resolution.packages.len(), 3);

        // Removing a transitive entry makes the lock incomplete.
        let mut broken = lock.clone();
        broken.packages.remove("meta");
        let project = fake_project(
            root,
            "name: app\nenvironment:\n  sdk: '>=3.0.0 <4.0.0'\ndependencies:\n  http: ^1.0.0\n  local_pkg:\n    path: local_pkg\n",
            Some(broken),
        );
        assert!(lock_fast_path(&project, false).unwrap().is_none());

        // An orphaned lock entry (a removed dependency) is stale too.
        let mut orphan = lock.clone();
        orphan
            .packages
            .insert("stale".into(), hosted_lock_entry("stale", "9.9.9"));
        let project = fake_project(
            root,
            "name: app\nenvironment:\n  sdk: '>=3.0.0 <4.0.0'\ndependencies:\n  http: ^1.0.0\n  local_pkg:\n    path: local_pkg\n",
            Some(orphan),
        );
        assert!(lock_fast_path(&project, false).unwrap().is_none());
    }

    #[test]
    fn lock_fast_path_rejects_transitive_constraint_violations() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        cache_hosted(
            root,
            "http",
            "1.2.0",
            "name: http\nversion: 1.2.0\nenvironment:\n  sdk: '>=3.0.0 <4.0.0'\ndependencies:\n  meta: ^1.6.0\n",
        );
        cache_hosted(
            root,
            "meta",
            "1.5.0",
            "name: meta\nversion: 1.5.0\nenvironment:\n  sdk: '>=3.0.0 <4.0.0'\n",
        );
        let mut lock = Lockfile::default();
        lock.packages
            .insert("http".into(), hosted_lock_entry("http", "1.2.0"));
        lock.packages
            .insert("meta".into(), hosted_lock_entry("meta", "1.5.0"));
        let project = fake_project(
            root,
            "name: app\nenvironment:\n  sdk: '>=3.0.0 <4.0.0'\ndependencies:\n  http: ^1.0.0\n",
            Some(lock),
        );
        // http requires meta ^1.6.0 but the lock pins 1.5.0.
        assert!(lock_fast_path(&project, false).unwrap().is_none());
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

        // A direct dependency moving to dev_dependencies must invalidate the lock.
        lock.packages.get_mut("local_pkg").unwrap().dependency = Some("direct dev".into());
        assert!(verify_lock_satisfies_pubspec(dir.path(), &pubspec, &lock).is_err());
        lock.packages.get_mut("local_pkg").unwrap().dependency = Some("direct main".into());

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

    /// A project whose `pubspec.yaml` cannot be parsed. Only the warm path can
    /// succeed, so a successful `get` proves the cached package list was used.
    fn warm_fixture(root: &Path) -> (PathBuf, Vec<Entry>) {
        let project = root.join("app");
        let pkg = root.join("pkg");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(
            project.join("pubspec.yaml"),
            "name: app\ndependencies: [oops\n",
        )
        .unwrap();
        std::fs::write(project.join("pubspec.lock"), "packages: {}\n").unwrap();
        std::fs::write(pkg.join("pubspec.yaml"), "name: pkg\n").unwrap();
        let sdk_dir = root.join("flutter");
        std::fs::create_dir_all(sdk_dir.join("bin/cache/dart-sdk")).unwrap();
        std::fs::write(sdk_dir.join("bin/cache/dart-sdk/version"), "3.14.2\n").unwrap();
        std::fs::write(
            sdk_dir.join("bin/cache/flutter.version.json"),
            r#"{"frameworkVersion":"3.50.2"}"#,
        )
        .unwrap();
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
        (project, packages)
    }

    #[test]
    fn warm_fast_path_writes_the_cached_package_list() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (project, packages) = warm_fixture(root);
        let warm = root.join("warm");
        let resolution = Resolution {
            packages: BTreeMap::new(),
            sdks: ResolvedSdks::default(),
        };
        let sdk = Sdk::from_flutter_root(&root.join("flutter")).unwrap();
        let inputs = warm::InputSnapshot::read(&project).unwrap();
        let root_pubspec = Pubspec::parse("name: app\n").unwrap();
        let graph = package_config::serialize_graph(&root_pubspec, &resolution).unwrap();
        warm::record_in(&warm, &project, &sdk, &inputs, &resolution, packages, graph).unwrap();

        run_get(
            Some(warm),
            project.clone(),
            Sdk::from_flutter_root(&root.join("flutter")).unwrap(),
            false,
            false,
            false,
        )
        .unwrap();

        let config: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(project.join(".dart_tool/package_config.json")).unwrap(),
        )
        .unwrap();
        let names: Vec<&str> = config["packages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["name"].as_str())
            .collect();
        assert_eq!(names, vec!["pkg", "app"]);
    }

    #[test]
    fn warm_fast_path_is_skipped_for_verbose_and_dry_run() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (project, packages) = warm_fixture(root);
        let warm = root.join("warm");
        let resolution = Resolution {
            packages: BTreeMap::new(),
            sdks: ResolvedSdks::default(),
        };
        let sdk = Sdk::from_flutter_root(&root.join("flutter")).unwrap();
        let inputs = warm::InputSnapshot::read(&project).unwrap();
        let root_pubspec = Pubspec::parse("name: app\n").unwrap();
        let graph = package_config::serialize_graph(&root_pubspec, &resolution).unwrap();
        warm::record_in(&warm, &project, &sdk, &inputs, &resolution, packages, graph).unwrap();

        for (dry_run, verbose) in [(true, false), (false, true)] {
            let error = run_get(
                Some(warm.clone()),
                project.clone(),
                Sdk::from_flutter_root(&root.join("flutter")).unwrap(),
                false,
                dry_run,
                verbose,
            )
            .unwrap_err();
            assert!(
                format!("{error:#}").contains("parsing"),
                "the cold path must run instead: {error:#}"
            );
            assert!(!project.join(".dart_tool/package_config.json").exists());
        }
    }
}
