mod bundle;
mod compiler;
pub(in crate::flutter_test) mod daemon;
mod hooks;
mod isolation;
mod kernel_cache;
mod plugins;
mod probe;
pub(in crate::flutter_test) mod process;
mod reporter;
mod scheduler;
mod source_paths;
mod websocket;
mod worker;

use super::{evidence, launch::Gate};
use crate::{package_config, scripts::ScriptExit};
use anyhow::{Context, Result, ensure};
use bundle::Bundle;
pub(super) use bundle::Unsupported as UnsupportedBundle;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[derive(Debug)]
pub(super) struct EmptySelection(&'static str);

#[derive(Debug)]
pub(super) struct InvalidBundleInput(&'static str);

impl std::fmt::Display for InvalidBundleInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for InvalidBundleInput {}

impl std::fmt::Display for EmptySelection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for EmptySelection {}

pub(super) struct Direct {
    sdk: SdkArtifacts,
    root: PathBuf,
    suites: Vec<Suite>,
    packages: PathBuf,
    app: String,
    request: Request,
    project_packages: package_config::TestPackages,
}

#[derive(Clone, Deserialize, Serialize)]
struct Suite {
    path: PathBuf,
    config: Option<PathBuf>,
}

#[derive(Default)]
struct Request {
    update_goldens: bool,
    flavor: Option<String>,
    defines: Vec<String>,
    regex_names: Vec<String>,
    plain_names: Vec<String>,
    expanded: bool,
    workers: Option<usize>,
}

impl Request {
    fn validate_names(&self, sdk: &SdkArtifacts) -> Result<()> {
        if self.regex_names.is_empty() {
            return Ok(());
        }
        // Use the SDK's RegExp grammar without loading any project code.
        let workspace = tempfile::tempdir().context("creating name filter validation workspace")?;
        let script = workspace.path().join("validate_names.dart");
        fs::write(
            &script,
            r#"
import 'dart:convert';
import 'dart:io';

void main(List<String> patterns) {
  for (final pattern in patterns) {
    try {
      RegExp(pattern);
    } on FormatException catch (error) {
      stderr.writeln("Couldn't parse --name ${jsonEncode(pattern)}: ${error.message}");
      exitCode = 64;
      return;
    }
  }
}
"#,
        )?;
        let mut child = process::Process::spawn(
            Command::new(&sdk.dart)
                .current_dir(workspace.path())
                .arg("--disable-dart-dev")
                .arg(script)
                .args(&self.regex_names)
                .stdin(Stdio::null()),
        )?;
        let status = child.wait(Instant::now() + Duration::from_secs(10))?;
        if status.code() == Some(64) {
            return Err(ScriptExit(64).into());
        }
        ensure!(
            status.success(),
            "Dart name filter validation exited with {status}"
        );
        Ok(())
    }

    fn filters(&self) -> Result<Option<String>> {
        if self.regex_names.is_empty() && self.plain_names.is_empty() {
            Ok(None)
        } else {
            Ok(Some(serde_json::to_string(&(
                &self.regex_names,
                &self.plain_names,
            ))?))
        }
    }

    fn parse<'a>(mut args: impl Iterator<Item = &'a OsStr>) -> Result<(Self, Vec<&'a str>)> {
        let mut request = Self::default();
        let mut targets = Vec::new();
        let mut positional = false;
        while let Some(raw) = args.next() {
            let arg = raw.to_str().context("non-UTF-8 Flutter argument")?;
            if positional || !arg.starts_with('-') {
                targets.push(arg);
                continue;
            }
            if arg == "--" {
                positional = true;
                continue;
            }
            if arg == "--update-goldens" {
                request.update_goldens = true;
                continue;
            }
            let (name, inline) = match arg.as_bytes() {
                [b'-', b'n' | b'r' | b'j', _, ..] => {
                    let (name, value) = arg.split_at(2);
                    (name, Some(value.strip_prefix('=').unwrap_or(value)))
                }
                _ => arg
                    .split_once('=')
                    .map_or((arg, None), |(name, value)| (name, Some(value))),
            };
            let mut value = || {
                inline
                    .or_else(|| args.next().and_then(OsStr::to_str))
                    .context("missing Flutter option value")
            };
            match name {
                "--dart-define" => {
                    let define = value()?;
                    if !define.is_empty() {
                        validate_define(define)?;
                        request.defines.push(format!("-D{define}"));
                    }
                }
                "--flavor" => request.flavor = Some(value()?.into()),
                "-n" | "--name" => request.regex_names.push(value()?.into()),
                "--plain-name" => request.plain_names.push(value()?.into()),
                "-j" | "--concurrency" => {
                    let workers = value()?.parse::<usize>().context("invalid worker limit")?;
                    ensure!(workers > 0, "worker limit must be positive");
                    request.workers = Some(workers);
                }
                "-r" | "--reporter" => {
                    request.expanded = match value()? {
                        "compact" => false,
                        "expanded" => true,
                        _ => anyhow::bail!("requested reporter requires Flutter"),
                    }
                }
                _ => anyhow::bail!("requested Flutter option requires Flutter"),
            }
        }
        Ok((request, targets))
    }
}

fn validate_define(define: &str) -> Result<()> {
    let (key, _) = define
        .split_once('=')
        .context("expected a KEY=VALUE Dart define")?;
    ensure!(
        !key.is_empty()
            && ![
                "FLUTTER_APP_FLAVOR",
                "FLUTTER_APP_BUILD_NAME",
                "FLUTTER_APP_BUILD_NUMBER"
            ]
            .contains(&key)
            && ![
                "FLUTTER_VERSION",
                "FLUTTER_CHANNEL",
                "FLUTTER_GIT_URL",
                "FLUTTER_FRAMEWORK_REVISION",
                "FLUTTER_ENGINE_REVISION",
                "FLUTTER_DART_VERSION",
                "FLUTTER_ENABLED_FEATURE_FLAGS"
            ]
            .into_iter()
            .any(|prefix| key.starts_with(prefix)),
        "invalid or reserved Dart define key"
    );
    Ok(())
}

pub(super) fn admit<'a>(
    root: &Path,
    launcher: &Path,
    args: impl Iterator<Item = &'a OsStr>,
    project_packages: package_config::TestPackages,
) -> Result<Direct> {
    let root = root.canonicalize()?;
    let closure = &project_packages.roots;
    let (mut request, targets) = Request::parse(args)?;
    let mut paths = BTreeSet::new();
    if targets.is_empty() {
        let test = root.join("test");
        if !test.is_dir() {
            return Err(EmptySelection("Test directory \"test\" not found.").into());
        }
        discover(&root, &test, &mut paths)?;
        if paths.is_empty() {
            return Err(EmptySelection(
                "Test directory \"test\" does not appear to contain any test files.\n\
                 Test files must be in that directory and end with the pattern \"*_test.dart\".",
            )
            .into());
        }
    } else {
        for target in targets {
            ensure!(
                !target.contains('?'),
                "requested Test Suite selector requires Flutter"
            );
            discover(&root, &root.join(target), &mut paths)?;
        }
        if paths.is_empty() {
            return Err(EmptySelection(
                "Specified test directories do not appear to contain any test files.\n\
                 Test files must be in one of the specified directories and end with the pattern \"*_test.dart\".",
            ).into());
        }
    }
    let suites = paths
        .into_iter()
        .map(|path| suite_configuration(&root, path))
        .collect::<Result<_>>()?;
    let mut declarations = Vec::new();
    let mut host_dart_plugin = false;
    for (name, package) in closure {
        let mut manifest: serde_norway::Value =
            serde_norway::from_slice(&fs::read(package.join("pubspec.yaml"))?)?;
        let Some(flutter) = manifest.get_mut("flutter") else {
            continue;
        };
        if !flutter.is_null() && !flutter.is_mapping() {
            return Err(InvalidBundleInput("expected a flutter map").into());
        }
        if !flutter["generate"].is_null() && !flutter["generate"].is_bool() {
            return Err(InvalidBundleInput("flutter generate must be a boolean").into());
        }
        if package == &root && flutter["generate"].as_bool() == Some(true) {
            check_localizations(&root)?;
        }
        if package == &root && !flutter["default-flavor"].is_null() {
            let default_flavor = flutter["default-flavor"]
                .as_str()
                .ok_or(InvalidBundleInput("invalid default Flutter flavor"))?;
            if request.flavor.is_none() {
                request.flavor = Some(default_flavor.to_owned());
            }
        }
        if let Some(plugin) = flutter
            .as_mapping_mut()
            .and_then(|map| map.remove("plugin"))
        {
            host_dart_plugin = host_dart_plugin
                || plugin["platforms"][std::env::consts::OS]
                    .get("dartPluginClass")
                    .is_some();
            let environment = manifest
                .as_mapping_mut()
                .and_then(|map| map.remove("environment"))
                .unwrap_or(serde_norway::Value::Null);
            declarations.push(plugins::Declaration {
                name,
                plugin,
                environment,
            });
        }
    }
    if host_dart_plugin {
        ensure!(
            !request
                .defines
                .iter()
                .any(|define| define.starts_with("-Dflutter.dart_plugin_registrant=")),
            "custom Dart plugin registrant needs Flutter"
        );
        plugins::validate(&declarations)?;
    }
    if let Some(flavor) = &request.flavor {
        request
            .defines
            .push(format!("-DFLUTTER_APP_FLAVOR={flavor}"));
    }
    ensure!(
        [
            "FLUTTER_APP_FLAVOR",
            "FLUTTER_APP_BUILD_NAME",
            "FLUTTER_APP_BUILD_NUMBER"
        ]
        .into_iter()
        .all(|key| std::env::var_os(key).is_none()),
        "reserved Flutter defines in the environment require Flutter"
    );
    let sdk = SdkArtifacts::discover(launcher, host_dart_plugin)?;
    let flutter_test = sdk
        .root
        .join("packages/flutter_test")
        .canonicalize()
        .context("SDK flutter_test is unavailable")?;
    ensure!(
        closure.get("flutter_test") == Some(&flutter_test),
        "flutter_test does not resolve to the selected SDK"
    );
    let app = project_packages.graph.roots[0].clone();
    request.validate_names(&sdk)?;
    let packages = root.join(".dart_tool/package_config.json");
    Ok(Direct {
        sdk,
        root,
        suites,
        packages,
        app,
        request,
        project_packages,
    })
}

fn discover(root: &Path, target: &Path, suites: &mut BTreeSet<PathBuf>) -> Result<()> {
    let mut expected = PathBuf::new();
    for component in target.components() {
        match component {
            Component::ParentDir => {
                expected.pop();
            }
            Component::CurDir => {}
            other => expected.push(other.as_os_str()),
        }
    }
    let canonical = expected
        .canonicalize()
        .context("Test Suite target is unavailable")?;
    let integration = root.join("integration_test");
    ensure!(
        canonical.starts_with(root)
            && !canonical.starts_with(&integration)
            && canonical.to_str().is_some(),
        "Test Suite target requires Flutter"
    );
    // Windows canonical paths use the verbatim prefix even when the input
    // used ordinary absolute drive syntax.
    ensure!(
        canonical == expected
            || (cfg!(windows)
                && package_config::file_uri(&canonical)? == package_config::file_uri(&expected)?),
        "linked Test Suite target requires Flutter"
    );
    let mut pending = Vec::new();
    if canonical.is_dir() {
        pending.push(canonical);
    } else {
        ensure!(
            canonical.is_file() && canonical.extension() == Some(OsStr::new("dart")),
            "explicit Test Suite target requires Flutter"
        );
        suites.insert(canonical);
    }
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(path);
            } else {
                let name = entry.file_name();
                if !name.as_encoded_bytes().ends_with(b"_test.dart")
                    || name.as_encoded_bytes().starts_with(b"._")
                {
                    continue;
                }
                ensure!(path.to_str().is_some(), "non-UTF-8 Test Suite path");
                ensure!(
                    !kind.is_symlink() && !path.starts_with(&integration),
                    "linked or integration Test Suite requires Flutter"
                );
                if kind.is_file() {
                    suites.insert(path);
                }
            }
        }
    }
    Ok(())
}

fn suite_configuration(root: &Path, path: PathBuf) -> Result<Suite> {
    let mut config = None;
    let mut find_config = true;
    for dir in path
        .ancestors()
        .skip(1)
        .take_while(|dir| dir.starts_with(root))
    {
        ensure!(
            !dir.join("dart_test.yaml").exists(),
            "dart_test.yaml requires Flutter"
        );
        if find_config {
            let candidate = dir.join("flutter_test_config.dart");
            if candidate.is_file() {
                config = Some(candidate);
            }
            find_config = config.is_none() && !dir.join("pubspec.yaml").is_file();
        }
    }
    let source = fs::read_to_string(&path).context("reading Test Suite metadata")?;
    ensure!(
        !has_leading_annotation(&source),
        "Test Suite library annotations require Flutter"
    );
    Ok(Suite { path, config })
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
        super::lifecycle::state_dir(&self.root)
    }

    fn workspace(&self) -> Result<TempDir> {
        let tmp = self.state().join("tmp");
        fs::create_dir_all(&tmp)?;
        tempfile::Builder::new()
            .prefix("run-")
            .tempdir_in(tmp)
            .context("creating private Flutter test workspace")
    }

    pub(super) fn record_selection(&self, evidence: &evidence::Evidence) {
        evidence.record(|report| {
            report.selected = self
                .suites
                .iter()
                .map(|suite| {
                    let relative =
                        |path: &Path| evidence::path(path.strip_prefix(&self.root).unwrap_or(path));
                    evidence::Selection {
                        path: relative(&suite.path),
                        configuration: suite.config.as_deref().map(relative),
                    }
                })
                .collect();
        });
    }

    pub(super) fn execute(
        mut self,
        no_cache: bool,
        no_daemon: bool,
        verbose: bool,
        launch: &Arc<Gate>,
        evidence: &evidence::Evidence,
    ) -> Result<()> {
        let start = Instant::now();
        let workspace = self.workspace()?;
        let reporter = reporter::Reporter::new(
            self.request.expanded,
            self.suites.len(),
            evidence,
            &self.request.defines,
        );
        let suites = std::mem::take(&mut self.suites);
        let filtered = self.request.filters()?;
        let mut driver = daemon::Driver::new(no_daemon, evidence);
        let mut failures = isolation::CompileFailures::default();
        let prepared = process::prepare(
            launch,
            || {
                let _phase = evidence.phase("compiler");
                self.compile_runnable(
                    suites,
                    workspace.path(),
                    &mut driver,
                    no_cache,
                    verbose,
                    &mut failures,
                )
            },
            || {
                let _phase = evidence.phase("bundle");
                Bundle::prepare(
                    &self.root,
                    &self.sdk,
                    &self.project_packages,
                    self.request.flavor.as_deref(),
                    no_cache,
                    verbose,
                    evidence,
                )
                .context("preparing Flutter Test Bundle")
            },
        );
        if verbose && !matches!(&prepared, Err(error) if error.is::<UnsupportedBundle>()) {
            let mode = if driver.used {
                "compiler daemon"
            } else {
                "stateless"
            };
            eprintln!("flux: direct Flutter execution ({mode})");
        }
        let (compiled, bundle) = prepared?;
        failures.report(&reporter);
        if let Some((suites, kernel)) = compiled {
            evidence.record(|report| report.compiler = Some(kernel.source));
            evidence.cache(
                "kernel_storage",
                if kernel.cached() { "pinned" } else { "private" },
            );
            let _phase = evidence.phase("workers");
            self.run_suites(
                (&suites, kernel.path()),
                &bundle,
                filtered.as_deref(),
                &reporter,
                verbose,
                launch,
            )?;
        }
        process::check(None)?;
        let status = reporter.summary(start.elapsed(), filtered.is_some());
        if status != 0 {
            return Err(ScriptExit(status).into());
        }
        Ok(())
    }

    fn run_suites(
        &self,
        (suites, kernel): (&[Suite], &Path),
        bundle: &Bundle,
        filters: Option<&str>,
        reporter: &reporter::Reporter,
        verbose: bool,
        launch: &Gate,
    ) -> Result<()> {
        scheduler::run(
            suites,
            self.request.workers,
            &self.root,
            &self.state(),
            verbose,
            |suite, path| {
                reporter.start();
                let now = Instant::now();
                let mut cases = reporter::Results::default();
                let result = worker::Worker {
                    sdk: &self.sdk,
                    cwd: &self.root,
                    bundle,
                    kernel,
                    packages: &self.packages,
                    suite: &suite.path,
                    app: &self.app,
                    filters,
                }
                .run(worker::Mode::Suite(reporter, path, launch), &mut cases);
                let elapsed = now.elapsed();
                reporter.finish(path, elapsed, &cases, result.as_ref().err());
                (result.is_ok() && cases.failed == 0 && cases.passed + cases.skipped != 0)
                    .then_some(elapsed)
            },
        )
    }

    fn compile_selection(
        &self,
        suites: &[Suite],
        workspace: &Path,
        driver: &mut daemon::Driver,
        refresh: bool,
        verbose: bool,
    ) -> Result<kernel_cache::Kernel> {
        use std::fmt::Write as _;

        let mut imports = "import 'package:flutter_test/flutter_test.dart';\n".to_owned();
        let mut body = format!(
            "Future<void> runSuite() async {{\n  final path = Platform.environment['FLUX_TEST_SUITE']!;\n  goldenFileComparator = LocalFileComparator(Uri.file(path));\n  autoUpdateGoldenFiles = {};\n  switch (path) {{\n",
            self.request.update_goldens
        );
        let mut configs = BTreeMap::new();
        let mut call_sites = Vec::with_capacity(suites.len());
        for (index, suite) in suites.iter().enumerate() {
            let uri = dart_string(&package_config::file_uri(&suite.path)?)?;
            let path = dart_string(suite.path.to_str().context("non-UTF-8 Test Suite path")?)?;
            writeln!(imports, "import {uri} as suite{index};")?;
            writeln!(body, "    case {path}:")?;
            let indent = if let Some(config) = &suite.config {
                let next = configs.len();
                let config_id = match configs.entry(config) {
                    std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        let uri = dart_string(&package_config::file_uri(config)?)?;
                        writeln!(imports, "import {uri} as config{next};")?;
                        *entry.insert(next)
                    }
                };
                writeln!(
                    body,
                    "      await config{config_id}.testExecutable(() async {{"
                )?;
                "        "
            } else {
                "      "
            };
            // Keep configuration and dispatch errors off the suite-owned line.
            call_sites.push(body.len());
            writeln!(body, "{indent}await Future(suite{index}.main);")?;
            if suite.config.is_some() {
                body.push_str("      });\n");
            }
            body.push_str("      return;\n");
        }
        body.push_str("    default: throw StateError('Unknown Test Suite: $path');\n  }\n}");
        let source = bootstrap_source(&self.packages, &imports, &body)?;
        let body_start = source.len() - body.len() - 1;
        let mut line = 1;
        let mut previous = 0;
        for offset in &mut call_sites {
            let next = body_start + *offset;
            line += source.as_bytes()[previous..next]
                .iter()
                .filter(|&&byte| byte == b'\n')
                .count();
            previous = next;
            *offset = line;
        }
        driver.compile(
            &self.root,
            workspace,
            kernel_cache::Selection {
                sdk: Cow::Borrowed(&self.sdk),
                suites: Cow::Borrowed(suites),
                defines: Cow::Borrowed(&self.request.defines),
                source: Cow::Borrowed(&source),
                call_sites: Cow::Borrowed(&call_sites),
                refresh,
                refresh_id: None,
                verbose,
            },
        )
    }
}

#[derive(Clone, Deserialize, Serialize)]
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
    fn discover(launcher: &Path, host_dart_plugin: bool) -> Result<Self> {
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
        if host_dart_plugin {
            // These exact stock SDKs omit the registrant from ordinary JIT test compilation.
            ensure!(
                version["channel"].as_str() == Some("stable")
                    && matches!(
                        (
                            version["frameworkVersion"].as_str(),
                            version["frameworkRevision"].as_str(),
                            version["engineRevision"].as_str(),
                            version["dartSdkVersion"].as_str(),
                        ),
                        (
                            Some("3.47.9"),
                            Some("c197ca5199e9ee5661e865596c9c07294dfab51c"),
                            Some("89c39edfdfae2949f6806e4a315c0c08522238b7"),
                            Some("3.13.7"),
                        ) | (
                            Some("3.50.4"),
                            Some("fd84ba6db81a704a5cc59ea539c3ecc244c930b3"),
                            Some("9cd60c2018612c4602571f959abc20236181c996"),
                            Some("3.14.4"),
                        )
                    ),
                "host Dart plugins need an SDK verified for stock test behavior"
            );
            let bundled_dart = fs::read_to_string(&versions[1])
                .context("reading the bundled Dart SDK version for host plugins")?;
            ensure!(
                version["dartSdkVersion"].as_str() == Some(bundled_dart.trim()),
                "bundled Dart SDK version does not match the verified Flutter SDK"
            );
        }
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

fn write_bootstrap(dir: &Path, config: &Path, imports: &str, body: &str) -> Result<()> {
    fs::write(
        dir.join("bootstrap.dart"),
        bootstrap_source(config, imports, body)?,
    )?;
    Ok(())
}

fn check_localizations(root: &Path) -> Result<()> {
    let options: serde_norway::Value = match fs::read(root.join("l10n.yaml")) {
        Ok(bytes) => serde_norway::from_slice(&bytes)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_norway::Value::Null,
        Err(error) => return Err(error.into()),
    };
    let option = |key: &str| -> Result<Option<&str>> {
        let value = &options[key];
        if value.is_null() {
            Ok(None)
        } else {
            Ok(Some(
                value.as_str().context("unsupported localization option")?,
            ))
        }
    };
    let arbs = root.join(option("arb-dir")?.unwrap_or("lib/l10n"));
    let output = option("output-dir")?.map_or_else(|| arbs.clone(), |dir| root.join(dir));
    let output =
        output.join(option("output-localization-file")?.unwrap_or("app_localizations.dart"));
    let template = arbs.join(option("template-arb-file")?.unwrap_or("app_en.arb"));
    ensure!(
        output.is_file() || (options.is_null() && !template.try_exists()?),
        "required localization generation needs Flutter"
    );
    Ok(())
}

fn bootstrap_source(config: &Path, imports: &str, body: &str) -> Result<String> {
    let source = include_str!("bootstrap.dart")
        .replace(
            "FLUX_PACKAGE_CONFIG",
            &dart_string(&package_config::file_uri(config)?)?,
        )
        .replace("// FLUX_IMPORTS", imports);
    Ok(format!("{source}\n{body}\n"))
}

fn dart_string(value: &str) -> Result<String> {
    Ok(serde_json::to_string(value)?.replace('$', "\\$"))
}
