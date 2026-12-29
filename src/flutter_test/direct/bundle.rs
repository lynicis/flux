pub(super) mod cache;
mod native;
mod shader;

use super::{SdkArtifacts, evidence::Evidence, hooks, process};
use crate::package_config::{GraphPackage, PackageGraph, TestPackages};
use anyhow::{Context, Result, ensure};
use flate2::{Compression, write::GzEncoder};
use serde::{Deserialize, Serialize};
use serde_norway::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, Metadata};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::{borrow::Cow, cmp::Ordering};
use url::Url;

const MATERIAL: &str = "fonts/MaterialIcons-Regular.otf";
const SEPARATOR: &str = concat!(
    "\n",
    "--------------------------------------------------------------------------------",
    "\n"
);

#[derive(Debug)]
pub(in crate::flutter_test) struct Unsupported(pub(super) &'static str);

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Unsupported {}

pub(super) struct Bundle {
    pub(super) assets: PathBuf,
    pub(super) font_config: PathBuf,
    _pin: Option<cache::Pin>,
    _private: Option<tempfile::TempDir>,
    native: Option<native::Installation>,
}

impl Bundle {
    pub(super) fn probe(dir: &Path, sdk: &SdkArtifacts) -> Result<Self> {
        let outputs = Inventory::default().outputs(sdk, None, None)?;
        for (key, output) in outputs {
            let path = dir.join(key);
            fs::create_dir_all(path.parent().context("asset output has no parent")?)?;
            output.write(&path)?;
        }
        Ok(Self {
            assets: dir.join("bundle"),
            font_config: dir.join("fonts.conf"),
            _pin: None,
            _private: None,
            native: None,
        })
    }

    #[cfg(windows)]
    pub(super) fn worker_path(&self) -> Result<Option<std::ffi::OsString>> {
        let Some(native) = &self.native else {
            return Ok(None);
        };
        let inherited = std::env::var_os("PATH");
        Ok(Some(
            std::env::join_paths(
                std::iter::once(native.libraries.clone()).chain(
                    inherited
                        .as_ref()
                        .into_iter()
                        .flat_map(std::env::split_paths),
                ),
            )
            .context("setting native library search path for flutter_tester")?,
        ))
    }

    pub(super) fn prepare(
        root: &Path,
        sdk: &SdkArtifacts,
        packages: &TestPackages,
        flavor: Option<&str>,
        refresh: bool,
        verbose: bool,
        evidence: &Evidence,
    ) -> Result<Self> {
        let scope = serde_json::to_vec(&(&sdk.root, flavor))?;
        let scope = format!("{:x}", Sha256::digest(scope));
        let cache = root.join(".dart_tool/flux_test/bundles/assets").join(scope);
        cache::prepare(&cache, refresh, verbose, evidence, || {
            let mut inventory = Inventory::discover(root, sdk, &packages.roots, flavor)?;
            // Shader tool incompatibility must be known before any build hook can run.
            let compiler = inventory.admit_shaders(root, sdk, refresh, verbose)?;
            let hooks = {
                let _phase = evidence.phase("hooks");
                hooks::Hooks::prepare(root, sdk, packages, refresh, verbose, evidence)?
            };
            inventory.add_hook_data(&hooks.data)?;
            let native = {
                let _phase = evidence.phase("native");
                native::prepare(root, sdk, &hooks.native, refresh, verbose, evidence)
                    .context("installing Flutter native assets")?
            };
            inventory
                .outputs(sdk, compiler, Some(&native.manifest))
                .map(|outputs| (outputs, hooks, native))
        })
    }
}

enum Output {
    File(PathBuf),
    Bytes(Vec<u8>),
    Notices(String),
    Shader(shader::Shader),
}

impl Output {
    fn write(&self, path: &Path) -> Result<()> {
        match self {
            Self::File(source) => {
                fs::copy(source, path)
                    .with_context(|| format!("copying asset {}", source.display()))?;
            }
            Self::Bytes(bytes) => fs::write(path, bytes)?,
            Self::Shader(shader) => shader.compile(path)?,
            Self::Notices(text) => {
                let mut compressed = GzEncoder::new(fs::File::create(path)?, Compression::best());
                for chunk in text.as_bytes().chunks(64 * 1024) {
                    process::check(None)?;
                    compressed.write_all(chunk)?;
                }
                compressed.finish()?;
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Inventory {
    files: BTreeMap<String, FileAsset>,
    variants: BTreeMap<String, Vec<String>>,
    fonts: Vec<Family>,
    notices: String,
    material: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Regular,
    Font,
    Shader,
}

struct FileAsset {
    path: PathBuf,
    kind: Kind,
    transformed: bool,
}

#[derive(Serialize)]
struct Family {
    family: String,
    fonts: Vec<Face>,
}

#[derive(Serialize)]
struct Face {
    #[serde(skip_serializing_if = "Option::is_none")]
    weight: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    style: Option<String>,
    asset: String,
}

#[derive(Deserialize)]
struct PackageConfig {
    packages: Vec<Location>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Location {
    name: String,
    root_uri: String,
    #[serde(default)]
    package_uri: String,
}

struct PackageLocation {
    root: Url,
    lib: Url,
}

type Locations = HashMap<String, PackageLocation>;

fn locations(tool: &Path) -> Result<Locations> {
    let base = Url::from_directory_path(tool)
        .ok()
        .context("invalid package config directory")?;
    let config: PackageConfig =
        serde_json::from_slice(&fs::read(tool.join("package_config.json"))?)?;
    config
        .packages
        .into_iter()
        .map(|loc| {
            let mut root = base.join(&loc.root_uri)?;
            if !root.path().ends_with('/')
                && let Ok(mut segments) = root.path_segments_mut()
            {
                segments.push("");
            }
            let mut lib = if loc.package_uri.is_empty() {
                root.clone()
            } else {
                root.join(&loc.package_uri)?
            };
            if !lib.path().ends_with('/')
                && let Ok(mut segments) = lib.path_segments_mut()
            {
                segments.push("");
            }
            Ok((loc.name, PackageLocation { root, lib }))
        })
        .collect()
}

impl Inventory {
    fn discover(
        root: &Path,
        sdk: &SdkArtifacts,
        closure: &BTreeMap<String, PathBuf>,
        flavor: Option<&str>,
    ) -> Result<Self> {
        let tool = root.join(".dart_tool");
        let locations = locations(&tool)?;
        let graph: PackageGraph =
            serde_json::from_slice(&fs::read(tool.join("package_graph.json"))?)?;
        let name = graph.roots.first().context("missing project package")?;
        let edges: HashMap<_, _> = graph
            .packages
            .iter()
            .map(|item| (item.name.as_str(), item))
            .collect();
        let mut pending = vec![name.as_str()];
        let mut seen = BTreeSet::new();
        let mut extra = Vec::new();
        let mut inventory = Self::default();
        while let Some(package) = pending.pop() {
            process::check(None)?;
            if !seen.insert(package) {
                continue;
            }
            let GraphPackage {
                dependencies,
                dev_dependencies,
                ..
            } = edges.get(package).context("missing package graph entry")?;
            pending.extend(dependencies.iter().map(String::as_str));
            let primary = package == name;
            if primary {
                pending.extend(dev_dependencies.iter().map(String::as_str));
            }
            let location = locations.get(package).context("missing package location")?;
            let validated_root = closure
                .get(package)
                .context("package graph changed during preparation")?;
            ensure!(
                file_path(&location.root)?.canonicalize()? == *validated_root,
                "package {package} changed location during preparation"
            );
            let spec = if primary {
                root.join("pubspec.yaml")
            } else {
                file_path(&location.lib.join("../pubspec.yaml")?)?
            };
            let yaml: Value = serde_norway::from_slice(&fs::read(&spec)?)?;
            let flutter = &yaml["flutter"];
            ensure!(
                flutter.is_null() || flutter.is_mapping(),
                "expected a flutter map"
            );
            let ctx = Package {
                name: (!primary).then_some(package),
                base: spec.parent().context("pubspec has no parent directory")?,
                locations: &locations,
                flavor,
            };
            inventory.add_package(&ctx, flutter).with_context(|| {
                format!("reading Test Bundle declarations in {}", spec.display())
            })?;
            for license in strings(&flutter["licenses"], "licenses")? {
                let uri = location.root.join(license)?;
                let declared = file_path(&uri)?;
                if !primary {
                    ensure!(
                        declared.canonicalize()?.starts_with(validated_root),
                        "license {license:?} escapes package {package}"
                    );
                }
                extra.push(declared);
            }
        }
        ensure!(
            seen.len() == closure.len(),
            "package graph changed during preparation"
        );
        inventory.notices = notices(&locations, extra)?;
        // The generated manifests replace pubspec file entries before transformations.
        for key in ["AssetManifest.bin", "FontManifest.json", "NOTICES.Z"] {
            inventory.files.remove(key);
        }
        // The physical outputs, not merely declarations, decide if a transformer would run.
        if inventory
            .files
            .values()
            .any(|entry| entry.transformed && entry.kind != Kind::Font)
        {
            return Err(Unsupported("effective asset transformers require Flutter").into());
        }
        for (directory, file) in [
            ("material/shaders", "ink_sparkle.frag"),
            ("widgets/shaders", "stretch_effect.frag"),
        ] {
            let key = format!("shaders/{file}");
            let directory = sdk.root.join("packages/flutter/lib/src").join(directory);
            if !inventory.files.contains_key(&key)
                && metadata(&directory)?.is_some_and(|meta| meta.is_dir())
            {
                inventory.add_entry(key, &directory.join(file), Kind::Shader, false);
            }
        }
        if inventory.material && !inventory.files.contains_key(MATERIAL) {
            let font = sdk
                .root
                .join("bin/cache/artifacts/material_fonts/MaterialIcons-Regular.otf");
            if !metadata(&font)?.is_some_and(|meta| meta.is_file()) {
                return Err(Unsupported("SDK Material Icons font is unavailable").into());
            }
            inventory.add_entry(MATERIAL.into(), &font, Kind::Font, false);
        }
        Ok(inventory)
    }

    fn add_package(&mut self, package: &Package<'_>, flutter: &Value) -> Result<()> {
        let declared = declarations(&flutter["assets"])?;
        let shaders = declarations(&flutter["shaders"])?;
        for shader in &shaders {
            ensure!(
                declared.iter().all(|asset| asset.escaped != shader.escaped
                    && !(asset.directory() && shader.escaped.starts_with(&asset.escaped))),
                "shader {:?} is also declared as an asset",
                shader.escaped
            );
        }
        let mut mains = AssetMains::discover(
            package,
            declared
                .into_iter()
                .map(|decl| (decl, Kind::Regular))
                .chain(shaders.into_iter().map(|decl| (decl, Kind::Shader))),
        )?;
        if !flutter["uses-material-design"].is_null() {
            let material = flutter["uses-material-design"]
                .as_bool()
                .context("uses-material-design must be a boolean")?;
            if material && package.name.is_none() {
                self.material = true;
                self.fonts.push(Family {
                    family: "MaterialIcons".into(),
                    fonts: vec![Face {
                        weight: None,
                        style: None,
                        asset: MATERIAL.into(),
                    }],
                });
            }
        }
        self.add_fonts(package, flutter, &mut mains)?;
        if package.name.is_none() {
            let mut components = Vec::new();
            for component in sequence(&flutter["deferred-components"], "deferred-components")? {
                let name = component["name"]
                    .as_str()
                    .context("deferred component requires a name")?;
                let assets = AssetMains::discover(
                    package,
                    declarations(&component["assets"])?
                        .into_iter()
                        .map(|decl| (decl, Kind::Regular)),
                )?;
                if let Some((_, previous)) = components.iter_mut().find(|(key, _)| *key == name) {
                    *previous = assets;
                } else {
                    components.push((name, assets));
                }
            }
            // Flutter replaces matching ordinary entries in place; new entries follow fonts.
            for (_, assets) in components {
                for main in assets.ordered {
                    mains.insert(main, false)?;
                }
            }
        }
        self.add_assets(package, mains.ordered)
    }

    fn add_fonts(
        &mut self,
        package: &Package<'_>,
        flutter: &Value,
        mains: &mut AssetMains,
    ) -> Result<()> {
        let Some(families) = flutter.get("fonts") else {
            return Ok(());
        };
        for family in families
            .as_sequence()
            .context("expected a list for font families")?
        {
            let fields = family.as_mapping().context("expected a font family map")?;
            for key in fields.keys() {
                ensure!(
                    matches!(key.as_str(), Some("family" | "fonts")),
                    "unexpected font family key {key:?}"
                );
            }
            let name = (!family["family"].is_null())
                .then(|| {
                    family["family"]
                        .as_str()
                        .context("font family must be a string")
                })
                .transpose()?;
            let mut fonts = Vec::new();
            for face in sequence(&family["fonts"], "font faces")? {
                let fields = face.as_mapping().context("expected a font face map")?;
                let (mut asset, mut weight, mut style) = (None, None, None);
                for (key, value) in fields {
                    match key.as_str() {
                        Some("asset") => {
                            asset = Some(value.as_str().context("font asset must be a string")?);
                        }
                        Some("weight") => {
                            weight = Some(
                                value
                                    .as_i64()
                                    .filter(|weight| {
                                        (100..=900).contains(weight) && weight % 100 == 0
                                    })
                                    .context("invalid font weight")?,
                            );
                        }
                        Some("style") => {
                            style = Some(
                                value
                                    .as_str()
                                    .filter(|style| matches!(*style, "italic" | "normal"))
                                    .context("invalid font style")?,
                            );
                        }
                        _ => anyhow::bail!("unexpected font face key {key:?}"),
                    }
                }
                if let (Some(asset), Some(_)) = (asset, name) {
                    let (path, key, package_prefix) =
                        package.resolve(&escaped_path(asset, false)?, false)?;
                    fonts.push(Face {
                        weight,
                        style: style.map(str::to_owned),
                        asset: key.clone(),
                    });
                    mains.insert(
                        MainAsset {
                            key,
                            path,
                            kind: Kind::Font,
                            package_prefix,
                            flavors: BTreeSet::new(),
                            platforms: BTreeSet::new(),
                            transformed: false,
                        },
                        false,
                    )?;
                }
            }
            if let Some(name) = name
                && !fonts.is_empty()
            {
                let family = package.name.map_or_else(
                    || name.to_owned(),
                    |package| format!("packages/{package}/{name}"),
                );
                self.fonts.push(Family { family, fonts });
            }
        }
        Ok(())
    }

    fn add_assets(&mut self, package: &Package<'_>, mains: Vec<MainAsset>) -> Result<()> {
        let mut variant_dirs = HashMap::<PathBuf, Vec<(String, PathBuf)>>::new();
        for main in mains {
            process::check(None)?;
            if !main.flavors.is_empty() && !package.flavor.is_some_and(|f| main.flavors.contains(f))
            {
                continue;
            }
            if main.kind == Kind::Font {
                ensure!(
                    metadata(&main.path)?.is_some_and(|meta| meta.is_file()),
                    "missing font asset {}",
                    main.path.display()
                );
                self.add_entry(main.key.clone(), &main.path, main.kind, false);
                self.variants.insert(main.key.clone(), vec![main.key]);
                continue;
            }
            let mut keys = Vec::new();
            let path = &main.path;
            // Flutter enumerates the base with the variants, using the filesystem URI spelling.
            // If the declaration spelled that URI differently, its key is added first.
            let filesystem_key = main.filesystem_key()?;
            if metadata(path)?.is_some_and(|meta| meta.is_file()) {
                self.add_entry(main.key.clone(), path, main.kind, main.transformed);
                keys.push(main.key.clone());
                if filesystem_key != main.key {
                    self.add_entry(
                        filesystem_key.to_string(),
                        path,
                        main.kind,
                        main.transformed,
                    );
                    keys.push(filesystem_key.to_string());
                }
            }
            let parent = path.parent().context("asset has no parent directory")?;
            let filename = path.file_name().context("asset has no filename")?;
            if !variant_dirs.contains_key(parent) {
                let mut dirs = Vec::new();
                for entry in read_dir(parent)? {
                    let entry = entry?;
                    let name = entry.file_name();
                    if let Some(name) = name.to_str()
                        && scale(name).is_some()
                        && metadata(&entry.path())?.is_some_and(|meta| meta.is_dir())
                    {
                        dirs.push((encode_path(name, false), entry.path()));
                    }
                }
                variant_dirs.insert(parent.to_owned(), dirs);
            }
            let (prefix, name) = filesystem_key
                .rfind('/')
                .map_or(("", filesystem_key.as_ref()), |index| {
                    filesystem_key.split_at(index + 1)
                });
            // The variant directory makes a scheme-like filename safe without escaping its colon.
            let escaped_colon = name.split_once("%3A");
            for (directory, base) in &variant_dirs[parent] {
                let variant = base.join(filename);
                if metadata(&variant)?.is_some_and(|meta| meta.is_file()) {
                    let key = match escaped_colon {
                        Some((before, after)) => format!("{prefix}{directory}/{before}:{after}"),
                        None => format!("{prefix}{directory}/{name}"),
                    };
                    self.add_entry(key.clone(), &variant, main.kind, main.transformed);
                    keys.push(key);
                }
            }
            ensure!(
                !keys.is_empty(),
                "no file or variants found for asset {}",
                path.display()
            );
            self.variants.insert(main.key, keys);
        }
        Ok(())
    }

    fn add_entry(&mut self, key: String, path: &Path, kind: Kind, transformed: bool) {
        if !self
            .files
            .get(&key)
            .is_some_and(|old| old.transformed == transformed)
        {
            self.files.insert(
                key,
                FileAsset {
                    path: path.to_owned(),
                    kind,
                    transformed,
                },
            );
        }
    }

    fn admit_shaders(
        &self,
        root: &Path,
        sdk: &SdkArtifacts,
        refresh: bool,
        verbose: bool,
    ) -> Result<Option<Rc<shader::Compiler>>> {
        self.files
            .values()
            .any(|entry| entry.kind == Kind::Shader)
            .then(|| {
                shader::Compiler::admit(root, sdk, refresh, verbose)
                    .context(Unsupported("SDK shader capability probe failed"))
                    .map(Rc::new)
            })
            .transpose()
    }

    fn add_hook_data(&mut self, data: &[hooks::HookData]) -> Result<()> {
        for asset in data {
            let key = &asset.key;
            ensure!(
                !self.files.contains_key(key) && !self.variants.contains_key(key),
                "hook data asset {key:?} conflicts with a pubspec asset"
            );
            self.add_entry(key.clone(), &asset.file, Kind::Regular, false);
            self.variants.insert(key.clone(), vec![key.clone()]);
        }
        Ok(())
    }

    fn outputs(
        self,
        sdk: &SdkArtifacts,
        compiler: Option<Rc<shader::Compiler>>,
        native_manifest: Option<&Path>,
    ) -> Result<BTreeMap<String, Output>> {
        let mut outputs = BTreeMap::new();
        for (key, entry) in self.files {
            let output = match entry.kind {
                Kind::Shader => Output::Shader(shader::Shader::new(
                    Rc::clone(compiler.as_ref().context("missing shader compiler")?),
                    entry.path,
                )),
                Kind::Regular | Kind::Font => Output::File(entry.path),
            };
            outputs.insert(format!("bundle/{key}"), output);
        }
        let font_dir = sdk.root.join("bin/cache/artifacts");
        let font_dir = font_dir
            .to_str()
            .context("non-UTF-8 SDK path")?
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let font_config = format!(
            "<fontconfig><dir>{font_dir}</dir><cachedir>/var/cache/fontconfig</cachedir></fontconfig>\n"
        );
        outputs.extend([
            (
                "bundle/AssetManifest.bin".into(),
                Output::Bytes(encode_manifest(self.variants)?),
            ),
            (
                "bundle/FontManifest.json".into(),
                Output::Bytes(serde_json::to_vec(&self.fonts)?),
            ),
            ("bundle/NOTICES.Z".into(), Output::Notices(self.notices)),
            (
                format!("bundle/{}", native::MANIFEST),
                native_manifest.map_or_else(
                    || Output::Bytes(native::EMPTY_MANIFEST.to_vec()),
                    |source| Output::File(source.to_owned()),
                ),
            ),
            ("fonts.conf".into(), Output::Bytes(font_config.into_bytes())),
        ]);
        Ok(outputs)
    }
}

struct Package<'a> {
    name: Option<&'a str>,
    base: &'a Path,
    locations: &'a Locations,
    flavor: Option<&'a str>,
}

impl Package<'_> {
    fn resolve(&self, key: &str, directory: bool) -> Result<(PathBuf, String, Option<usize>)> {
        let relative = decode_path(key)?;
        ensure!(
            (directory && relative == "./")
                || Path::new(&relative)
                    .components()
                    .all(|component| matches!(component, std::path::Component::Normal(_))),
            "invalid relative asset path {relative:?}"
        );
        let local = self.base.join(&relative);
        if let Some((name, subpath)) = key
            .strip_prefix("packages/")
            .and_then(|tail| tail.split_once('/'))
            && !metadata(&local)?.is_some_and(|meta| {
                if directory {
                    meta.is_dir()
                } else {
                    meta.is_file()
                }
            })
            && let Some(location) = self.locations.get(name)
            && location.lib.scheme() == "file"
        {
            let prefix = key.len() - subpath.len();
            // A colon belongs to the filename, not a new scheme.
            let subpath = if subpath
                .split('/')
                .next()
                .is_some_and(|first| first.contains(':'))
            {
                Cow::Owned(format!("./{subpath}"))
            } else {
                Cow::Borrowed(subpath)
            };
            return Ok((
                file_path(&location.lib.join(&subpath)?)?,
                key.to_owned(),
                Some(prefix),
            ));
        }
        let key = self.name.map_or_else(
            || key.to_owned(),
            |name| {
                format!(
                    "packages/{name}/{}",
                    encode_path(relative.strip_prefix("./").unwrap_or(&relative), false)
                )
            },
        );
        Ok((local, key, None))
    }
}

struct Declaration {
    escaped: String,
    flavors: BTreeSet<String>,
    platforms: BTreeSet<String>,
    transformed: bool,
}

impl Declaration {
    fn directory(&self) -> bool {
        self.escaped.ends_with('/')
    }
}

struct MainAsset {
    key: String,
    path: PathBuf,
    kind: Kind,
    package_prefix: Option<usize>,
    flavors: BTreeSet<String>,
    platforms: BTreeSet<String>,
    transformed: bool,
}

impl MainAsset {
    fn filesystem_key(&self) -> Result<Cow<'_, str>> {
        let relative = &self.key[self.package_prefix.unwrap_or(0)..];
        if !relative.contains('%') && scheme_colon(relative).is_none() {
            return Ok(Cow::Borrowed(&self.key));
        }
        let canonical = encode_relative(&decode_path(relative)?, false);
        // Flutter can only attach the package prefix if its normalized relative URI
        // occurs verbatim in the declared key. Otherwise it emits the variant unprefixed.
        if self.package_prefix.is_some() && canonical == relative {
            Ok(Cow::Borrowed(&self.key))
        } else {
            Ok(Cow::Owned(canonical))
        }
    }
}

#[derive(Default)]
struct AssetMains {
    ordered: Vec<MainAsset>,
    by_key: HashMap<String, Vec<usize>>,
}

impl AssetMains {
    fn discover(
        package: &Package<'_>,
        declarations: impl Iterator<Item = (Declaration, Kind)>,
    ) -> Result<Self> {
        let mut mains = Self::default();
        for (decl, kind) in declarations {
            process::check(None)?;
            let directory = kind == Kind::Regular && decl.directory();
            let (path, key, package_prefix) = package.resolve(&decl.escaped, directory)?;
            let mut add = |key, path| {
                mains.insert(
                    MainAsset {
                        key,
                        path,
                        kind,
                        package_prefix,
                        flavors: decl.flavors.clone(),
                        platforms: decl.platforms.clone(),
                        transformed: decl.transformed,
                    },
                    true,
                )
            };
            if directory {
                let prefix = decode_path(key.strip_prefix("./").unwrap_or(&key))?;
                for entry in read_dir(&path)? {
                    process::check(None)?;
                    let entry = entry?;
                    let path = entry.path();
                    if metadata(&path)?.is_some_and(|meta| meta.is_file()) {
                        let basename = entry.file_name();
                        let basename = basename.to_str().context("non-UTF-8 asset name")?;
                        let key = encode_relative(&format!("{prefix}{basename}"), false);
                        add(key, path)?;
                    }
                }
            } else {
                add(key, path)?;
            }
        }
        Ok(mains)
    }

    fn insert(&mut self, main: MainAsset, check_flavor: bool) -> Result<()> {
        let indices = self.by_key.entry(main.key.clone()).or_default();
        for &index in indices.iter() {
            let entry = &mut self.ordered[index];
            if entry.flavors != main.flavors {
                ensure!(
                    !check_flavor,
                    "multiple declarations include asset {:?} with different flavors",
                    main.key
                );
                continue;
            }
            if entry.platforms == main.platforms
                && entry.path == main.path
                && entry.kind == main.kind
            {
                entry.transformed = main.transformed;
                return Ok(());
            }
        }
        indices.push(self.ordered.len());
        self.ordered.push(main);
        Ok(())
    }
}

fn declarations(section: &Value) -> Result<Vec<Declaration>> {
    let mut entries = Vec::new();
    for value in sequence(section, "assets or shaders")? {
        let (path, literal) = if let Some(path) = value.as_str() {
            (path, false)
        } else {
            let map = value
                .as_mapping()
                .context("expected an asset path or map")?;
            if map.is_empty() {
                continue;
            }
            (
                value["path"]
                    .as_str()
                    .context("asset map requires a string path")?,
                true,
            )
        };
        let flavors = strings(&value["flavors"], "asset flavors")?;
        let platforms = strings(&value["platforms"], "asset platforms")?;
        ensure!(
            platforms.iter().all(|p| matches!(
                *p,
                "android" | "ios" | "linux" | "macos" | "web" | "windows"
            )),
            "invalid asset platform"
        );
        let transformers = sequence(&value["transformers"], "asset transformers")?;
        for transformer in transformers {
            ensure!(
                transformer["package"]
                    .as_str()
                    .is_some_and(|name| !name.is_empty()),
                "asset transformer requires a package name"
            );
            strings(&transformer["args"], "transformer arguments")?;
        }
        entries.push(Declaration {
            escaped: escaped_path(path, literal)?,
            flavors: flavors.into_iter().map(str::to_owned).collect(),
            platforms: platforms.into_iter().map(str::to_owned).collect(),
            transformed: !transformers.is_empty(),
        });
    }
    Ok(entries)
}

fn sequence<'a>(value: &'a Value, field: &str) -> Result<&'a [Value]> {
    if value.is_null() {
        return Ok(&[]);
    }
    value
        .as_sequence()
        .map(Vec::as_slice)
        .with_context(|| format!("expected a list for {field}"))
}

fn strings<'a>(value: &'a Value, field: &str) -> Result<Vec<&'a str>> {
    sequence(value, field)?
        .iter()
        .map(|value| {
            value
                .as_str()
                .with_context(|| format!("expected a string in {field}"))
        })
        .collect()
}

fn metadata(path: &Path) -> Result<Option<Metadata>> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error).with_context(|| format!("reading asset path {}", path.display())),
    }
}

fn read_dir(path: &Path) -> Result<impl Iterator<Item = io::Result<fs::DirEntry>>> {
    match fs::read_dir(path) {
        Ok(entries) => Ok(Some(entries)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => {
            Err(error).with_context(|| format!("listing asset directory {}", path.display()))
        }
    }
    .map(|entries| entries.into_iter().flatten())
}

fn file_path(uri: &Url) -> Result<PathBuf> {
    uri.to_file_path()
        .ok()
        .with_context(|| format!("invalid file location {uri}"))
}

fn escaped_path(path: &str, literal: bool) -> Result<String> {
    ensure!(!path.is_empty(), "empty asset path");
    let path = if !literal && path.contains('\\') {
        Cow::Owned(path.replace('\\', "/"))
    } else {
        Cow::Borrowed(path)
    };
    if !literal {
        ensure!(
            !path.contains(['#', '?'])
                && !path
                    .split('/')
                    .next()
                    .is_some_and(|first| first.contains(':')),
            "invalid relative asset URI {path:?}"
        );
    }
    let escaped = encode_relative(&path, !literal);
    let decoded = decode_path(&escaped)?;
    ensure!(
        !decoded.starts_with('/')
            && !decoded.contains('\0')
            && (!cfg!(windows) || !decoded.contains('\\')),
        "invalid relative asset path {path:?}"
    );
    let mut normalized = Vec::new();
    for component in escaped.split('/') {
        match component {
            "." => {}
            ".." => {
                ensure!(
                    normalized.pop().is_some(),
                    "asset path escapes its bundle: {path:?}"
                );
            }
            _ => normalized.push(component),
        }
    }
    if normalized == [""] && escaped.ends_with('/') {
        return Ok("./".into());
    }
    ensure!(
        !normalized.is_empty() && !normalized[0].is_empty(),
        "invalid relative asset path {path:?}"
    );
    Ok(escape_first_colon(normalized.join("/")))
}

pub(super) fn hook_data_key(package: &str, name: &str) -> Result<String> {
    let encoded = encode_path(name, true);
    ensure!(
        !name.contains(['?', '#']) && hooks::valid_asset_name(&decode_path(&encoded)?),
        "invalid hook data asset name {name:?}"
    );
    Ok(format!("packages/{package}/{encoded}"))
}

fn encode_relative(path: &str, uri: bool) -> String {
    escape_first_colon(encode_path(path, uri))
}

fn escape_first_colon(mut path: String) -> String {
    if let Some(colon) = scheme_colon(&path) {
        path.replace_range(colon..colon + 1, "%3A");
    }
    path
}

fn scheme_colon(path: &str) -> Option<usize> {
    let end = path.find([':', '/'])?;
    let (first, rest) = path.as_bytes()[..end].split_first()?;
    (path.as_bytes()[end] == b':'
        && first.is_ascii_alphabetic()
        && rest
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(byte)))
    .then_some(end)
}

fn unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-._~".contains(&byte)
}

fn encode_path(path: &str, uri: bool) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::new();
    let mut bytes = path.as_bytes().iter();
    while let Some(&byte) = bytes.next() {
        if unreserved(byte) || b"/!$&'()*+,;=:@".contains(&byte) {
            encoded.push(char::from(byte));
        } else if byte == b'%'
            && uri
            && let Some(value) = hex_byte(bytes.as_slice())
        {
            bytes.next();
            bytes.next();
            if unreserved(value) {
                encoded.push(char::from(value));
            } else {
                let _ = write!(encoded, "%{value:02X}");
            }
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn hex_byte(bytes: &[u8]) -> Option<u8> {
    Some(
        (u8::try_from(char::from(*bytes.first()?).to_digit(16)?).ok()? << 4)
            | u8::try_from(char::from(*bytes.get(1)?).to_digit(16)?).ok()?,
    )
}

fn decode_path(path: &str) -> Result<String> {
    let mut decoded = Vec::with_capacity(path.len());
    let mut bytes = path.as_bytes().iter();
    while let Some(&byte) = bytes.next() {
        if byte == b'%' {
            let value = hex_byte(bytes.as_slice()).context("invalid escaped asset path")?;
            ensure!(
                value != b'/',
                "encoded slash is not a valid asset path segment"
            );
            decoded.push(value);
            bytes.next();
            bytes.next();
        } else {
            decoded.push(byte);
        }
    }
    Ok(String::from_utf8(decoded)?)
}

fn scale(directory: &str) -> Option<f64> {
    let prefix = directory.strip_suffix('x')?;
    let digits = |byte: char| !byte.is_ascii_digit();
    let text = if let Some((integral, decimal)) = prefix.rsplit_once('.')
        && decimal.chars().all(|c| c.is_ascii_digit())
        && let value = integral.rsplit(digits).next()?
        && !value.is_empty()
    {
        &prefix[integral.len() - value.len()..]
    } else {
        prefix.rsplit(digits).next()?
    };
    text.parse().ok()
}

fn dart_order(left: &str, right: &str) -> Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

fn notices(locations: &Locations, extra: Vec<PathBuf>) -> Result<String> {
    let mut grouped = BTreeMap::<String, BTreeSet<String>>::new();
    for (name, location) in locations {
        process::check(None)?;
        if location.lib.scheme() != "file" {
            continue;
        }
        let preferred = file_path(&location.lib.join("../NOTICES")?)?;
        let file = if metadata(&preferred)?.is_some_and(|meta| meta.is_file()) {
            preferred
        } else {
            let alternative = file_path(&location.lib.join("../LICENSE")?)?;
            if !metadata(&alternative)?.is_some_and(|meta| meta.is_file()) {
                continue;
            }
            alternative
        };
        let text =
            fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let multipart = text.contains(SEPARATOR);
        for part in text.split(SEPARATOR) {
            if multipart && let Some((names, body)) = part.split_once("\n\n") {
                grouped
                    .entry(body.to_owned())
                    .or_default()
                    .extend(names.split('\n').map(str::to_owned));
            } else {
                grouped
                    .entry(part.to_owned())
                    .or_default()
                    .insert(name.clone());
            }
        }
    }
    let mut blocks: Vec<_> = grouped
        .into_iter()
        .map(|(body, names)| {
            let mut names: Vec<_> = names.into_iter().collect();
            names.sort_unstable_by(|a, b| dart_order(a, b));
            format!("{}\n\n{body}", names.join("\n"))
        })
        .collect();
    blocks.sort_unstable_by(|a, b| dart_order(a, b));
    for license in extra {
        process::check(None)?;
        let mut text = fs::read_to_string(&license)
            .with_context(|| format!("reading declared license {}", license.display()))?;
        if text.starts_with('\u{feff}') {
            text.drain(..3);
        }
        blocks.push(text);
    }
    Ok(blocks.join(SEPARATOR))
}

fn encode_manifest(variants: BTreeMap<String, Vec<String>>) -> Result<Vec<u8>> {
    // Escaped paths are ASCII, so BTreeMap sorts them in Dart code-unit order.
    let mut decoded = Vec::<(String, Vec<String>)>::with_capacity(variants.len());
    let mut indices = HashMap::<String, usize>::new();
    for (key, variants) in variants {
        let key = decode_path(&key)?;
        if let Some(&index) = indices.get(&key) {
            decoded[index].1 = variants;
        } else {
            indices.insert(key.clone(), decoded.len());
            decoded.push((key, variants));
        }
    }
    let mut out = vec![13];
    size(&mut out, decoded.len())?;
    for (key, variants) in decoded {
        string(&mut out, &key)?;
        out.push(12);
        size(&mut out, variants.len())?;
        for variant in variants {
            let variant = decode_path(&variant)?;
            let uri_path = variant.split(['#', '?']).next().unwrap_or_default();
            let dpr = uri_path.rsplit('/').nth(1).and_then(|dir| {
                // Flutter reparses the decoded key as a URI to calculate DPR.
                decode_path(&encode_path(dir, true))
                    .ok()
                    .and_then(|dir| scale(&dir))
            });
            out.extend_from_slice(&[13, if dpr.is_some() { 2 } else { 1 }]);
            string(&mut out, "asset")?;
            string(&mut out, &variant)?;
            if let Some(dpr) = dpr {
                string(&mut out, "dpr")?;
                out.push(6);
                out.resize(out.len().next_multiple_of(8), 0);
                out.extend_from_slice(&dpr.to_ne_bytes());
            }
        }
    }
    Ok(out)
}

fn string(out: &mut Vec<u8>, text: &str) -> Result<()> {
    out.push(7);
    size(out, text.len())?;
    out.extend_from_slice(text.as_bytes());
    Ok(())
}

fn size(out: &mut Vec<u8>, len: usize) -> Result<()> {
    match len {
        0..=253 => out.push(len as u8),
        254..=65535 => {
            out.push(254);
            out.extend_from_slice(&(len as u16).to_ne_bytes());
        }
        _ => {
            out.push(255);
            out.extend_from_slice(&u32::try_from(len)?.to_ne_bytes());
        }
    }
    Ok(())
}
