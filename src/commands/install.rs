//! Dependency installation and manifest-editing commands (`get`, `add`, `remove`, `upgrade`).

use super::{Project, lock_entry_dir, parallel_map};
use crate::cache::{self, Cache};
use crate::lockfile::{LockSource, Lockfile};
use crate::package_config;
use crate::pubdev::normalize_host;
use crate::pubspec::{self, DepKind, Pubspec, Source};
use crate::resolver::{
    LockedPackages, Resolution, ResolvedPackage, ResolvedSdks, check_root_environment,
    normalize_source, normalized_git_path, same_source,
};
use crate::version::VersionConstraint;
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::Path;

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
        cache::atomic_write(&project.dir.join("pubspec.yaml"), text)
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
        .filter_map(|package| match &package.source {
            Source::Hosted { url } => Some((package, url)),
            _ => None,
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
        check_root_environment(&project.sdk, &project.pubspec)?;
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
    let mut packages = BTreeMap::new();
    for (name, entry) in &lock.packages {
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
        Some("direct main") => DepKind::Main.lock_label(),
        Some("direct dev") => DepKind::Dev.lock_label(),
        Some("direct overridden") => DepKind::Override.lock_label(),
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
        text = pubspec::remove_dependency(&text, DepKind::Main.section(), name);
        text = pubspec::remove_dependency(&text, DepKind::Dev.section(), name);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_helpers::fake_project;
    use crate::lockfile::LockedPackage;
    use crate::version::Version;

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
}
