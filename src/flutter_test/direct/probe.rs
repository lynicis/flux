use super::{
    Bundle, Direct, compiler, evidence::Evidence, hooks, process, worker, write_bootstrap,
};
use crate::{cache, pubspec::Pubspec};
use anyhow::{Context, Result, ensure};
use ring::digest::{Context as Sha256, SHA256};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use url::Url;

// Version the exact compiler, bootstrap, engine and RemoteListener capability set.
const CAPABILITIES: &str =
    "v5:incremental-deps,headless-empty-bundle,remote-listener-selection,retry,tester-abi";

impl Direct {
    pub(in crate::flutter_test) fn probe(
        &self,
        refresh: bool,
        verbose: bool,
        evidence: &Evidence,
    ) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(25);
        let packages = ProbePackages::resolve(self)?;
        let identity = packages.identity(self, deadline)?;
        let record = self.state().join("probes.json");
        if !refresh
            && fs::read(&record)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Success>(&bytes).ok())
                .is_some_and(|success| {
                    success.capabilities == CAPABILITIES && success.identity == identity
                })
        {
            if verbose {
                eprintln!("flux: Flutter SDK probe cache hit");
            }
            evidence.cache("sdk_probe", "hit");
            return Ok(());
        }
        evidence.cache_miss("sdk_probe", refresh);
        let workspace = self.workspace()?;
        let dir = workspace.path();
        let config = dir.join("package_config.json");
        fs::write(&config, &packages.config)?;
        let imports = "import 'dart:ffi' as ffi;\nimport 'dart:ui' as ui;\nimport 'package:test_api/scaffolding.dart' as fixtures;\nimport 'probe_marker.dart';";
        let body = "void runSuite() {\n  var attempts = 0;\n  fixtures.test('Flux SDK probe ABI ${ffi.Abi.current()}', () {\n    var asserts = false;\n    assert(asserts = true);\n    if (!probeReady || !asserts || ui.PlatformDispatcher.instance.views.isEmpty) {\n      throw StateError('SDK probe did not execute the updated Flutter kernel with asserts');\n    }\n    if (++attempts == 1) throw StateError('SDK probe checks case retry');\n  }, testOn: 'vm', retry: 1);\n  fixtures.test('Flux SDK probe browser', () => throw StateError('SDK probe ran a browser case'), testOn: 'browser');\n  fixtures.test('Unselected SDK probe', () => throw StateError('SDK probe ignored a name filter'));\n}";
        write_bootstrap(dir, &config, imports, body)?;
        fs::write(dir.join("probe_marker.dart"), "const probeReady = false;\n")?;
        let bundle = Bundle::probe(dir, &self.sdk)?;
        let compiled = compiler::compile(
            &self.sdk,
            dir,
            compiler::Job {
                bootstrap: &dir.join("bootstrap.dart"),
                workspace: dir,
                packages: &config,
                defines: &[],
                deadline: Some(deadline),
                probe: true,
            },
        )
        .context("compiler did not complete the probe protocol")?;
        let expected_case = format!(
            "Flux SDK probe ABI {}_{}",
            std::env::consts::OS,
            hooks::tester_arch()
        );
        let mut result = super::reporter::Results::default();
        worker::Worker {
            sdk: &self.sdk,
            cwd: dir,
            bundle: &bundle,
            kernel: &compiled.kernel,
            packages: &config,
            suite: &dir.join("bootstrap.dart"),
            app: "flux_sdk_probe",
            filters: Some(r#"[["^Flux SDK probe"],[]]"#),
        }
        .run(
            worker::Mode::Probe {
                deadline,
                expected_case: &expected_case,
            },
            &mut result,
        )
        .context("engine did not complete the probe protocol")?;
        ensure!(
            result.passed == 1 && result.failed == 0 && result.skipped == 0,
            "probe case did not pass"
        );
        ensure!(
            packages.identity(self, deadline)? == identity,
            "SDK artifacts changed during the probe"
        );
        // A read-only cache must not prevent an otherwise supported run.
        let success = Success {
            capabilities: CAPABILITIES.into(),
            identity,
        };
        if let Err(error) = cache::atomic_write(&record, serde_json::to_vec(&success)?)
            && verbose
        {
            eprintln!("flux: could not cache Flutter SDK probe: {error:#}");
        }
        if verbose {
            eprintln!("flux: Flutter SDK probe succeeded");
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Success {
    capabilities: String,
    identity: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Location {
    name: String,
    root_uri: String,
    package_uri: String,
    language_version: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackageConfig {
    packages: Vec<serde_json::Value>,
}

fn locations(path: &Path) -> Result<HashMap<String, Location>> {
    let base =
        Url::from_file_path(path).map_err(|()| anyhow::anyhow!("invalid package config path"))?;
    let config: PackageConfig = serde_json::from_slice(&fs::read(path)?)?;
    let mut locations = HashMap::with_capacity(config.packages.len());
    for mut value in config.packages {
        let Some(name) = value["name"].as_str() else {
            continue;
        };
        let Some(root) = value["rootUri"].as_str() else {
            continue;
        };
        let Ok(uri) = base.join(root) else {
            continue;
        };
        let Ok(root) = uri.to_file_path() else {
            continue;
        };
        let Ok(root) = root.canonicalize() else {
            continue;
        };
        let url = Url::from_directory_path(root)
            .map_err(|()| anyhow::anyhow!("invalid package root for {name}"))?;
        value["rootUri"] = serde_json::Value::String(url.into());
        let Ok(location) = serde_json::from_value::<Location>(value) else {
            continue;
        };
        locations.insert(location.name.clone(), location);
    }
    Ok(locations)
}

struct ProbePackages {
    config: Vec<u8>,
    roots: Vec<PathBuf>,
}

impl ProbePackages {
    fn resolve(run: &Direct) -> Result<Self> {
        // The trusted Flutter launcher package config is independent of project overrides.
        let sdk = locations(
            &run.sdk
                .root
                .join("packages/flutter_tools/.dart_tool/package_config.json"),
        )
        .context("reading SDK-owned protocol package locations")?;
        let project =
            locations(&run.packages).context("reading project protocol package locations")?;
        let mut selected = BTreeMap::new();
        let mut roots = Vec::new();
        let mut pending = vec![
            "test_api".to_owned(),
            "stream_channel".to_owned(),
            "stack_trace".to_owned(),
        ];
        while let Some(name) = pending.pop() {
            if selected.contains_key(&name) {
                continue;
            }
            let location = sdk
                .get(&name)
                .with_context(|| format!("SDK protocol package {name} is unavailable"))?;
            ensure!(
                project.get(&name) == Some(location),
                "protocol package {name} differs from the selected SDK"
            );
            let root = Url::parse(&location.root_uri)?
                .to_file_path()
                .map_err(|()| anyhow::anyhow!("invalid SDK protocol package root"))?;
            ensure!(
                !root.starts_with(&run.root) && location.package_uri == "lib/",
                "SDK protocol package {name} does not have an independent library root"
            );
            let manifest = root.join("pubspec.yaml");
            let spec = Pubspec::load(&manifest)?.0;
            pending.extend(spec.dependencies.into_keys());
            roots.push(manifest);
            roots.push(root.join("lib"));
            selected.insert(name, location);
        }
        let config = serde_json::to_vec(
            &serde_json::json!({"configVersion": 2, "packages": selected.into_values().collect::<Vec<_>>() }),
        )?;
        Ok(Self { config, roots })
    }

    fn identity(&self, run: &Direct, deadline: Instant) -> Result<String> {
        let sdk = &run.sdk;
        let mut hash = Fingerprint::new(deadline);
        for part in [
            CAPABILITIES.as_bytes(),
            std::env::consts::OS.as_bytes(),
            std::env::consts::ARCH.as_bytes(),
            sdk.root.as_os_str().as_encoded_bytes(),
            &self.config,
        ] {
            hash.part(part);
        }
        for path in [
            &sdk.dart,
            &sdk.runtime,
            &sdk.snapshot,
            &sdk.tester,
            &sdk.icu,
            &sdk.patched.join("platform_strong.dill"),
            &sdk.patched.join("vm_outline_strong.dill"),
        ]
        .into_iter()
        .chain(&sdk.versions)
        {
            let path = path
                .canonicalize()
                .with_context(|| format!("SDK artifact {} is unavailable", path.display()))?;
            ensure!(
                path.starts_with(&sdk.root) && path.is_file(),
                "SDK artifact is outside the selected SDK"
            );
            hash.file(&path)?;
        }
        for root in &self.roots {
            hash.tree(root)?;
        }
        Ok(hex_digest(hash.hash))
    }
}

struct Fingerprint {
    hash: Sha256,
    buffer: [u8; 65536],
    deadline: Instant,
}

impl Fingerprint {
    fn new(deadline: Instant) -> Self {
        Self {
            hash: Sha256::new(&SHA256),
            buffer: [0; 65536],
            deadline,
        }
    }

    fn part(&mut self, bytes: &[u8]) {
        self.hash.update(&(bytes.len() as u64).to_le_bytes());
        self.hash.update(bytes);
    }

    fn file(&mut self, path: &Path) -> Result<()> {
        let mut file = File::open(path)?;
        self.part(path.as_os_str().as_encoded_bytes());
        let len = file.metadata()?.len();
        self.hash.update(&len.to_le_bytes());
        let mut read = 0;
        loop {
            process::check(Some(self.deadline))?;
            let n = file.read(&mut self.buffer)?;
            if n == 0 {
                break;
            }
            read += n as u64;
            self.hash.update(&self.buffer[..n]);
        }
        ensure!(read == len, "SDK input changed during fingerprinting");
        Ok(())
    }

    fn tree(&mut self, path: &Path) -> Result<()> {
        process::check(Some(self.deadline))?;
        let ty = fs::symlink_metadata(path)?.file_type();
        if ty.is_file() {
            return self.file(path);
        }
        ensure!(
            ty.is_dir(),
            "unsupported SDK protocol package input: {}",
            path.display()
        );
        let mut entries = fs::read_dir(path)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_unstable();
        for path in entries {
            self.tree(&path)?;
        }
        Ok(())
    }
}

fn hex_digest(hash: Sha256) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = hash.finish();
    let bytes = digest.as_ref();
    let mut hex = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        hex.push(HEX[(byte >> 4) as usize] as char);
        hex.push(HEX[(byte & 15) as usize] as char);
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_matches_existing_proof_encoding() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sdk-artifact");
        let contents = vec![0xa5; 65536 + 13];
        fs::write(&file, &contents).unwrap();

        let path_bytes = file.as_os_str().as_encoded_bytes();
        let encoded = [
            5u64.to_le_bytes().as_slice(),
            b"probe",
            &(path_bytes.len() as u64).to_le_bytes(),
            path_bytes,
            &(contents.len() as u64).to_le_bytes(),
            &contents,
        ]
        .concat();
        let mut fingerprint = Fingerprint::new(Instant::now() + Duration::from_secs(25));
        fingerprint.part(b"probe");
        fingerprint.tree(dir.path()).unwrap();

        assert_eq!(hex_digest(fingerprint.hash), cache::sha256_hex(&encoded));
    }
}
