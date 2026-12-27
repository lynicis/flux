mod compiler;
mod probe;
mod process;
mod websocket;
mod worker;

use crate::{package_config, pubspec::Pubspec, scripts::ScriptExit};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::TempDir;

pub(super) struct Direct {
    sdk: SdkArtifacts,
    root: PathBuf,
    suite: PathBuf,
    packages: PathBuf,
    app: String,
}

pub(super) fn admit<'a>(
    root: &Path,
    launcher: &Path,
    mut args: impl Iterator<Item = &'a OsStr>,
    closure: &BTreeMap<String, PathBuf>,
) -> Result<Direct> {
    let arg = args
        .next()
        .context("direct execution requires one explicit Test Suite")?;
    let path = Path::new(arg);
    ensure!(
        args.next().is_none()
            && path.starts_with("test")
            && path
                .components()
                .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
            && path
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.ends_with("_test.dart")),
        "direct execution supports one explicit Test Suite under test/ with no Flutter options"
    );
    let root = root.canonicalize()?;
    let requested = root.join(path);
    let suite = requested
        .canonicalize()
        .context("Test Suite is unavailable")?;
    ensure!(
        suite == requested && suite.is_file() && suite.to_str().is_some(),
        "Test Suite location is unsupported"
    );
    ensure!(
        suite
            .ancestors()
            .skip(1)
            .take_while(|path| path.starts_with(&root))
            .all(|dir| {
                !dir.join("flutter_test_config.dart").exists()
                    && !dir.join("dart_test.yaml").exists()
            }),
        "Test Suite configuration requires Flutter"
    );
    let source = fs::read_to_string(&suite).context("reading Test Suite metadata")?;
    ensure!(
        !has_leading_annotation(&source),
        "Test Suite library annotations require Flutter"
    );
    for package in closure.values() {
        let manifest: serde_norway::Value =
            serde_norway::from_slice(&fs::read(package.join("pubspec.yaml"))?)?;
        let flutter = &manifest["flutter"];
        ensure!(
            ["assets", "fonts", "shaders"]
                .into_iter()
                .all(|key| flutter[key].is_null()
                    || flutter[key].as_sequence().is_some_and(Vec::is_empty))
                && ["generate", "uses-material-design"]
                    .into_iter()
                    .all(|key| flutter[key].is_null() || flutter[key].as_bool() == Some(false))
                && flutter["default-flavor"].is_null()
                && flutter["plugin"].is_null()
                && !package.join("hook/build.dart").exists(),
            "asset, generation, flavor, plugin or build hook requirements need Flutter"
        );
    }
    let sdk = SdkArtifacts::discover(launcher)?;
    let flutter_test = sdk
        .root
        .join("packages/flutter_test")
        .canonicalize()
        .context("SDK flutter_test is unavailable")?;
    ensure!(
        closure.get("flutter_test") == Some(&flutter_test),
        "flutter_test does not resolve to the selected SDK"
    );
    let app = Pubspec::load(&root.join("pubspec.yaml"))?.0.name;
    let packages = root.join(".dart_tool/package_config.json");
    Ok(Direct {
        sdk,
        root,
        suite,
        packages,
        app,
    })
}

fn has_leading_annotation(source: &str) -> bool {
    // package:test reads suite metadata from the first directive, before loading main.
    let mut source = source.strip_prefix('\u{feff}').unwrap_or(source);
    if source.starts_with("#!") {
        source = &source[source.find(['\r', '\n']).unwrap_or(source.len())..];
    }
    loop {
        source = source.trim_start();
        if source.starts_with("//") {
            source = &source[source.find(['\r', '\n']).unwrap_or(source.len())..];
        } else if let Some(rest) = source.strip_prefix("/*") {
            source = rest;
            let mut depth = 1;
            while depth != 0 {
                let Some(delimiter) = source
                    .as_bytes()
                    .windows(2)
                    .position(|pair| matches!(pair, b"/*" | b"*/"))
                else {
                    return false;
                };
                if source.as_bytes()[delimiter] == b'/' {
                    depth += 1;
                } else {
                    depth -= 1;
                }
                source = &source[delimiter + 2..];
            }
        } else {
            return source.starts_with('@');
        }
    }
}

impl Direct {
    fn state(&self) -> PathBuf {
        self.root.join(".dart_tool/flux_test")
    }

    fn workspace(&self) -> Result<TempDir> {
        let tmp = self.state().join("tmp");
        fs::create_dir_all(&tmp)?;
        tempfile::Builder::new()
            .prefix("run-")
            .tempdir_in(tmp)
            .context("creating private Flutter test workspace")
    }

    pub(super) fn execute(self, verbose: bool) -> Result<()> {
        let start = Instant::now();
        if verbose {
            eprintln!("flux: direct Flutter execution (stateless)");
        }
        let workspace = self.workspace()?;
        let imports = format!(
            "import 'package:flutter_test/flutter_test.dart';\nimport {} as suite;",
            dart_string(&package_config::file_uri(&self.suite)?)?
        );
        let body = "Future<void> runSuite() async {\n  goldenFileComparator = LocalFileComparator(Uri.file(Platform.environment['FLUX_TEST_SUITE']!));\n  autoUpdateGoldenFiles = false;\n  await Future(suite.main);\n}";
        write_bootstrap(workspace.path(), &self.packages, &imports, body)?;
        let bundle = Bundle::create(workspace.path(), &self.sdk)?;
        let kernel = compiler::compile(
            &self.sdk,
            &self.root,
            workspace.path(),
            &self.packages,
            start + Duration::from_secs(120),
            false,
        );
        process::check(None)?;
        let kernel = kernel?;
        let suite = self.suite.strip_prefix(&self.root)?;
        // The real launch is the point of no return: this function cannot delegate.
        let results = worker::Worker {
            sdk: &self.sdk,
            cwd: &self.root,
            bundle: &bundle,
            kernel: &kernel,
            packages: &self.packages,
            suite: &self.suite,
            app: &self.app,
        }
        .run(None);
        process::check(None)?;
        let results = results.with_context(|| {
            format!(
                "running {} directly; to use Flutter, start a new `flux test --flutter` invocation",
                suite.display()
            )
        })?;
        println!(
            "{}: {} passed, {} failed, {} skipped ({:.2}s)",
            suite.display(),
            results.passed,
            results.failed,
            results.skipped,
            start.elapsed().as_secs_f64()
        );
        if results.failed != 0 || results.passed + results.skipped == 0 {
            return Err(ScriptExit(1).into());
        }
        Ok(())
    }
}

struct SdkArtifacts {
    root: PathBuf,
    dart: PathBuf,
    runtime: PathBuf,
    snapshot: PathBuf,
    patched: PathBuf,
    tester: PathBuf,
    icu: PathBuf,
    versions: [PathBuf; 2],
    defines: Vec<String>,
}

impl SdkArtifacts {
    fn discover(launcher: &Path) -> Result<Self> {
        let launcher = launcher
            .canonicalize()
            .context("resolving Flutter SDK launcher")?;
        let bin = launcher
            .parent()
            .filter(|parent| parent.file_name() == Some(OsStr::new("bin")))
            .context("Flutter launcher does not identify an SDK root")?;
        let name = if cfg!(windows) {
            "flutter.bat"
        } else {
            "flutter"
        };
        ensure!(
            launcher.file_name() == Some(OsStr::new(name)),
            "Flutter launcher does not identify an SDK root"
        );
        let root = bin
            .parent()
            .context("Flutter SDK root is unavailable")?
            .to_path_buf();
        let host = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", "x86_64" | "aarch64") => "darwin-x64",
            ("linux", "x86_64") => "linux-x64",
            ("linux", "aarch64") => "linux-arm64",
            ("linux", "riscv64") => "linux-riscv64",
            ("windows", "x86_64") => "windows-x64",
            ("windows", "aarch64") => "windows-arm64",
            _ => anyhow::bail!("unsupported Flutter tester host"),
        };
        let cache = root.join("bin/cache");
        let dart_bin = cache.join("dart-sdk/bin");
        let engine = cache.join("artifacts/engine");
        let platform = engine.join(host);
        let suffix = std::env::consts::EXE_SUFFIX;
        let versions = [
            cache.join("flutter.version.json"),
            cache.join("dart-sdk/version"),
        ];
        let version: serde_json::Value = serde_json::from_slice(
            &fs::read(&versions[0]).context("Flutter SDK identity is unavailable")?,
        )?;
        let defines = [
            ("FLUTTER_VERSION", "frameworkVersion"),
            ("FLUTTER_CHANNEL", "channel"),
            ("FLUTTER_GIT_URL", "repositoryUrl"),
            ("FLUTTER_FRAMEWORK_REVISION", "frameworkRevision"),
            ("FLUTTER_ENGINE_REVISION", "engineRevision"),
            ("FLUTTER_DART_VERSION", "dartSdkVersion"),
        ]
        .into_iter()
        .map(|(define, field)| {
            let value = version[field]
                .as_str()
                .with_context(|| format!("invalid Flutter SDK identity: {field}"))?;
            let value = if field.ends_with("Revision") {
                value.get(..10).unwrap_or(value)
            } else {
                value
            };
            Ok(format!("-D{define}={value}"))
        })
        .collect::<Result<_>>()?;
        Ok(Self {
            root,
            dart: dart_bin.join(format!("dart{suffix}")),
            runtime: dart_bin.join(format!("dartaotruntime{suffix}")),
            snapshot: dart_bin.join("snapshots/frontend_server_aot.dart.snapshot"),
            patched: engine.join("common/flutter_patched_sdk"),
            tester: platform.join(format!("flutter_tester{suffix}")),
            icu: platform.join("icudtl.dat"),
            versions,
            defines,
        })
    }
}

struct Bundle {
    assets: PathBuf,
    font_config: PathBuf,
}

impl Bundle {
    fn create(dir: &Path, sdk: &SdkArtifacts) -> Result<Self> {
        let assets = dir.join("bundle");
        fs::create_dir(&assets)?;
        // StandardMessageCodec map tag, then zero entries.
        fs::write(assets.join("AssetManifest.bin"), [13, 0])?;
        fs::write(assets.join("FontManifest.json"), b"[]")?;
        let font_config = dir.join("fonts.conf");
        let font_dir = sdk.root.join("bin/cache/artifacts");
        let font_dir = font_dir
            .to_str()
            .context("non-UTF-8 SDK path")?
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        fs::write(
            &font_config,
            format!(
                "<fontconfig><dir>{font_dir}</dir><cachedir>/var/cache/fontconfig</cachedir></fontconfig>\n"
            ),
        )?;
        Ok(Self {
            assets,
            font_config,
        })
    }
}

fn write_bootstrap(dir: &Path, config: &Path, imports: &str, body: &str) -> Result<()> {
    let source = include_str!("bootstrap.dart")
        .replace("// FLUX_IMPORTS", imports)
        .replace(
            "FLUX_PACKAGE_CONFIG",
            &dart_string(&package_config::file_uri(config)?)?,
        );
    fs::write(dir.join("bootstrap.dart"), format!("{source}\n{body}\n"))?;
    Ok(())
}

fn dart_string(value: &str) -> Result<String> {
    Ok(serde_json::to_string(value)?.replace('$', "\\$"))
}
