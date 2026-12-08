//! Read-only inspection commands (`outdated`, `deps`, `search`, `info`).

use super::{Project, lock_entry_dir, parallel_map};
use crate::lockfile::Lockfile;
use crate::pubdev::{Client, PackageInfo, SharedHttp, default_metadata_cache};
use crate::pubspec::{Dependency, Pubspec, Source};
use crate::sdk::Sdk;
use crate::version::{Version, VersionConstraint};
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::Path;

/// A client that reuses flux's on-disk metadata cache.
fn cached_client() -> Client {
    Client::with_http_and_root(false, SharedHttp::default(), default_metadata_cache())
}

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
    let hosted_deps: Vec<(&String, &Dependency, Option<&str>)> = project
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
        let latest = info
            .latest()
            .with_context(|| format!("package `{}` has no published versions", info.name))?
            .version
            .clone();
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

fn upgradable_version(
    info: &PackageInfo,
    constraint: &VersionConstraint,
    sdk: &Sdk,
) -> Option<Version> {
    let matches = |version: &&crate::pubdev::VersionInfo| {
        if version.retracted || !constraint.allows(&version.version) {
            return false;
        }
        let (sdk_constraint, flutter) = version.environment();
        sdk.supports_constraints(sdk_constraint, flutter)
    };
    info.versions
        .iter()
        .find(|version| !version.version.is_prerelease() && matches(version))
        .or_else(|| info.versions.iter().find(matches))
        .map(|version| version.version.clone())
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
        let deps = lock_entry_dir(project, name, entry)
            .ok()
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

pub fn search(query: &str, limit: usize, json: bool) -> Result<()> {
    if query.trim().is_empty() {
        bail!("provide a search query");
    }
    let client = cached_client();
    let names: Vec<String> = client.search(query)?.into_iter().take(limit).collect();
    let results = parallel_map(&names, |name| {
        Ok(match client.package_info(name, None) {
            Ok(info) => {
                let version = info.latest().map(|v| v.version.clone());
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
    let client = cached_client();
    let info = client.package_info(package, None)?;
    let latest = info
        .latest()
        .with_context(|| format!("package `{}` has no published versions", info.name))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_helpers::{fake_project, version_info};
    use crate::lockfile::{LockSource, LockedPackage};

    #[test]
    fn selects_latest_and_upgradable_skipping_retracted_and_prerelease() {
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
        assert_eq!(info.latest().unwrap().version, Version::new(1, 4, 0));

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
            pre_only.latest().unwrap().version.to_string(),
            "0.1.0-dev.1"
        );

        let empty = PackageInfo {
            name: "demo".into(),
            description: None,
            homepage: None,
            repository: None,
            versions: vec![],
        };
        assert!(empty.latest().is_none());
    }

    #[test]
    fn reads_lock_children_and_recurses_tree_json_with_cycles() {
        let dir = tempfile::tempdir().unwrap();
        let cached_http = dir.path().join(".pub_cache/hosted/pub.dev/http-1.2.0");
        std::fs::create_dir_all(&cached_http).unwrap();
        std::fs::write(
            cached_http.join("pubspec.yaml"),
            "name: http\nversion: 1.2.0\ndependencies:\n  meta: ^1.0.0\n",
        )
        .unwrap();

        let mut lock = Lockfile::default();
        for (name, ver) in [
            ("http", "1.2.0"),
            ("a", "1.0.0"),
            ("b", "1.0.0"),
            ("c", "1.0.0"),
        ] {
            lock.packages.insert(
                name.into(),
                LockedPackage {
                    name: name.into(),
                    version: Version::parse(ver).unwrap(),
                    dependency: Some("transitive".into()),
                    source: LockSource::Hosted {
                        name: name.into(),
                        url: "https://pub.dev".into(),
                        sha256: None,
                    },
                },
            );
        }
        let project = fake_project(dir.path(), "name: app\n", Some(lock.clone()));
        let mut children = lock_children(&project, &lock);
        assert_eq!(children["http"], vec!["meta".to_string()]);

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
}
