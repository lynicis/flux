use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[path = "fixtures/flutter_runner/live.rs"]
mod live;

struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let dart_sdk = root.join("sdk/bin/cache/dart-sdk");
        fs::create_dir_all(root.join("sdk/packages")).unwrap();
        fs::create_dir_all(&dart_sdk).unwrap();
        fs::write(dart_sdk.join("version"), "3.14.2\n").unwrap();
        fs::write(
            root.join("sdk/bin/cache/flutter.version.json"),
            r#"{"frameworkVersion":"3.50.2"}"#,
        )
        .unwrap();
        for (dir, pubspec) in [
            (
                "app",
                "name: app\nversion: 1.0.0\nenvironment:\n  sdk: ^3.0.0\ndependencies:\n  base: {path: ../base}\ndev_dependencies:\n  helper: {path: ../helper}\n",
            ),
            (
                "base",
                "name: base\nversion: 1.0.0\nenvironment:\n  sdk: ^3.0.0\n",
            ),
            (
                "helper",
                "name: helper\nversion: 1.0.0\nenvironment:\n  sdk: ^3.0.0\ndependencies:\n  assets_and_hook: {path: ../assets_and_hook}\ndev_dependencies:\n  dev_only: {path: ../dev_only}\n",
            ),
            (
                "assets_and_hook",
                "name: assets_and_hook\nversion: 1.0.0\nenvironment:\n  sdk: ^3.0.0\nflutter:\n  assets: [assets/greeting.txt]\n",
            ),
            (
                "dev_only",
                "name: dev_only\nversion: 1.0.0\nenvironment:\n  sdk: ^3.0.0\nflutter:\n  assets: [assets/greeting.txt]\n",
            ),
        ] {
            let package = root.join(dir);
            fs::create_dir_all(&package).unwrap();
            fs::write(package.join("pubspec.yaml"), pubspec).unwrap();
        }
        for (package, contents, hook) in [
            (
                "assets_and_hook",
                "hello from a package asset\n",
                include_str!("fixtures/flutter_package_graph/assets_and_hook/hook/build.dart"),
            ),
            (
                "dev_only",
                "unexpected transitive dev asset\n",
                "void main() => throw StateError('transitive dev hook was launched');\n",
            ),
        ] {
            fs::create_dir_all(root.join(package).join("assets")).unwrap();
            fs::create_dir_all(root.join(package).join("hook")).unwrap();
            fs::write(root.join(package).join("assets/greeting.txt"), contents).unwrap();
            fs::write(root.join(package).join("hook/build.dart"), hook).unwrap();
        }
        Self { dir }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn app(&self) -> PathBuf {
        self.root().join("app").canonicalize().unwrap()
    }

    fn flux_get(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command
            .arg("-C")
            .arg(self.app())
            .env("XDG_CACHE_HOME", self.root().join("flux-cache"))
            .arg("get");
        command
    }

    fn get(&self, args: &[&str]) -> String {
        succeeds(
            self.flux_get()
                .env("FLUTTER_ROOT", self.root().join("sdk"))
                .env("PUB_CACHE", self.root().join("pub-cache"))
                .args(args),
        )
    }

    fn graph_path(&self) -> PathBuf {
        self.root().join("app/.dart_tool/package_graph.json")
    }

    fn warm_entry_path(&self) -> PathBuf {
        let mut entries = fs::read_dir(self.root().join("flux-cache/flux/warm")).unwrap();
        let entry = entries.next().unwrap().unwrap().path();
        assert!(entries.next().is_none());
        entry
    }

    fn legacy_warm_key(&self) -> String {
        let app = self.app();
        let pub_cache = self.root().join("pub-cache");
        let sdk = self.root().join("sdk");
        let manifest = fs::read(self.root().join("app/pubspec.yaml")).unwrap();
        let lock = fs::read(self.root().join("app/pubspec.lock")).unwrap();
        flux::cache::sha256_hex(
            &[
                b"flux-warm-1",
                app.as_os_str().as_encoded_bytes(),
                env!("CARGO_PKG_VERSION").as_bytes(),
                pub_cache.as_os_str().as_encoded_bytes(),
                b"3.14.2",
                sdk.as_os_str().as_encoded_bytes(),
                b"3.50.2",
                &manifest,
                &lock,
            ]
            .join(&0),
        )
    }
}

fn succeeds(command: &mut Command) -> String {
    let Output {
        status,
        stdout,
        stderr,
    } = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&stdout);
    assert!(
        status.success(),
        "{command:?} returned {status}\n{stdout}\n{}",
        String::from_utf8_lossy(&stderr)
    );
    stdout.into_owned()
}

#[test]
fn get_writes_the_same_root_dev_graph_when_fresh_locked_and_offline() {
    let project = Project::new();
    let graph_path = project.graph_path();
    let expected = json!({
        "configVersion": 1,
        "roots": ["app"],
        "packages": [
            {"name": "app", "version": "1.0.0", "dependencies": ["base"], "devDependencies": ["helper"]},
            {"name": "assets_and_hook", "version": "1.0.0", "dependencies": []},
            {"name": "base", "version": "1.0.0", "dependencies": []},
            {"name": "helper", "version": "1.0.0", "dependencies": ["assets_and_hook"]}
        ]
    });

    let fresh_output = project.get(&[]);
    let fresh = fs::read(&graph_path).unwrap();
    assert!(
        fresh_output.contains("Resolving dependencies..."),
        "{fresh_output}"
    );
    let mut actual: Value = serde_json::from_slice(&fresh).unwrap();
    actual["packages"]
        .as_array_mut()
        .unwrap()
        .sort_unstable_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    assert_eq!(actual, expected);
    for args in [&["--verbose"][..], &["--verbose", "--offline"][..]] {
        fs::remove_file(&graph_path).unwrap();
        let output = project.get(args);
        assert!(!output.contains("Resolving dependencies..."), "{output}");
        assert_eq!(fs::read(&graph_path).unwrap(), fresh, "{args:?}");
    }
}

#[test]
fn warm_get_restores_a_deleted_or_stale_project_graph() {
    let project = Project::new();
    project.get(&[]);
    let graph_path = project.graph_path();
    let fresh = fs::read(&graph_path).unwrap();
    let cache_path = project.warm_entry_path();
    let mut entry: Value = serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
    entry["untouched_on_hit"] = json!(true);
    let hit = serde_json::to_vec(&entry).unwrap();
    fs::write(&cache_path, &hit).unwrap();

    fs::remove_file(&graph_path).unwrap();
    project.get(&[]);
    assert_eq!(fs::read(&graph_path).unwrap(), fresh);

    fs::write(&graph_path, r#"{"roots":["old_project"]}"#).unwrap();
    project.get(&["--offline"]);
    assert_eq!(fs::read(&graph_path).unwrap(), fresh);
    assert_eq!(fs::read(&cache_path).unwrap(), hit);
}

#[test]
fn get_rebuilds_missing_invalid_and_legacy_warm_graphs_without_solving() {
    let project = Project::new();
    project.get(&[]);
    let graph_path = project.graph_path();
    let fresh = fs::read_to_string(&graph_path).unwrap();
    let cache_path = project.warm_entry_path();
    let current: Value = serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
    let legacy_key = project.legacy_warm_key();
    let mut wrong_edges: Value = serde_json::from_str(&fresh).unwrap();
    let app = wrong_edges["packages"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|pkg| pkg["name"] == "app")
        .unwrap();
    app["devDependencies"] = json!(["base"]);

    for (case, graph) in [
        ("missing", None),
        ("not JSON", Some("not a graph".into())),
        (
            "incomplete",
            Some(r#"{"configVersion":1,"roots":["app"],"packages":[]}"#.into()),
        ),
        ("wrong edges", Some(wrong_edges.to_string())),
        (
            "legacy",
            Some(fresh.replace("devDependencies", "dev_dependencies")),
        ),
    ] {
        let mut cached = current.clone();
        if let Some(graph) = graph {
            assert_ne!(graph, fresh, "fixture must corrupt the graph: {case}");
            cached["package_graph"] = json!(graph);
        } else {
            cached.as_object_mut().unwrap().remove("package_graph");
        }
        if case == "legacy" {
            cached["key"] = json!(legacy_key);
        }
        fs::write(&cache_path, serde_json::to_vec(&cached).unwrap()).unwrap();
        fs::remove_file(&graph_path).unwrap();

        let status = if case == "legacy" {
            project.get(&[])
        } else {
            project.get(&["--offline"])
        };
        assert!(!status.contains("Resolving dependencies..."), "{status}");
        assert_eq!(
            fs::read_to_string(&graph_path)
                .unwrap_or_else(|error| panic!("{case}: graph was not restored: {error}")),
            fresh,
            "{case}"
        );
        let rebuilt: Value = serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
        assert_eq!(rebuilt["package_graph"], fresh, "{case}");
    }
}

#[test]
fn offline_get_rebuilds_a_warm_entry_missing_a_package_config_row() {
    let project = Project::new();
    project.get(&[]);
    let config_path = project.app().join(".dart_tool/package_config.json");

    let cache_path = project.warm_entry_path();
    let mut cached: Value = serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
    let packages = cached["packages"].as_array_mut().unwrap();
    let row = packages
        .iter()
        .position(|package| package["name"] == "assets_and_hook")
        .unwrap();
    packages.remove(row);
    fs::write(&cache_path, serde_json::to_vec(&cached).unwrap()).unwrap();
    fs::remove_file(&config_path).unwrap();

    project.get(&["--offline"]);

    let restored: Value = serde_json::from_slice(&fs::read(config_path).unwrap()).unwrap();
    assert!(
        restored["packages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|package| package["name"] == "assets_and_hook"),
        "the repaired package config omitted the reachable package"
    );
}

#[test]
#[ignore = "requires FLUTTER_ROOT and a pub cache with flutter_test, hooks and code_assets dependencies"]
fn flux_test_loads_the_asset_and_native_hook_with_sdk_and_warm_metadata() {
    let project = Project::new();
    let sdk = PathBuf::from(std::env::var_os("FLUTTER_ROOT").expect("set FLUTTER_ROOT"));
    let flutter = sdk.join(if cfg!(windows) {
        "bin/flutter.bat"
    } else {
        "bin/flutter"
    });
    let app = project.app();
    let package = project.root().join("assets_and_hook");
    let protocol = live::dependencies(&sdk, &["meta", "stack_trace"]);
    let native = live::dependencies(&sdk, &["hooks", "code_assets"]);
    for (manifest, extra) in [
        (
            app.join("pubspec.yaml"),
            format!("  flutter_test: {{sdk: flutter}}\n{protocol}"),
        ),
        (
            package.join("pubspec.yaml"),
            format!("dependencies:\n{native}"),
        ),
    ] {
        fs::OpenOptions::new()
            .append(true)
            .open(manifest)
            .unwrap()
            .write_all(extra.as_bytes())
            .unwrap();
    }
    fs::create_dir(app.join("test")).unwrap();
    fs::write(
        app.join("test/graph_test.dart"),
        include_str!("fixtures/flutter_package_graph/test/graph_test.dart"),
    )
    .unwrap();
    let native_source = package.join("native.rs");
    fs::write(
        &native_source,
        "#[unsafe(no_mangle)]\npub extern \"C\" fn graph_greeting() -> i32 { 42 }\n",
    )
    .unwrap();
    let mut rustc = Command::new("rustc");
    rustc
        .args(["--edition", "2024", "--crate-type", "cdylib"])
        .arg(native_source)
        .arg("-o")
        .arg(package.join(format!("native{}", std::env::consts::DLL_SUFFIX)));
    if cfg!(target_os = "macos") {
        // The installer rewrites the dylib ID to its final absolute generation path.
        rustc.arg("-Clink-arg=-Wl,-headerpad_max_install_names");
    }
    succeeds(&mut rustc);

    let run = |args: &[&str]| {
        succeeds(
            Command::new(env!("CARGO_BIN_EXE_flux"))
                .arg("-C")
                .arg(&app)
                .env("FLUTTER_ROOT", &sdk)
                .arg("test")
                .args(args)
                .args(["--reporter", "expanded", "test/graph_test.dart"]),
        )
    };

    // Start from genuine SDK output, with no Flux repair or earlier Test Suite run.
    succeeds(
        Command::new(&flutter)
            .current_dir(&app)
            .args(["pub", "get", "--offline"]),
    );
    let graph = project.graph_path();
    let config = app.join(".dart_tool/package_config.json");
    let sdk_graph = fs::read(&graph).unwrap();
    let sdk_config = fs::read(&config).unwrap();
    let results = run(&["--flutter", "--no-pub"]);
    assert!(results.contains("All tests passed!"), "{results}");
    assert_eq!(fs::read(&graph).unwrap(), sdk_graph);
    assert_eq!(fs::read(&config).unwrap(), sdk_config);

    // Do not let a prior delegated run's built assets or hooks mask a missed dependency.
    succeeds(
        Command::new(env!("CARGO_BIN_EXE_flux"))
            .arg("-C")
            .arg(&app)
            .arg("clean"),
    );
    let installed = succeeds(project.flux_get().arg("--offline"));
    assert!(
        !installed.contains("Resolving dependencies..."),
        "{installed}"
    );

    let installed = fs::read(&graph).unwrap();
    fs::remove_file(&graph).unwrap();
    succeeds(&mut project.flux_get());
    assert_eq!(fs::read(&graph).unwrap(), installed);
    let restored = fs::read(&config).unwrap();
    let fallback = run(&["--test-randomize-ordering-seed=42"]);
    assert!(fallback.contains("All tests passed!"), "{fallback}");
    assert_eq!(fs::read(&graph).unwrap(), installed);
    assert_eq!(fs::read(&config).unwrap(), restored);
    succeeds(
        Command::new(env!("CARGO_BIN_EXE_flux"))
            .arg("-C")
            .arg(&app)
            .arg("clean"),
    );
    succeeds(project.flux_get().arg("--offline"));
    let restored = fs::read(&config).unwrap();
    let results = run(&[]);
    let expected = if option_env!("FLUX_DEV_FLUTTER_RUNNER") == Some("1") {
        "3 passed, 0 failed, 0 skipped"
    } else {
        "All tests passed!"
    };
    assert!(results.contains(expected), "{results}");
    assert_eq!(fs::read(&graph).unwrap(), installed);
    assert_eq!(fs::read(&config).unwrap(), restored);
}
