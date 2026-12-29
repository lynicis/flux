mod inputs;
mod toolchain;

use super::{
    SdkArtifacts,
    bundle::{Unsupported, cache, hook_data_key},
    compiler,
    evidence::Evidence,
    process, source_paths,
};
use crate::package_config::{PackageGraph, TestPackages};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const DATA: &str = "data_assets/data";
const CODE: &str = "code_assets/code";
const METADATA: &str = "hooks/metadata";

#[derive(Deserialize, Serialize)]
pub(super) struct Asset {
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) encoding: serde_json::Map<String, Value>,
}

#[derive(Deserialize)]
struct Output {
    #[serde(rename = "timestamp")]
    _timestamp: String,
    status: Option<String>,
    #[serde(default)]
    assets: Vec<Asset>,
    #[serde(default)]
    assets_for_build: Vec<Asset>,
    #[serde(default)]
    assets_for_linking: BTreeMap<String, Vec<Asset>>,
    #[serde(default)]
    dependencies: Vec<PathBuf>,
}

pub(super) struct HookData {
    pub(super) key: String,
    pub(super) file: PathBuf,
}

pub(super) struct Code {
    pub(super) asset: Asset,
    pub(super) digest: Option<cache::Fingerprint>,
}

#[derive(Default)]
pub(super) struct Hooks {
    pub(super) data: Vec<HookData>,
    pub(super) native: Vec<Code>,
    _pin: Option<cache::Pin>,
    _private: Option<TempDir>,
}

#[derive(Deserialize, Serialize)]
struct Manifest {
    version: u32,
    basis: cache::Fingerprint,
    inputs: inputs::Fingerprints,
    outputs: inputs::Fingerprints,
}

const CACHE_VERSION: u32 = 3;

struct Plan<'a> {
    name: &'a str,
    package: &'a Path,
    edges: Vec<&'a str>,
}

impl Hooks {
    pub(super) fn prepare(
        root: &Path,
        sdk: &SdkArtifacts,
        admitted: &TestPackages,
        refresh: bool,
        verbose: bool,
        evidence: &Evidence,
    ) -> Result<Self> {
        let mut has_hooks = false;
        for package in admitted.roots.values() {
            if package.join("hook/build.dart").try_exists()? {
                has_hooks = true;
                break;
            }
        }
        if !has_hooks {
            evidence.cache("hooks", "not_required");
            return Ok(Self::default());
        }
        let tool = root.join(".dart_tool");
        let environment = hook_environment();
        let pubspec = root.join("pubspec.yaml");
        let pubspec_bytes = fs::read(&pubspec)?;
        let types = tester_asset_types(sdk, &pubspec_bytes)?;
        if types.is_empty() {
            // Stock Flutter fails the build when reachable packages declare build hooks.
            bail!("build hooks are present, but no build hook asset types are enabled");
        }
        let scope = Sha256::digest(serde_json::to_vec(&(&sdk.root, &types))?);
        let stage = tool
            .join("flux_test/bundles/hooks")
            .join(format!("{scope:x}"));
        let _writer = cache::writer(&stage)?;
        let package_config = tool.join("package_config.json");
        let graph_path = tool.join("package_graph.json");
        admitted.check_metadata(&tool)?;
        let plan = plan(&admitted.roots, &admitted.graph)?;
        let packages = plan.iter().map(|hook| hook.package);
        let basis = |sdk_digest, pubspec_digest, config: &Value, tools: &toolchain::Toolchain| {
            inputs::basis(
                sdk_digest,
                pubspec_digest,
                [&package_config, &graph_path],
                config,
                &environment,
                packages.clone(),
                &tools.inputs,
            )
        };
        let sdk_digest = inputs::dart_identity(sdk)?;
        let tools = toolchain::discover(root, &stage)?;
        let config = tester_config(&types, tools.compiler.as_ref());
        let before = basis(
            sdk_digest,
            Sha256::digest(&pubspec_bytes).into(),
            &config,
            &tools,
        )?;
        let previous = cache::current_path(&stage).and_then(|dir| {
            let bytes = fs::read(dir.join("manifest.json")).ok()?;
            let manifest: Manifest = serde_json::from_slice(&bytes).ok()?;
            (manifest.version == CACHE_VERSION).then_some((dir, manifest))
        });
        if !refresh
            && let Some((dir, manifest)) = &previous
            && manifest.basis == before
            && inputs::matches(&manifest.inputs)
            && let Ok((data, native)) = cached_assets(dir, &plan, &manifest.outputs, &types)
            && let Ok(pin) = cache::Pin::acquire(&stage, dir)
        {
            process::check(None)?;
            admitted.check_metadata(&tool)?;
            if verbose {
                eprintln!("flux: Flutter build hooks cache hit");
            }
            evidence.cache("hooks", "hit");
            return Ok(Self {
                data,
                native,
                _pin: Some(pin),
                _private: None,
            });
        }

        evidence.cache_miss("hooks", refresh);
        let defines = user_defines(&pubspec_bytes)?;
        probe(sdk, &stage, &sdk_digest, refresh, &environment)?;
        let workspace = cache::generation(&stage)?;
        // Linux inode timestamps can lag the userspace clock by a tick. Start
        // from a filesystem timestamp so same-tick edits cannot publish a hit.
        #[cfg(target_os = "linux")]
        let started = source_paths::changed_at(workspace.path()).ok();
        #[cfg(not(target_os = "linux"))]
        let started = Some(std::time::SystemTime::now());
        let unchanged = |path: &Path| {
            started.is_some_and(|start| source_paths::changed_at(path).is_ok_and(|at| at < start))
        };
        let previous_inputs = previous.as_ref().map(|(_, manifest)| &manifest.inputs);
        // An unreadable old input only matters if the new run still uses it.
        let known_inputs = previous_inputs
            .into_iter()
            .flat_map(|inputs| inputs.keys())
            .map(|path| (path, inputs::fingerprint(path).ok()))
            .collect::<BTreeMap<_, _>>();
        let mut observed = inputs::Fingerprints::new();
        let mut compiler_paths = BTreeSet::new();
        let mut compiler_paths_known = true;
        let mut outputs = inputs::Fingerprints::new();
        let mut routes = BTreeMap::<&str, Vec<Asset>>::new();
        let mut data = Vec::new();
        let mut native = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(120);
        for hook in &plan {
            process::check(Some(deadline))?;
            let assets: BTreeMap<_, _> = hook
                .edges
                .iter()
                .filter_map(|name| routes.get_key_value(name))
                .collect();
            for (&package, assets) in &assets {
                for asset in *assets {
                    validate_asset(asset, package, true).context("validating routed hook input")?;
                }
            }
            let dir = workspace.path().join(hook.name);
            let shared = dir.join("shared");
            fs::create_dir_all(&shared)?;
            let kernel = dir.join("hook.dill");
            let depfile = dir.join("hook.dill.d");
            let input = dir.join("input.json");
            let output = dir.join("output.json");
            // The Dart API resolves relative URIs against these directory paths.
            let mut wire = json!({
                "package_name": hook.name,
                "package_root": hook.package.join(""),
                "out_dir_shared": shared.join(""),
                "out_file": output,
                "config": config,
                "assets": assets,
            });
            if let Some(defines) = defines.get(hook.name) {
                wire["user_defines"] =
                    json!({"workspace_pubspec": {"base_path": pubspec, "defines": defines}});
            }
            fs::write(&input, serde_json::to_vec(&wire)?)?;
            let mut compiler = compile_command(sdk, root, &package_config, &kernel, &depfile);
            compiler.arg(hook.package.join("hook/build.dart"));
            run(&mut compiler, &dir, deadline, process::Process::spawn)
                .with_context(|| format!("compiling build hook for {}", hook.name))?;
            ensure!(
                kernel.is_file() && depfile.is_file(),
                "Dart did not produce the hook kernel and depfile for {}",
                hook.name
            );
            for path in inputs::depfile(&depfile, root)? {
                if compiler_paths_known {
                    compiler_paths_known = record_compiler_path(&path, &mut compiler_paths).is_ok();
                }
                inputs::observe(&mut observed, path)?;
            }
            admitted.check_metadata(&tool)?;
            let mut dart = Command::new(&sdk.dart);
            dart.current_dir(hook.package)
                .env_clear()
                .envs(&environment)
                .arg(option("--packages=", &package_config))
                .arg(compiler::snapshot_argument(&kernel)?.as_ref())
                .arg(option("--config=", &input));
            run(&mut dart, &dir, deadline, |command| {
                let child = process::Process::spawn_build_hook(command)?;
                evidence.record(|report| report.hook_launches.push(hook.name.to_owned()));
                Ok(child)
            })
            .with_context(|| format!("running build hook for {}", hook.name))?;
            let result = read_output(&output, hook.name)?;
            validate_output(hook.name, &result, &mut data, &mut outputs, &types)
                .with_context(|| format!("validating build hook output for {}", hook.name))?;
            inputs::observe(&mut outputs, output)?;
            for path in result.dependencies {
                ensure!(
                    path.is_absolute(),
                    "hook dependency must be an absolute path: {}",
                    path.display()
                );
                inputs::observe(&mut observed, path)?;
            }
            native.extend(code_assets(result.assets, &outputs));
            routes.insert(hook.name, result.assets_for_build);
            for path in [
                input,
                kernel,
                depfile,
                dir.join("stdout.txt"),
                dir.join("stderr.txt"),
            ] {
                fs::remove_file(path)?;
            }
        }
        process::check(None)?;
        admitted.check_metadata(&tool)?;
        validate_destinations(&data, &native)?;
        let finished_tools = toolchain::discover(root, &stage)?;
        let finished_pubspec = fs::read(&pubspec)?;
        let stable = before
            == basis(
                inputs::dart_identity(sdk)?,
                Sha256::digest(&finished_pubspec).into(),
                &tester_config(&tester_asset_types(sdk, &finished_pubspec)?, finished_tools.compiler.as_ref()),
                &finished_tools,
            )?
            && inputs::matches(&observed)
            && compiler_paths_known
            // Postcompile digests alone cannot prove which bytes Dart actually read.
            && compiler_paths.iter().all(|path| {
                let unchanged = unchanged(path);
                if !unchanged && verbose {
                    eprintln!(
                        "flux: could not verify unchanged hook compiler path: {}",
                        path.display()
                    );
                }
                unchanged
            })
            && observed
                .iter()
                .all(|(path, digest)| match known_inputs.get(path) {
                    Some(previous) => previous.as_ref() == Some(digest),
                    None => {
                        digest.is_some() && path.canonicalize().is_ok_and(|canonical| {
                            let mut route = BTreeSet::new();
                            source_paths::record_route(path, &canonical, &mut route).is_ok()
                                && route.iter().map(PathBuf::as_path).chain([path.as_path(), &canonical])
                                    .all(unchanged)
                        })
                    }
                });
        ensure!(
            inputs::matches(&outputs),
            "hook output changed during preparation"
        );
        process::check(None)?;
        if !stable {
            return Ok(Self {
                data,
                native,
                _pin: None,
                _private: Some(workspace),
            });
        }
        fs::write(
            workspace.path().join("manifest.json"),
            serde_json::to_vec(&Manifest {
                version: CACHE_VERSION,
                basis: before,
                inputs: observed,
                outputs,
            })?,
        )?;
        let pin = cache::Pin::acquire(&stage, workspace.path())?;
        cache::publish(&stage, workspace)?;
        if verbose {
            eprintln!("flux: prepared Flutter build hooks");
        }
        Ok(Self {
            data,
            native,
            _pin: Some(pin),
            _private: None,
        })
    }
}

fn plan<'a>(
    closure: &'a BTreeMap<String, PathBuf>,
    graph: &'a PackageGraph,
) -> Result<Vec<Plan<'a>>> {
    let app = graph.roots.first().context("missing project package")?;
    let edges: BTreeMap<_, Vec<_>> = graph
        .packages
        .iter()
        .filter(|entry| closure.contains_key(&entry.name))
        .map(|entry| {
            let deps = entry.dependencies.iter().chain(
                (&entry.name == app)
                    .then_some(entry.dev_dependencies.iter())
                    .into_iter()
                    .flatten(),
            );
            (entry.name.as_str(), deps.map(String::as_str).collect())
        })
        .collect();
    ensure!(
        edges.len() == closure.len()
            && edges
                .values()
                .flatten()
                .all(|dep| closure.contains_key(*dep)),
        "package graph changed during hook preparation"
    );
    let mut hooks = BTreeMap::new();
    for (name, path) in closure {
        match fs::metadata(path.join("hook/build.dart")) {
            Ok(meta) => ensure!(meta.is_file(), "build hook for {name} is not a file"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("finding build hook for {name}"));
            }
        }
        hooks.insert(name.as_str(), path.as_path());
    }
    let mut waiting = BTreeMap::new();
    for (&name, &path) in &hooks {
        let mut seen = BTreeSet::from([name]);
        let mut pending = edges[name].clone();
        let mut prerequisites = BTreeSet::new();
        while let Some(dep) = pending.pop() {
            process::check(None)?;
            if seen.insert(dep) {
                if hooks.contains_key(dep) {
                    prerequisites.insert(dep);
                } else {
                    pending.extend(edges[dep].iter().copied());
                }
            }
        }
        waiting.insert(name, (path, prerequisites));
    }
    let mut ordered = Vec::with_capacity(hooks.len());
    let mut done = BTreeSet::new();
    while !waiting.is_empty() {
        let (&name, _) = waiting
            .iter()
            .find(|(_, (_, deps))| deps.is_subset(&done))
            .context("package dependency cycle contains multiple build hooks")?;
        let (package, _) = waiting.remove(name).context("missing planned hook")?;
        ordered.push(Plan {
            name,
            package,
            edges: edges[name].clone(),
        });
        done.insert(name);
    }
    Ok(ordered)
}

fn record_compiler_path(path: &Path, paths: &mut BTreeSet<PathBuf>) -> Result<()> {
    let canonical = path.canonicalize()?;
    ensure!(canonical.is_file(), "hook compiler input is not a file");
    source_paths::record_route(path, &canonical, paths)?;
    paths.insert(canonical);
    Ok(())
}

fn user_defines(pubspec: &[u8]) -> Result<BTreeMap<String, BTreeMap<String, Value>>> {
    let spec: serde_norway::Value = serde_norway::from_slice(pubspec)?;
    let Some(hooks) = spec.get("hooks").filter(|hooks| !hooks.is_null()) else {
        return Ok(BTreeMap::new());
    };
    ensure!(hooks.is_mapping(), "expected hooks to be a map");
    hooks
        .get("user_defines")
        .filter(|defines| !defines.is_null())
        .map_or_else(
            || Ok(BTreeMap::new()),
            |defines| {
                serde_norway::from_value(defines.clone())
                    .context("invalid hooks.user_defines; expected package maps with string keys")
            },
        )
}

pub(super) fn tester_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        arch => arch,
    }
}

fn tester_asset_types(sdk: &SdkArtifacts, pubspec: &[u8]) -> Result<Vec<&'static str>> {
    let manifest: serde_norway::Value = serde_norway::from_slice(pubspec)?;
    let local = &manifest["flutter"]["config"];
    ensure!(
        local.is_null() || local.is_mapping(),
        "expected a Flutter config map"
    );
    let home = PathBuf::from(
        std::env::var_os(if cfg!(windows) { "APPDATA" } else { "HOME" })
            .unwrap_or_else(|| ".".into()),
    );
    let legacy = home.join(".flutter_settings");
    let settings = if cfg!(windows) || legacy.is_file() {
        legacy
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map_or_else(|| home.join(".config/flutter"), PathBuf::from)
            .join("settings")
    };
    let global: Value = match fs::read(settings) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Value::Null,
        Err(error) => return Err(error.into()),
    };
    let enabled = |key: &str, env, default| -> Result<bool> {
        if !local[key].is_null() {
            return local[key]
                .as_bool()
                .context("Flutter project feature must be a boolean");
        }
        if !global[key].is_null() {
            return global[key]
                .as_bool()
                .context("Flutter global feature must be a boolean");
        }
        Ok(std::env::var_os(env).map_or(default, |value| value.eq_ignore_ascii_case("true")))
    };
    let version: Value = serde_json::from_slice(&fs::read(&sdk.versions[0])?)?;
    let channel = version["channel"]
        .as_str()
        .context("missing Flutter SDK channel")?;
    // Dart data assets are experimental on the supported Flutter tool protocol.
    let mut types = Vec::with_capacity(2);
    if enabled("enable-native-assets", "FLUTTER_NATIVE_ASSETS", true)? {
        types.push(CODE);
    }
    if !matches!(channel, "stable" | "beta")
        && enabled("enable-dart-data-assets", "FLUTTER_DART_DATA_ASSETS", false)?
    {
        types.push(DATA);
    }
    Ok(types)
}

fn tester_config(types: &[&str], compiler: Option<&Value>) -> Value {
    if !types.contains(&CODE) {
        return json!({"build_asset_types": types, "linking_enabled": false});
    }
    let os = std::env::consts::OS;
    let arch = tester_arch();
    let mut code =
        json!({"target_os": os, "target_architecture": arch, "link_mode_preference": "dynamic"});
    if cfg!(target_os = "macos") {
        code["macos"] = json!({"target_version": 13});
    }
    if let Some(compiler) = compiler {
        code["c_compiler"] = compiler.clone();
    }
    json!({"build_asset_types": types, "linking_enabled": false, "extensions": { "code_assets": code }})
}

fn hook_environment() -> BTreeMap<OsString, OsString> {
    std::env::vars_os()
        .filter(|(key, _)| {
            let name = key.to_string_lossy().to_ascii_uppercase();
            matches!(
                name.as_str(),
                "ANDROID_HOME"
                    | "ANDROID_NDK"
                    | "ANDROID_NDK_HOME"
                    | "ANDROID_NDK_LATEST_HOME"
                    | "ANDROID_NDK_ROOT"
                    | "APPDATA"
                    | "GOPATH"
                    | "HOME"
                    | "LIBCLANG_PATH"
                    | "LOCALAPPDATA"
                    | "PATH"
                    | "PATHEXT"
                    | "PROGRAMDATA"
                    | "PROCESSOR_ARCHITECTURE"
                    | "SYSTEMDRIVE"
                    | "SYSTEMROOT"
                    | "TEMP"
                    | "TMP"
                    | "TMPDIR"
                    | "USERPROFILE"
                    | "WINDIR"
                    | "HTTP_PROXY"
                    | "HTTPS_PROXY"
                    | "NO_PROXY"
            ) || [
                "CARGO_", "CCACHE_", "DOTNET_", "NIX_", "NUGET_", "RUSTUP_", "CONAN_",
            ]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        })
        .collect()
}

fn option(prefix: &str, path: &Path) -> OsString {
    let mut arg = OsString::from(prefix);
    arg.push(path);
    arg
}

fn run(
    command: &mut Command,
    dir: &Path,
    deadline: Instant,
    spawn: impl FnOnce(&mut Command) -> Result<process::Process>,
) -> Result<()> {
    let stdout = dir.join("stdout.txt");
    let stderr = dir.join("stderr.txt");
    command
        .stdin(Stdio::null())
        .stdout(File::create(&stdout).context("creating Dart stdout capture")?)
        .stderr(File::create(&stderr).context("creating Dart stderr capture")?);
    let mut child = spawn(command).context("launching Dart child")?;
    let status = child.wait(deadline).context("waiting for Dart child")?;
    drop(child);
    if !status.success() {
        let out = fs::read(stdout).context("reading Dart stdout capture")?;
        let err = fs::read(stderr).context("reading Dart stderr capture")?;
        bail!(
            "Dart exited with {status}\n{}{}",
            String::from_utf8_lossy(&out),
            String::from_utf8_lossy(&err)
        );
    }
    Ok(())
}

fn compile_command(
    sdk: &SdkArtifacts,
    cwd: &Path,
    packages: &Path,
    kernel: &Path,
    depfile: &Path,
) -> Command {
    let mut command = Command::new(&sdk.dart);
    command.current_dir(cwd).args(["compile", "kernel"]).args([
        option("--packages=", packages),
        option("--output=", kernel),
        option("--depfile=", depfile),
    ]);
    command
}

fn probe(
    sdk: &SdkArtifacts,
    cache: &Path,
    identity: &cache::Fingerprint,
    refresh: bool,
    environment: &BTreeMap<OsString, OsString>,
) -> Result<()> {
    let successful = cache.join("dart-probe-v1");
    let identity = serde_json::to_string(identity)?;
    if !refresh && fs::read_to_string(&successful).is_ok_and(|previous| previous == identity) {
        return Ok(());
    }
    let dir = tempfile::Builder::new()
        .prefix("probe-")
        .tempdir_in(cache)?;
    let dir = dir.path();
    let source = dir.join("hook_probe.dart");
    let kernel = dir.join("probe.dill");
    let depfile = dir.join("probe.dill.d");
    let packages = dir.join("package_config.json");
    let result = dir.join("hook-probe-result");
    fs::write(
        &source,
        r#"
import 'dart:io';
void main(List<String> args) =>
    File(args.single.substring('--config='.length)).writeAsStringSync('hooks protocol ok');
"#,
    )?;
    fs::write(&packages, r#"{"configVersion":2,"packages":[]}"#)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let prepare = || -> Result<()> {
        let mut compiler = compile_command(sdk, dir, &packages, &kernel, &depfile);
        compiler.arg(&source);
        run(&mut compiler, dir, deadline, process::Process::spawn)
            .context("compiling Dart hook probe")?;
        check_probe_depfile(&depfile, dir, &source).context("checking Dart hook probe depfile")?;
        let mut dart = Command::new(&sdk.dart);
        dart.current_dir(dir)
            .env_clear()
            .envs(environment)
            .arg(option("--packages=", &packages))
            .arg(compiler::snapshot_argument(&kernel)?.as_ref())
            .arg(option("--config=", &result));
        run(&mut dart, dir, deadline, process::Process::spawn)
            .context("running compiled Dart hook probe")?;
        let marker = fs::read(&result)
            .with_context(|| format!("reading Dart hook probe result {}", result.display()))?;
        ensure!(
            marker == b"hooks protocol ok",
            "hook probe did not run the compiled entry"
        );
        Ok(())
    };
    if let Err(error) = prepare() {
        process::check(None)?;
        return Err(error.context(Unsupported(
            "SDK does not support the Dart build hook tool protocol",
        )));
    }
    process::check(None)?;
    crate::cache::atomic_write(&successful, &identity)?;
    Ok(())
}

fn check_probe_depfile(depfile: &Path, cwd: &Path, source: &Path) -> Result<()> {
    // Dart reports ordinary Windows paths; Rust canonical paths may be verbatim.
    let source = source.canonicalize()?;
    ensure!(
        inputs::depfile(depfile, cwd)?
            .iter()
            .any(|path| path.canonicalize().is_ok_and(|path| path == source)),
        "hook probe depfile did not report its entry"
    );
    Ok(())
}

fn read_output(path: &Path, package: &str) -> Result<Output> {
    serde_json::from_slice(&fs::read(path).context("missing build hook output")?)
        .with_context(|| format!("reading build hook output for {package}"))
}

fn cached_assets(
    dir: &Path,
    plan: &[Plan<'_>],
    expected: &inputs::Fingerprints,
    types: &[&str],
) -> Result<(Vec<HookData>, Vec<Code>)> {
    let mut data = Vec::new();
    let mut native = Vec::new();
    let mut outputs = inputs::Fingerprints::new();
    for hook in plan {
        process::check(None)?;
        let path = dir.join(hook.name).join("output.json");
        let output = read_output(&path, hook.name)?;
        validate_output(hook.name, &output, &mut data, &mut outputs, types)?;
        native.extend(code_assets(output.assets, &outputs));
        inputs::observe(&mut outputs, path)?;
    }
    ensure!(
        &outputs == expected,
        "hook cache manifest does not match output"
    );
    validate_destinations(&data, &native)?;
    Ok((data, native))
}

fn code_assets(assets: Vec<Asset>, outputs: &inputs::Fingerprints) -> impl Iterator<Item = Code> {
    assets
        .into_iter()
        .filter(|asset| asset.kind == CODE)
        .map(|asset| {
            let digest = asset
                .field("file")
                .and_then(|path| *outputs.get(Path::new(path))?);
            Code { asset, digest }
        })
}

fn validate_destinations(data: &[HookData], native: &[Code]) -> Result<()> {
    let mut keys = BTreeSet::new();
    for asset in data {
        ensure!(
            keys.insert(destination_name(&asset.key)),
            "duplicate hook data destination {:?}",
            asset.key
        );
    }
    for key in &keys {
        for (index, _) in key.match_indices('/') {
            ensure!(
                !keys.contains(&key[..index]),
                "conflicting hook data destinations {:?} and {key:?}",
                &key[..index]
            );
        }
    }
    let mut basenames = BTreeSet::new();
    for code in native {
        if let Some(path) = code.asset.field("file") {
            let basename = Path::new(path)
                .file_name()
                .and_then(|name| name.to_str())
                .context("invalid hook library basename")?;
            ensure!(
                basenames.insert(destination_name(basename)),
                "duplicate hook library destination {basename:?}"
            );
        }
    }
    Ok(())
}

fn destination_name(name: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        Cow::Owned(name.to_lowercase())
    } else {
        Cow::Borrowed(name)
    }
}

fn validate_output(
    package: &str,
    result: &Output,
    data: &mut Vec<HookData>,
    outputs: &mut inputs::Fingerprints,
    types: &[&str],
) -> Result<()> {
    ensure!(
        matches!(result.status.as_deref(), None | Some("success")),
        "hook did not report success"
    );
    ensure!(
        result.assets_for_linking.is_empty(),
        "hook routed assets to a link hook with linking disabled"
    );
    let mut data_ids = BTreeSet::new();
    let mut code_ids = BTreeSet::new();
    for (routed, assets) in [(false, &result.assets), (true, &result.assets_for_build)] {
        for asset in assets {
            let file = validate_asset(asset, package, routed)?;
            if let Some(path) = file {
                inputs::observe(outputs, path.to_owned())?;
            }
            match asset.kind.as_str() {
                DATA => {
                    ensure!(
                        types.contains(&DATA),
                        "hook data assets require enabled dart data assets"
                    );
                    let name = asset.field("name").context("data asset has no name")?;
                    let key = hook_data_key(package, name)?;
                    ensure!(
                        data_ids.insert(key.clone()),
                        "duplicate hook data asset {key:?}"
                    );
                    if !routed {
                        data.push(HookData {
                            key,
                            file: file.context("data asset has no file")?.to_owned(),
                        });
                    }
                }
                CODE => {
                    ensure!(
                        types.contains(&CODE),
                        "hook code assets require enabled native assets"
                    );
                    let id = asset.field("id").context("code asset has no ID")?;
                    ensure!(
                        code_ids.insert((routed, id)),
                        "duplicate hook code asset {id:?}"
                    );
                }
                _ => {}
            }
        }
    }
    Ok(())
}

impl Asset {
    pub(super) fn field(&self, key: &str) -> Option<&str> {
        self.encoding.get(key).and_then(Value::as_str)
    }
}

fn validate_asset<'a>(asset: &'a Asset, package: &str, routed: bool) -> Result<Option<&'a Path>> {
    let encoding = &asset.encoding;
    let file = match asset.kind.as_str() {
        DATA => {
            ensure!(
                asset.field("package") == Some(package),
                "invalid hook data asset package"
            );
            let name = asset
                .field("name")
                .context("hook data asset requires a name")?;
            ensure!(
                valid_asset_name(name),
                "invalid hook data asset name {name:?}"
            );
            true
        }
        CODE => {
            let id = asset
                .field("id")
                .and_then(|id| id.strip_prefix("package:"))
                .and_then(|id| id.split_once('/'));
            ensure!(
                id.is_some_and(|(owner, name)| owner == package && valid_asset_name(name)),
                "invalid hook code asset ID"
            );
            let mode = encoding
                .get("link_mode")
                .context("code asset requires a link mode")?;
            match mode["type"].as_str() {
                Some("dynamic_loading_bundle") => true,
                Some("static") if routed => true,
                Some("dynamic_loading_system") => {
                    ensure!(
                        mode["uri"]
                            .as_str()
                            .is_some_and(|path| !path.is_empty() && !path.contains('\0')),
                        "invalid system code asset path"
                    );
                    false
                }
                Some("dynamic_loading_process" | "dynamic_loading_executable") => false,
                _ => return Err(Unsupported("unsupported hook code asset link mode").into()),
            }
        }
        METADATA => {
            ensure!(
                routed && asset.field("key").is_some_and(|key| !key.is_empty()),
                "invalid hook metadata routing or key"
            );
            return Ok(None);
        }
        _ => {
            return Err(
                anyhow::Error::new(Unsupported("unsupported build hook asset protocol"))
                    .context(format!("hook asset type {:?}", asset.kind)),
            );
        }
    };
    if !file && encoding.get("file").is_none_or(Value::is_null) {
        return Ok(None);
    }
    let path = Path::new(
        asset
            .field("file")
            .context("hook asset requires a file path")?,
    );
    ensure!(
        path.is_absolute() && fs::metadata(path).is_ok_and(|meta| meta.is_file()),
        "missing or invalid hook asset file {}",
        path.display()
    );
    Ok(Some(path))
}

pub(super) fn valid_asset_name(name: &str) -> bool {
    !name.contains(['\\', '\0'])
        && name.split('/').all(|part| {
            !part.is_empty()
                && !matches!(part, "." | "..")
                && (!cfg!(windows) || !part.as_bytes().contains(&b':'))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_depfile_checks_entry_identity_not_spelling() {
        let temp = tempfile::Builder::new()
            .prefix("hook probe ")
            .tempdir()
            .unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let source = dir.join("hook_probe.dart");
        let other_dir = dir.join("other");
        fs::create_dir(&other_dir).unwrap();
        let unrelated = other_dir.join("hook_probe.dart");
        fs::write(&source, b"void main() {}").unwrap();
        fs::write(&unrelated, b"void main() {}").unwrap();

        #[cfg(windows)]
        let reported = url::Url::parse(&crate::package_config::file_uri(&source).unwrap())
            .unwrap()
            .to_file_path()
            .unwrap();
        #[cfg(not(windows))]
        let reported = other_dir.join("../hook_probe.dart");
        assert_ne!(source, reported);

        let depfile = dir.join("probe.d");
        let write_depfile = |entry: &Path| {
            let escape = |path: &Path| {
                path.to_str()
                    .unwrap()
                    .replace('\\', r"\\")
                    .replace(' ', r"\ ")
            };
            let target = dir.join("probe.dill");
            fs::write(
                &depfile,
                format!("{}: {}\n", escape(&target), escape(entry)),
            )
            .unwrap();
        };
        write_depfile(&reported);
        check_probe_depfile(&depfile, &dir, &source).unwrap();

        write_depfile(&unrelated);
        assert!(check_probe_depfile(&depfile, &dir, &source).is_err());
    }
}
