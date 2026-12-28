#[cfg(target_os = "macos")]
mod apple;

use super::{Evidence, SdkArtifacts, cache, hooks, process};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub(super) const MANIFEST: &str = "NativeAssetsManifest.json";
pub(super) const EMPTY_MANIFEST: &[u8] = br#"{"format-version":[1,0,0],"native-assets":{}}"#;
const VERSION: u32 = 1;

pub(super) struct Installation {
    pub(super) manifest: PathBuf,
    #[cfg(windows)]
    pub(super) libraries: PathBuf,
    _pin: cache::Pin,
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
struct LoaderManifest<'a> {
    format_version: [u8; 3],
    native_assets: BTreeMap<&'a str, BTreeMap<&'a str, Vec<String>>>,
}

#[derive(Deserialize, Serialize)]
struct Stamp {
    version: u32,
    basis: cache::Fingerprint,
    libraries: Vec<cache::Fingerprint>,
}

#[derive(Serialize)]
struct Library<'a> {
    source: &'a Path,
    name: &'a str,
    digest: cache::Fingerprint,
}

struct Plan<'a> {
    assets: &'a [hooks::Code],
    target: String,
    libraries: Vec<Library<'a>>,
}

impl<'a> Plan<'a> {
    fn new(assets: &'a [hooks::Code]) -> Result<Self> {
        let mut libraries = Vec::new();
        for hooks::Code { asset, digest } in assets {
            if asset.encoding["link_mode"]["type"] == "dynamic_loading_bundle" {
                let source = Path::new(asset.field("file").context("missing native library path")?);
                libraries.push(Library {
                    source,
                    name: basename(source)?,
                    digest: digest.context("missing validated raw native library digest")?,
                });
            }
        }
        Ok(Self {
            assets,
            target: format!("{}_{}", std::env::consts::OS, hooks::tester_arch()),
            libraries,
        })
    }

    fn manifest(&self, dir: &Path) -> Result<Vec<u8>> {
        if self.assets.is_empty() {
            return Ok(EMPTY_MANIFEST.to_vec());
        }
        let mut paths = BTreeMap::new();
        for hooks::Code { asset, .. } in self.assets {
            let id = asset.field("id").context("missing code asset ID")?;
            let mode = &asset.encoding["link_mode"];
            let path = match mode["type"].as_str() {
                Some("dynamic_loading_bundle") => {
                    let source =
                        Path::new(asset.field("file").context("missing native library path")?);
                    let path = dir.join(basename(source)?);
                    vec![
                        "absolute".into(),
                        path.to_str()
                            .context("non-UTF-8 installed library path")?
                            .into(),
                    ]
                }
                Some("dynamic_loading_system") => {
                    vec![
                        "system".into(),
                        mode["uri"]
                            .as_str()
                            .context("missing system library path")?
                            .into(),
                    ]
                }
                Some("dynamic_loading_process") => vec!["process".into()],
                Some("dynamic_loading_executable") => vec!["executable".into()],
                _ => anyhow::bail!("unsupported hook code asset link mode"),
            };
            ensure!(
                paths.insert(id, path).is_none(),
                "duplicate code asset ID {id:?}"
            );
        }
        Ok(serde_json::to_vec(&LoaderManifest {
            format_version: [1, 0, 0],
            native_assets: BTreeMap::from([(self.target.as_str(), paths)]),
        })?)
    }

    fn installed_digests(&self, dir: &Path) -> Result<Vec<cache::Fingerprint>> {
        ensure!(
            fs::symlink_metadata(dir)?.is_dir(),
            "invalid native library directory"
        );
        ensure!(
            fs::read_dir(dir)?.count() == self.libraries.len(),
            "unexpected native library directory contents"
        );
        self.libraries
            .iter()
            .map(|library| {
                let path = dir.join(library.name);
                ensure!(
                    fs::symlink_metadata(&path)?.is_file(),
                    "invalid installed native library {}",
                    path.display()
                );
                file_digest(&path)
            })
            .collect()
    }

    fn basis(&self, sdk: &SdkArtifacts, tools: Option<cache::Fingerprint>) -> Result<Sha256> {
        let mut digest = Sha256::new_with_prefix(serde_json::to_vec(&(
            VERSION,
            &self.target,
            &sdk.root,
            &self.libraries,
            tools,
        ))?);
        for file in &sdk.versions {
            digest.update(file_digest(file)?);
        }
        Ok(digest)
    }
}

pub(super) fn prepare(
    root: &Path,
    sdk: &SdkArtifacts,
    assets: &[hooks::Code],
    refresh: bool,
    verbose: bool,
    evidence: &Evidence,
) -> Result<Installation> {
    let scope = Sha256::digest(serde_json::to_vec(&sdk.root)?);
    let stage = root
        .join(".dart_tool/flux_test/bundles/native")
        .join(format!("{scope:x}"));
    let _writer = cache::writer(&stage)?;
    let stage = stage.canonicalize()?;
    let plan = Plan::new(assets)?;
    #[cfg(target_os = "macos")]
    let tools = (!plan.libraries.is_empty())
        .then(|| apple::Tools::discover(root, &stage))
        .transpose()?;
    #[cfg(target_os = "macos")]
    let tool_id = tools.as_ref().map(|tools| tools.identity);
    #[cfg(not(target_os = "macos"))]
    let tool_id = None;
    let basis = plan.basis(sdk, tool_id)?;

    if !refresh
        && let Some(dir) = cache::current_path(&stage)
        && let Ok(installed) = reuse(&stage, &dir, &plan, &basis)
    {
        process::check(None)?;
        if verbose {
            eprintln!("flux: Flutter native installation cache hit");
        }
        evidence.cache("native", "hit");
        return Ok(installed);
    }
    evidence.cache_miss("native", refresh);

    // Mach-O load commands contain these absolute paths; publish only the pointer.
    let generation = cache::generation(&stage)?;
    let dir = generation.path();
    let libraries = dir.join("libraries");
    fs::create_dir(&libraries)?;
    let manifest = plan.manifest(&libraries)?;
    #[cfg(target_os = "macos")]
    if let Some(tools) = tools {
        tools.install(root, dir, &libraries, &plan.libraries)?;
        ensure!(
            apple::Tools::discover(root, &stage)?.identity == tools.identity,
            "Apple native installation tools changed during preparation"
        );
    }
    #[cfg(not(target_os = "macos"))]
    for library in &plan.libraries {
        process::check(None)?;
        let destination = libraries.join(library.name);
        ensure!(
            !destination.try_exists()?,
            "conflicting native library destination {}",
            destination.display()
        );
        fs::copy(library.source, &destination)
            .with_context(|| format!("installing native library {}", library.source.display()))?;
    }
    let installed = plan.installed_digests(&libraries)?;
    for (library, content) in plan.libraries.iter().zip(&installed) {
        ensure!(
            if cfg!(target_os = "macos") {
                file_digest(library.source)? == library.digest
            } else {
                *content == library.digest
            },
            "native library changed while installing {}",
            library.source.display()
        );
    }
    let stamp = |basis| generation_basis(basis, dir, &manifest);
    let before = stamp(basis);
    ensure!(
        before == stamp(plan.basis(sdk, tool_id)?),
        "SDK changed while installing native libraries"
    );
    fs::write(dir.join(MANIFEST), &manifest)?;
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec(&Stamp {
            version: VERSION,
            basis: before,
            libraries: installed,
        })?,
    )?;
    let installed = pin(&stage, dir)?;
    cache::publish(&stage, generation)?;
    if verbose {
        eprintln!("flux: prepared Flutter native installation");
    }
    Ok(installed)
}

fn reuse(stage: &Path, dir: &Path, plan: &Plan<'_>, basis: &Sha256) -> Result<Installation> {
    let stamp = dir.join("manifest.json");
    ensure!(
        fs::symlink_metadata(&stamp)?.is_file(),
        "invalid native installation stamp"
    );
    let stamp: Stamp = serde_json::from_slice(&fs::read(stamp)?)?;
    let libraries = dir.join("libraries");
    let manifest = plan.manifest(&libraries)?;
    ensure!(
        stamp.version == VERSION
            && stamp.basis == generation_basis(basis.clone(), dir, &manifest)
            && fs::symlink_metadata(dir.join(MANIFEST))?.is_file()
            && fs::read(dir.join(MANIFEST))? == manifest
            && plan.installed_digests(&libraries)? == stamp.libraries,
        "invalid native installation"
    );
    pin(stage, dir)
}

fn generation_basis(mut digest: Sha256, dir: &Path, manifest: &[u8]) -> cache::Fingerprint {
    digest.update(dir.as_os_str().as_encoded_bytes());
    digest.update([0]);
    digest.update(manifest);
    digest.finalize().into()
}

fn pin(stage: &Path, dir: &Path) -> Result<Installation> {
    Ok(Installation {
        manifest: dir.join(MANIFEST),
        #[cfg(windows)]
        libraries: dir.join("libraries"),
        _pin: cache::Pin::acquire(stage, dir)?,
    })
}

fn file_digest(path: &Path) -> Result<cache::Fingerprint> {
    ensure!(
        fs::metadata(path)?.is_file(),
        "not a regular file: {}",
        path.display()
    );
    cache::hash_file(path)
}

fn basename(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(|name| name.to_str())
        .context("invalid native library basename")
}
