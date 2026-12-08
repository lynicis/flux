//! Writing `.dart_tool/package_config.json` (config version 2).

use crate::cache::Cache;
use crate::pubspec::{Pubspec, Source};
use crate::resolver::Resolution;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use url::Url;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) name: String,
    #[serde(rename = "rootUri")]
    pub(crate) root_uri: String,
    #[serde(rename = "packageUri")]
    pub(crate) package_uri: String,
    #[serde(rename = "languageVersion")]
    pub(crate) language_version: String,
}

#[derive(Serialize, Deserialize)]
struct Config {
    #[serde(rename = "configVersion")]
    config_version: u32,
    packages: Vec<Entry>,
    #[serde(default)]
    generated: String,
    #[serde(default)]
    generator: String,
    #[serde(default, rename = "generatorVersion")]
    generator_version: String,
}

/// `rootUri` of the project's own entry, relative to `.dart_tool/`.
pub(crate) const ROOT_URI: &str = "../";

/// Build the package list (including the root package) for `resolution`.
pub(crate) fn entries(
    root: &Pubspec,
    resolution: &Resolution,
    cache: &Cache,
) -> Result<Vec<Entry>> {
    let mut packages = Vec::with_capacity(resolution.packages.len() + 1);
    for (name, package) in &resolution.packages {
        let dir = match &package.source {
            Source::Hosted { url } => package
                .dir
                .clone()
                .or_else(|| cache.hosted_cached(name, &package.version.to_string(), url.as_deref()))
                .with_context(|| {
                    format!(
                        "`{name} {}` is not present in the pub cache",
                        package.version
                    )
                })?,
            Source::Path { .. } | Source::Sdk { .. } | Source::Git { .. } => package
                .dir
                .clone()
                .with_context(|| format!("no directory for `{name}`"))?,
        };
        packages.push(Entry {
            name: name.clone(),
            root_uri: file_uri(&dir)?,
            package_uri: "lib/".into(),
            language_version: package.pubspec.language_version(),
        });
    }

    // The root package is written last, with a relative URI, exactly like pub.
    packages.push(Entry {
        name: root.name.clone(),
        root_uri: ROOT_URI.into(),
        package_uri: "lib/".into(),
        language_version: root.language_version(),
    });
    Ok(packages)
}

/// Write the config unless flux already wrote an identical one. The
/// timestamp-only difference is discarded so watchers do not reload; a file
/// some other tool wrote is always replaced.
pub(crate) fn write_entries(project_dir: &Path, packages: &[Entry]) -> Result<()> {
    let path = project_dir.join(".dart_tool/package_config.json");
    if let Ok(text) = std::fs::read_to_string(&path)
        && let Ok(existing) = serde_json::from_str::<Config>(&text)
        && existing.config_version == 2
        && existing.generator == "flux"
        && existing.packages == packages
    {
        return Ok(());
    }

    let generated = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into());
    let config = Config {
        config_version: 2,
        packages: packages.to_vec(),
        generated,
        generator: "flux".into(),
        generator_version: env!("CARGO_PKG_VERSION").into(),
    };

    let text = serde_json::to_string_pretty(&config)? + "\n";
    crate::cache::atomic_write(&path, text)?;
    Ok(())
}

pub(crate) fn file_uri(path: &Path) -> Result<String> {
    let absolute =
        std::path::absolute(path).with_context(|| format!("resolving {}", path.display()))?;
    let url = Url::from_file_path(&absolute)
        .map_err(|_| anyhow::anyhow!("cannot convert {} to a file URI", absolute.display()))?;
    Ok(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolver::{ResolvedPackage, ResolvedSdks};
    use crate::version::Version;
    use anyhow::bail;
    use std::collections::BTreeMap;

    fn read(path: &Path) -> Result<serde_json::Value> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    fn package_names(config: &serde_json::Value) -> Result<Vec<String>> {
        let Some(packages) = config.get("packages").and_then(|v| v.as_array()) else {
            bail!("package_config.json has no packages array");
        };
        Ok(packages
            .iter()
            .filter_map(|entry| entry.get("name").and_then(|v| v.as_str()))
            .map(str::to_string)
            .collect())
    }

    #[test]
    fn writes_package_config() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::with_root(dir.path().join("cache"), false).unwrap();
        let lib = dir.path().join("cache/hosted/pub.dev/demo-1.0.0");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(lib.join("pubspec.yaml"), "name: demo\n").unwrap();

        let mut packages = BTreeMap::new();
        packages.insert(
            "demo".to_string(),
            ResolvedPackage {
                name: "demo".into(),
                version: Version::parse("1.0.0").unwrap(),
                source: Source::Hosted { url: None },
                pubspec: Pubspec::parse("name: demo\nenvironment:\n  sdk: ^3.4.0\n").unwrap(),
                label: "direct main",
                dir: Some(lib.clone()),
                archive_url: None,
                archive_sha256: None,
                resolved_ref: None,
            },
        );
        let resolution = Resolution {
            packages,
            sdks: ResolvedSdks::default(),
        };
        let root = Pubspec::parse("name: app\nenvironment:\n  sdk: ^3.14.2\n").unwrap();
        let packages = entries(&root, &resolution, &cache).unwrap();
        write_entries(dir.path(), &packages).unwrap();

        let config = read(&dir.path().join(".dart_tool/package_config.json")).unwrap();
        assert_eq!(config["configVersion"], 2);
        let names = package_names(&config).unwrap();
        assert_eq!(names, vec!["demo", "app"]);
        let entries = config["packages"].as_array().unwrap();
        assert_eq!(
            entries[0]["rootUri"],
            Url::from_file_path(&lib).unwrap().to_string()
        );
        assert_eq!(entries[0]["languageVersion"], "3.4");
        assert_eq!(entries[1]["rootUri"], ROOT_URI);
        assert_eq!(entries[1]["languageVersion"], "3.14");
        assert_eq!(config["generator"], "flux");
    }

    #[test]
    fn explicit_package_dir_wins_over_the_pub_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::with_root(dir.path().join("cache"), false).unwrap();
        let cached = dir.path().join("cache/hosted/pub.dev/demo-1.0.0");
        std::fs::create_dir_all(&cached).unwrap();
        std::fs::write(cached.join("pubspec.yaml"), "name: demo\n").unwrap();
        let elsewhere = dir.path().join("elsewhere/demo-1.0.0");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("pubspec.yaml"), "name: demo\n").unwrap();

        let resolution = |dir: Option<std::path::PathBuf>| {
            let mut packages = BTreeMap::new();
            packages.insert(
                "demo".to_string(),
                ResolvedPackage {
                    name: "demo".into(),
                    version: Version::parse("1.0.0").unwrap(),
                    source: Source::Hosted { url: None },
                    pubspec: Pubspec::parse("name: demo\nenvironment:\n  sdk: ^3.4.0\n").unwrap(),
                    label: "direct main",
                    dir,
                    archive_url: None,
                    archive_sha256: None,
                    resolved_ref: None,
                },
            );
            Resolution {
                packages,
                sdks: ResolvedSdks::default(),
            }
        };
        let root = Pubspec::parse("name: app\nenvironment:\n  sdk: ^3.14.2\n").unwrap();

        let explicit = entries(&root, &resolution(Some(elsewhere.clone())), &cache).unwrap();
        assert_eq!(explicit[0].root_uri, file_uri(&elsewhere).unwrap());

        let from_cache = entries(&root, &resolution(None), &cache).unwrap();
        assert_eq!(from_cache[0].root_uri, file_uri(&cached).unwrap());
    }

    #[test]
    fn only_skips_a_flux_written_config_with_an_identical_list() {
        let dir = tempfile::tempdir().unwrap();
        let packages = vec![
            Entry {
                name: "demo".into(),
                root_uri: "file:///tmp/demo/".into(),
                package_uri: "lib/".into(),
                language_version: "3.4".into(),
            },
            Entry {
                name: "app".into(),
                root_uri: ROOT_URI.into(),
                package_uri: "lib/".into(),
                language_version: "3.14".into(),
            },
        ];
        write_entries(dir.path(), &packages).unwrap();
        let path = dir.path().join(".dart_tool/package_config.json");

        // Mark the timestamp so a rewrite is observable.
        let mut value = read(&path).unwrap();
        value["generated"] = serde_json::json!("1970-01-01T00:00:00Z");
        std::fs::write(&path, serde_json::to_string_pretty(&value).unwrap() + "\n").unwrap();

        write_entries(dir.path(), &packages).unwrap();
        assert_eq!(
            read(&path).unwrap()["generated"],
            "1970-01-01T00:00:00Z",
            "a flux-written config with an identical list must not be rewritten"
        );

        let mut changed = packages.clone();
        changed[0].language_version = "3.5".into();
        write_entries(dir.path(), &changed).unwrap();
        assert_eq!(read(&path).unwrap()["generator"], "flux");

        // A config another tool wrote is never adopted, even with the same list.
        let mut value = read(&path).unwrap();
        value["generator"] = serde_json::json!("pub");
        std::fs::write(&path, serde_json::to_string_pretty(&value).unwrap() + "\n").unwrap();
        write_entries(dir.path(), &changed).unwrap();
        assert_eq!(
            read(&path).unwrap()["generator"],
            "flux",
            "a pub-written config must be replaced"
        );
    }
}
