//! Writing install outputs and admitting Flutter tests against the on-disk package graph.

use crate::cache::Cache;
use crate::pubspec::{Pubspec, Source, validate_package_name};
use crate::resolver::Resolution;
use crate::sdk::Sdk;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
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

/// Write the install outputs, returning the exact graph text for warm reuse.
pub(crate) fn write_entries(
    project_dir: &Path,
    root: &Pubspec,
    resolution: &Resolution,
    sdk: &Sdk,
    packages: &[Entry],
) -> Result<String> {
    let graph_json = serialize_graph(root, resolution)?;
    write_install_outputs(project_dir, packages, &graph_json, sdk)?;
    Ok(graph_json)
}

pub(crate) fn write_install_outputs(
    project_dir: &Path,
    packages: &[Entry],
    graph_json: &str,
    sdk: &Sdk,
) -> Result<()> {
    write_package_config(project_dir, packages)?;
    crate::cache::atomic_write(
        &project_dir.join(".dart_tool/package_graph.json"),
        graph_json,
    )?;
    if let Some(version) = &sdk.flutter_version {
        crate::cache::atomic_write(
            &project_dir.join(".dart_tool/version"),
            format!("{version}\n"),
        )?;
    }
    Ok(())
}

fn write_package_config(project_dir: &Path, packages: &[Entry]) -> Result<()> {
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

#[derive(Serialize, Deserialize)]
pub(crate) struct PackageGraph {
    pub(crate) roots: Vec<String>,
    pub(crate) packages: Vec<GraphPackage>,
    #[serde(rename = "configVersion")]
    pub(crate) config_version: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GraphPackage {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) dependencies: Vec<String>,
    #[serde(
        default,
        rename = "devDependencies",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub(crate) dev_dependencies: Vec<String>,
}

pub(crate) struct TestPackages {
    pub(crate) roots: BTreeMap<String, PathBuf>,
    pub(crate) graph: PackageGraph,
    graph_digest: [u8; 32],
    config_digest: [u8; 32],
}

impl TestPackages {
    pub(crate) fn check_metadata(&self, tool_dir: &Path) -> Result<()> {
        for (file, admitted) in [
            ("package_graph.json", self.graph_digest),
            ("package_config.json", self.config_digest),
        ] {
            let bytes = std::fs::read(tool_dir.join(file))
                .context("package metadata changed during build hook preparation")?;
            ensure!(
                Sha256::digest(&bytes)[..] == admitted,
                "package metadata changed during build hook preparation"
            );
        }
        Ok(())
    }
}

/// Validate the metadata Flutter will read and retain the graph used at admission.
pub(crate) fn test_package_roots(project: &Path) -> Result<TestPackages> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Locations {
        config_version: u32,
        packages: Vec<Location>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Location {
        name: String,
        root_uri: String,
        #[serde(default)]
        package_uri: String,
        #[serde(
            default,
            rename = "languageVersion",
            deserialize_with = "language_version"
        )]
        _language_version: (),
    }

    fn language_version<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
        let version = String::deserialize(deserializer)?;
        let valid = version.split_once('.').is_some_and(|(major, minor)| {
            [major, minor].into_iter().all(|number| {
                (number == "0" || !number.starts_with('0'))
                    && number.bytes().all(|digit| digit.is_ascii_digit())
                    && number.parse::<i32>().is_ok()
            })
        });
        if valid {
            Ok(())
        } else {
            Err(serde::de::Error::custom("invalid package language version"))
        }
    }

    #[derive(Deserialize)]
    struct GraphManifest {
        name: String,
        version: Option<String>,
        #[serde(default, deserialize_with = "null_to_empty")]
        dependencies: BTreeMap<String, serde_norway::Value>,
        #[serde(default, deserialize_with = "null_to_empty")]
        dev_dependencies: BTreeMap<String, serde_norway::Value>,
        #[serde(default, deserialize_with = "null_to_empty")]
        dependency_overrides: BTreeMap<String, serde_norway::Value>,
    }

    // Pub treats explicit null dependency sections as empty maps.
    fn null_to_empty<'de, D>(
        deserializer: D,
    ) -> Result<BTreeMap<String, serde_norway::Value>, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Ok(
            match Option::<serde_norway::Value>::deserialize(deserializer)? {
                Some(value) if !value.is_null() => {
                    serde_norway::from_value(value).map_err(serde::de::Error::custom)?
                }
                _ => BTreeMap::new(),
            },
        )
    }

    fn manifest(dir: &Path) -> Result<GraphManifest> {
        Ok(serde_norway::from_slice(&std::fs::read(
            dir.join("pubspec.yaml"),
        )?)?)
    }

    fn matches_edges(edges: &[String], declared: &BTreeMap<String, serde_norway::Value>) -> bool {
        edges.len() == declared.len()
            && edges.iter().all(|name| declared.contains_key(name))
            && edges.iter().collect::<HashSet<_>>().len() == edges.len()
    }

    let tool_dir = project.join(".dart_tool");
    let graph_bytes = std::fs::read(tool_dir.join("package_graph.json"))?;
    let config_bytes = std::fs::read(tool_dir.join("package_config.json"))?;
    let graph: PackageGraph = serde_json::from_slice(&graph_bytes)?;
    let config: Locations = serde_json::from_slice(&config_bytes)?;
    ensure!(
        graph.config_version == 1 && config.config_version == 2,
        "unsupported package metadata versions"
    );

    let mut root = manifest(project)?;
    if let Some(text) = Pubspec::read_dependency_overrides(project)? {
        let external: serde_norway::Value = serde_norway::from_str(&text)?;
        if let Some(overrides) = external
            .get("dependency_overrides")
            .filter(|overrides| !overrides.is_null())
        {
            root.dependency_overrides = serde_norway::from_value(overrides.clone())?;
        }
    }
    ensure!(
        graph.roots == [root.name.as_str()],
        "wrong project graph root"
    );
    let mut packages = HashMap::with_capacity(graph.packages.len());
    for package in &graph.packages {
        ensure!(
            packages.insert(package.name.as_str(), package).is_none(),
            "duplicate graph package {}",
            package.name
        );
    }
    let mut locations = HashMap::with_capacity(config.packages.len());
    for location in &config.packages {
        ensure!(
            locations.insert(location.name.as_str(), location).is_none(),
            "duplicate package location {}",
            location.name
        );
    }

    let base = Url::from_directory_path(&tool_dir)
        .ok()
        .context("invalid package config path")?;
    let mut reachable = BTreeMap::new();
    let mut expected_paths = HashMap::new();
    let mut pending = vec![root.name.as_str()];
    while let Some(name) = pending.pop() {
        if reachable.contains_key(name) {
            continue;
        }
        validate_package_name(name).context("invalid package in the admitted graph")?;
        let package = packages
            .get(name)
            .with_context(|| format!("missing graph package {name}"))?;
        let location = locations
            .get(name)
            .with_context(|| format!("missing package location {name}"))?;
        let mut uri = base.join(&location.root_uri)?;
        ensure!(
            uri.query().is_none() && uri.fragment().is_none(),
            "invalid package root URI"
        );
        let path = uri
            .to_file_path()
            .ok()
            .context("package root must be a file URI")?;
        if !location.package_uri.is_empty() {
            if !uri.path().ends_with('/') {
                uri.path_segments_mut()
                    .ok()
                    .context("invalid package root URI")?
                    .push("");
            }
            let uri = uri.join(&location.package_uri)?;
            // Some packages have no lib directory; the package URI is a lexical location.
            ensure!(
                uri.query().is_none()
                    && uri.fragment().is_none()
                    && uri.to_file_path().is_ok_and(|lib| lib.starts_with(&path)),
                "package URI escapes its root"
            );
        }
        let dir = path.canonicalize()?;

        let is_root = name == root.name;
        let dependency_manifest;
        let spec = if is_root {
            ensure!(
                dir == project.canonicalize()?,
                "wrong project package location"
            );
            &root
        } else {
            dependency_manifest = manifest(&dir)?;
            ensure!(
                dependency_manifest.name == name
                    && dependency_manifest
                        .version
                        .as_deref()
                        .is_none_or(|version| version == package.version),
                "package {name} does not match its graph entry"
            );
            &dependency_manifest
        };

        let edges = std::iter::once((&package.dependencies, &spec.dependencies))
            .chain(is_root.then_some((&package.dev_dependencies, &spec.dev_dependencies)));
        for (edges, declared) in edges {
            ensure!(
                matches_edges(edges, declared),
                "package {name} dependencies do not match"
            );
            for edge in edges {
                let (base, dep) = root
                    .dependency_overrides
                    .get(edge)
                    .map_or((dir.as_path(), &declared[edge]), |dep| (project, dep));
                if let Some(path) = dep.get("path") {
                    let path = path.as_str().context("invalid path dependency")?;
                    let expected = base.join(path).canonicalize()?;
                    match expected_paths.entry(edge.as_str()) {
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            entry.insert(expected);
                        }
                        std::collections::hash_map::Entry::Occupied(entry) => {
                            ensure!(
                                entry.get() == &expected,
                                "conflicting paths for package {edge}"
                            );
                        }
                    }
                }
                pending.push(edge.as_str());
            }
        }
        reachable.insert(name.to_owned(), dir);
    }
    for (name, path) in expected_paths {
        ensure!(
            reachable.get(name) == Some(&path),
            "wrong package location for {name}"
        );
    }
    Ok(TestPackages {
        roots: reachable,
        graph,
        graph_digest: Sha256::digest(graph_bytes).into(),
        config_digest: Sha256::digest(config_bytes).into(),
    })
}

pub(crate) fn serialize_graph(root: &Pubspec, resolution: &Resolution) -> Result<String> {
    let mut graph_packages = Vec::with_capacity(resolution.packages.len() + 1);

    for package in resolution.packages.values() {
        graph_packages.push(GraphPackage {
            name: package.name.clone(),
            version: package.version.to_string(),
            dependencies: package.pubspec.dependencies.keys().cloned().collect(),
            dev_dependencies: Vec::new(),
        });
    }

    let dev_deps: Vec<String> = root.dev_dependencies.keys().cloned().collect();
    graph_packages.push(GraphPackage {
        name: root.name.clone(),
        version: root
            .version
            .as_ref()
            .map(|v| v.to_string())
            .unwrap_or_default(),
        dependencies: root.dependencies.keys().cloned().collect(),
        dev_dependencies: dev_deps,
    });

    let graph = PackageGraph {
        roots: vec![root.name.clone()],
        packages: graph_packages,
        config_version: 1,
    };

    Ok(serde_json::to_string_pretty(&graph)? + "\n")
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

    fn fake_sdk(root: &Path) -> Sdk {
        let sdk_dir = root.join(".fake_sdk");
        std::fs::create_dir_all(sdk_dir.join("bin/cache/dart-sdk")).unwrap();
        std::fs::write(sdk_dir.join("bin/cache/dart-sdk/version"), "3.14.2\n").unwrap();
        std::fs::write(
            sdk_dir.join("bin/cache/flutter.version.json"),
            r#"{"frameworkVersion":"3.50.2"}"#,
        )
        .unwrap();
        Sdk::from_flutter_root(&sdk_dir).unwrap()
    }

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
        let sdk = fake_sdk(dir.path());
        let packages = entries(&root, &resolution, &cache).unwrap();
        write_entries(dir.path(), &root, &resolution, &sdk, &packages).unwrap();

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

        let graph = read(&dir.path().join(".dart_tool/package_graph.json")).unwrap();
        assert_eq!(graph["configVersion"], 1);
        assert_eq!(graph["roots"], serde_json::json!(["app"]));
        let graph_names: Vec<&str> = graph["packages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert!(graph_names.contains(&"demo"));
        assert!(graph_names.contains(&"app"));

        let version = std::fs::read_to_string(dir.path().join(".dart_tool/version")).unwrap();
        assert_eq!(version.trim(), "3.50.2");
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
        write_package_config(dir.path(), &packages).unwrap();
        let path = dir.path().join(".dart_tool/package_config.json");

        // Mark the timestamp so a rewrite is observable.
        let mut value = read(&path).unwrap();
        value["generated"] = serde_json::json!("1970-01-01T00:00:00Z");
        std::fs::write(&path, serde_json::to_string_pretty(&value).unwrap() + "\n").unwrap();

        write_package_config(dir.path(), &packages).unwrap();
        assert_eq!(
            read(&path).unwrap()["generated"],
            "1970-01-01T00:00:00Z",
            "a flux-written config with an identical list must not be rewritten"
        );

        let mut changed = packages.clone();
        changed[0].language_version = "3.5".into();
        write_package_config(dir.path(), &changed).unwrap();
        assert_eq!(read(&path).unwrap()["generator"], "flux");

        // A config another tool wrote is never adopted, even with the same list.
        let mut value = read(&path).unwrap();
        value["generator"] = serde_json::json!("pub");
        std::fs::write(&path, serde_json::to_string_pretty(&value).unwrap() + "\n").unwrap();
        write_package_config(dir.path(), &changed).unwrap();
        assert_eq!(
            read(&path).unwrap()["generator"],
            "flux",
            "a pub-written config must be replaced"
        );
    }

    fn write_graph_project(root: &Path, app_spec: &str) -> PathBuf {
        let app = root.join("app");
        let dep = root.join("dep");
        std::fs::create_dir_all(app.join(".dart_tool")).unwrap();
        std::fs::create_dir_all(&dep).unwrap();
        std::fs::write(app.join("pubspec.yaml"), app_spec).unwrap();
        std::fs::write(
            dep.join("pubspec.yaml"),
            "name: dep\nversion: 1.0.0\nenvironment:\n  sdk: ^3.0.0\n",
        )
        .unwrap();
        let locations = [
            ("dep", file_uri(&dep).unwrap()),
            ("app", ROOT_URI.into()),
        ]
        .map(|(name, root_uri)| {
            serde_json::json!({"name":name, "rootUri":root_uri, "packageUri":"lib/", "languageVersion":"3.4"})
        });
        std::fs::write(
            app.join(".dart_tool/package_config.json"),
            serde_json::json!({"configVersion":2, "packages":locations}).to_string(),
        )
        .unwrap();
        std::fs::write(
            app.join(".dart_tool/package_graph.json"),
            serde_json::json!({
                "roots":["app"], "configVersion":1,
                "packages":[
                    {"name":"dep", "version":"1.0.0", "dependencies":[]},
                    {"name":"app", "version":"1.0.0", "dependencies":["dep"]}
                ]
            })
            .to_string(),
        )
        .unwrap();
        app
    }

    #[test]
    fn admits_explicitly_null_dependency_sections() {
        let dir = tempfile::tempdir().unwrap();
        let app = write_graph_project(
            dir.path(),
            "name: app\nversion: 1.0.0\nenvironment:\n  sdk: ^3.0.0\ndependencies:\n  dep: {path: ../dep}\ndev_dependencies:\ndependency_overrides:\n",
        );
        std::fs::write(
            dir.path().join("app/pubspec_overrides.yaml"),
            "dependency_overrides: null\n",
        )
        .unwrap();
        test_package_roots(&app)
            .context("admitting a graph with null dependency sections")
            .unwrap();
    }

    #[test]
    fn rejects_invalid_reachable_package_names() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        std::fs::create_dir_all(app.join(".dart_tool")).unwrap();
        std::fs::create_dir_all(dir.path().join("evil")).unwrap();
        std::fs::write(
            app.join("pubspec.yaml"),
            "name: app\nversion: 1.0.0\nenvironment:\n  sdk: ^3.0.0\ndependencies:\n  ../evil: {path: ../evil}\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("evil/pubspec.yaml"),
            "name: ../evil\nversion: 1.0.0\nenvironment:\n  sdk: ^3.0.0\n",
        )
        .unwrap();
        let locations = [
            ("../evil", file_uri(&dir.path().join("evil")).unwrap()),
            ("app", ROOT_URI.into()),
        ]
        .map(|(name, root_uri)| {
            serde_json::json!({"name":name, "rootUri":root_uri, "packageUri":"lib/", "languageVersion":"3.4"})
        });
        std::fs::write(
            app.join(".dart_tool/package_config.json"),
            serde_json::json!({"configVersion":2, "packages":locations}).to_string(),
        )
        .unwrap();
        std::fs::write(
            app.join(".dart_tool/package_graph.json"),
            serde_json::json!({
                "roots":["app"], "configVersion":1,
                "packages":[
                    {"name":"../evil", "version":"1.0.0", "dependencies":[]},
                    {"name":"app", "version":"1.0.0", "dependencies":["../evil"]}
                ]
            })
            .to_string(),
        )
        .unwrap();
        let error = match test_package_roots(&app) {
            Ok(_) => panic!("a traversal-shaped package name was admitted"),
            Err(error) => error,
        };
        assert!(
            format!("{error:#}").contains("invalid package name"),
            "{error:#}"
        );
    }
}
