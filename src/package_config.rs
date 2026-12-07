//! Writing `.dart_tool/package_config.json` (config version 2).

use crate::cache::Cache;
use crate::pubspec::{Pubspec, Source};
use crate::resolver::Resolution;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::path::Path;
use url::Url;

#[derive(Serialize)]
struct Entry {
    name: String,
    #[serde(rename = "rootUri")]
    root_uri: String,
    #[serde(rename = "packageUri")]
    package_uri: String,
    #[serde(rename = "languageVersion")]
    language_version: String,
}

#[derive(Serialize)]
struct Config {
    #[serde(rename = "configVersion")]
    config_version: u32,
    packages: Vec<Entry>,
    generated: String,
    generator: String,
    #[serde(rename = "generatorVersion")]
    generator_version: String,
}

pub fn write(
    project_dir: &Path,
    root: &Pubspec,
    resolution: &Resolution,
    cache: &Cache,
) -> Result<()> {
    let mut packages = Vec::with_capacity(resolution.packages.len() + 1);
    for (name, package) in &resolution.packages {
        let dir = match &package.source {
            Source::Hosted { url } => cache
                .hosted_cached(name, &package.version.to_string(), url.as_deref())
                .or_else(|| package.dir.clone())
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
        let root_uri = file_uri(&dir)?;
        packages.push(Entry {
            name: name.clone(),
            root_uri,
            package_uri: "lib/".into(),
            language_version: package.pubspec.language_version(),
        });
    }

    // The root package is written last, with a relative URI, exactly like pub.
    packages.push(Entry {
        name: root.name.clone(),
        root_uri: "../".into(),
        package_uri: "lib/".into(),
        language_version: root.language_version(),
    });

    let generated = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into());
    let config = Config {
        config_version: 2,
        packages,
        generated,
        generator: "flux".into(),
        generator_version: env!("CARGO_PKG_VERSION").into(),
    };

    let path = project_dir.join(".dart_tool/package_config.json");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(&config)? + "\n";
    std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

fn file_uri(path: &Path) -> Result<String> {
    let absolute =
        std::path::absolute(path).with_context(|| format!("resolving {}", path.display()))?;
    let url = Url::from_file_path(&absolute)
        .map_err(|_| anyhow::anyhow!("cannot convert {} to a file URI", absolute.display()))?;
    Ok(url.to_string())
}

/// Parse a package_config for callers that need to verify or inspect it.
pub fn read(path: &Path) -> Result<serde_json::Value> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

pub fn package_names(config: &serde_json::Value) -> Result<Vec<String>> {
    let Some(packages) = config.get("packages").and_then(|v| v.as_array()) else {
        bail!("package_config.json has no packages array");
    };
    Ok(packages
        .iter()
        .filter_map(|entry| entry.get("name").and_then(|v| v.as_str()))
        .map(str::to_string)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolver::{ResolvedPackage, ResolvedSdks};
    use crate::version::Version;
    use std::collections::BTreeMap;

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
        write(dir.path(), &root, &resolution, &cache).unwrap();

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
        assert_eq!(entries[1]["rootUri"], "../");
        assert_eq!(entries[1]["languageVersion"], "3.14");
        assert_eq!(config["generator"], "flux");
    }
}
