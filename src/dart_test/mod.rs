//! Standalone runner for a deliberately small, checked subset of Dart.

mod runtime;
mod syntax;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use syntax::{Library, diagnostic};
use url::Url;

pub(crate) fn run(root: &Path, file: Option<PathBuf>) -> Result<()> {
    let config = root.join("dart_test.yaml");
    if config
        .try_exists()
        .with_context(|| format!("checking {}", config.display()))?
    {
        return Err(diagnostic(
            &config,
            1,
            "dart_test.yaml is unsupported by the standalone runner",
        ));
    }
    let suites = suites(root, file)?;
    let packages = Packages::read(&root.join(".dart_tool/package_config.json"))?;
    let mut parsed = ParsedImports::default();
    let share_imports = suites.len() > 1;
    let mut failed = 0;
    for suite in &suites {
        let result = Program::load(suite, &packages, &mut parsed, share_imports)
            .and_then(|program| program.run());
        match result {
            Ok(true) => (),
            Ok(false) => failed += 1,
            Err(error) => {
                eprintln!("{error:#}");
                failed += 1;
            }
        }
    }
    if failed != 0 {
        bail!("{failed} of {} suites failed", suites.len());
    }
    Ok(())
}

fn suites(root: &Path, file: Option<PathBuf>) -> Result<Vec<PathBuf>> {
    if let Some(path) = file {
        if !is_dart(&path) || !path.is_file() {
            bail!("expected a Dart test file at {}", path.display());
        }
        return Ok(vec![path]);
    }
    let test = root.join("test");
    if !test
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_dir())
    {
        bail!("expected a test directory at {}", test.display());
    }
    let mut dirs = vec![test.clone()];
    let mut paths = Vec::new();
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
            let entry = entry.with_context(|| format!("reading {}", dir.display()))?;
            let path = entry.path();
            let kind = entry
                .file_type()
                .with_context(|| format!("checking {}", path.display()))?;
            if kind.is_dir() {
                dirs.push(path);
            } else if entry
                .file_name()
                .as_encoded_bytes()
                .ends_with(b"_test.dart")
                && (kind.is_file()
                    || (kind.is_symlink()
                        // Report inaccessible targets as suite failures, not discovery failures.
                        && fs::metadata(&path).map_or(true, |metadata| metadata.is_file())))
            {
                paths.push(path);
            }
        }
    }
    if paths.is_empty() {
        bail!("no *_test.dart suites found in {}", test.display());
    }
    paths.sort();
    Ok(paths)
}

fn is_dart(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "dart")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackageConfig {
    config_version: u32,
    packages: Vec<Package>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Package {
    name: String,
    root_uri: String,
    #[serde(default)]
    package_uri: String,
}

struct Packages {
    config: Url,
    entries: HashMap<String, Package>,
}

impl Packages {
    fn read(path: &Path) -> Result<Self> {
        let config = file_url(path)?;
        let contents = fs::read(path).with_context(|| {
            format!(
                "reading {}; copy the project's existing package configuration",
                path.display()
            )
        })?;
        let parsed: PackageConfig = serde_json::from_slice(&contents)
            .map_err(|error| diagnostic(path, error.line().max(1), error))?;
        if parsed.config_version != 2 {
            bail!(
                "{}: only package configuration version 2 is supported",
                path.display()
            );
        }
        let mut entries = HashMap::new();
        for entry in parsed.packages {
            let name = entry.name.clone();
            if entries.insert(name.clone(), entry).is_some() {
                bail!("{}: duplicate package `{name}`", path.display());
            }
        }
        Ok(Self { config, entries })
    }

    fn resolve(&self, from: &Path, uri: &str) -> Result<PathBuf> {
        let url = if let Some(uri) = uri.strip_prefix("package:") {
            let (name, path) = uri
                .split_once('/')
                .context("expected package:name/path.dart")?;
            let entry = self
                .entries
                .get(name)
                .with_context(|| format!("unknown package `{name}`"))?;
            let root = directory_url(&self.config, &entry.root_uri)?;
            relative_uri(&entry.package_uri)?;
            let lib = directory_url(&root, &entry.package_uri)?;
            if !lib.path().starts_with(root.path()) {
                bail!("packageUri must stay within rootUri");
            }
            relative_uri(path)?;
            let file = lib.join(path)?;
            if !file.path().starts_with(lib.path()) {
                bail!("package import must stay within packageUri");
            }
            file
        } else {
            relative_uri(uri)?;
            // A file URL and a package URL disagree about what a parent outside lib/ means.
            if uri
                .to_ascii_lowercase()
                .replace("%2e", ".")
                .split('/')
                .any(|s| s == "..")
            {
                bail!("parent segments in relative import URIs are unsupported");
            }
            file_url(from)?.join(uri)?
        };
        let path = url
            .to_file_path()
            .map_err(|()| anyhow!("expected a local file URI, got `{url}`"))?;
        if !is_dart(&path) {
            bail!("expected a .dart source file, got `{url}`");
        }
        Ok(path)
    }
}

fn file_url(path: &Path) -> Result<Url> {
    Url::from_file_path(path).map_err(|()| anyhow!("invalid file path {}", path.display()))
}

fn validate_file_uri(uri: &str) -> Result<()> {
    // Don't let URL normalization silently trim or reinterpret the imported name.
    let bytes = uri.as_bytes();
    let lower = uri.to_ascii_lowercase();
    if uri.trim() != uri
        || uri.chars().any(char::is_control)
        || uri.contains(['\\', '?', '#'])
        || uri.match_indices('%').any(|(i, _)| {
            !matches!(bytes.get(i + 1..i + 3), Some([a, b]) if a.is_ascii_hexdigit() && b.is_ascii_hexdigit())
        })
        || ["%2f", "%5c", "%00"].iter().any(|encoded| lower.contains(encoded))
    {
        bail!("unsupported file URI `{uri}`");
    }
    Ok(())
}

fn relative_uri(uri: &str) -> Result<()> {
    validate_file_uri(uri)?;
    if uri.starts_with('/') || uri.contains(':') {
        bail!("unsupported relative file URI `{uri}`");
    }
    Ok(())
}

fn directory_url(base: &Url, uri: &str) -> Result<Url> {
    validate_file_uri(uri)?;
    let directory = base.join(uri)?;
    if directory.scheme() != "file" || directory.host_str().is_some() {
        bail!("unsupported package directory URI `{uri}`; expected a local file directory");
    }
    if directory.path().ends_with('/') {
        Ok(directory)
    } else {
        Ok(Url::parse(&format!("{directory}/"))?)
    }
}

#[derive(Default)]
struct ParsedImports {
    libraries: HashMap<PathBuf, Rc<Library>>,
    retained_source_bytes: usize,
}

impl ParsedImports {
    fn read(&mut self, path: &Path, reuse: bool) -> Result<Rc<Library>> {
        if reuse && let Some(source) = self.libraries.get(path) {
            return Ok(Rc::clone(source));
        }
        if !fs::metadata(path)
            .with_context(|| format!("reading {}", path.display()))?
            .is_file()
        {
            bail!("not a regular Dart source file: {}", path.display());
        }
        let text =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let source = Rc::new(syntax::parse(path, &text)?);
        // shortcut: budget uses source size as a proxy; add AST accounting if retained memory becomes a problem.
        let charge = text.len().max(1024);
        if reuse && charge <= 1024 * 1024 - self.retained_source_bytes {
            self.libraries
                .insert(path.to_path_buf(), Rc::clone(&source));
            self.retained_source_bytes += charge;
        }
        Ok(source)
    }
}

struct Module {
    path: PathBuf,
    source: Rc<Library>,
    imports: Vec<usize>,
    exports: Vec<(usize, usize)>,
    test_api: bool,
}

struct Program {
    modules: Vec<Module>,
}

impl Program {
    fn load(
        suite: &Path,
        packages: &Packages,
        parsed: &mut ParsedImports,
        share_imports: bool,
    ) -> Result<Self> {
        fn module(path: PathBuf, source: Rc<Library>) -> Module {
            Module {
                path,
                source,
                imports: Vec::new(),
                exports: Vec::new(),
                test_api: false,
            }
        }

        let entry = file_url(suite)?
            .to_file_path()
            .map_err(|()| anyhow!("invalid suite path {}", suite.display()))?;
        let mut ids = HashMap::from([(entry.clone(), 0)]);
        let source = parsed.read(&entry, false)?;
        let mut modules = vec![module(entry, source)];
        let mut id = 0;
        while id < modules.len() {
            let mut imports = Vec::new();
            let mut exports = Vec::new();
            let mut test_api = false;
            let source = Rc::clone(&modules[id].source);
            for &syntax::Directive {
                line,
                ref uri,
                export,
            } in &source.directives
            {
                let uri = uri.as_str();
                let path = &modules[id].path;
                let action = if export { "export" } else { "import" };
                let context = || diagnostic(path, line, format_args!("{action} `{uri}`"));
                if !export && uri == "package:test/test.dart" {
                    packages.resolve(path, uri).with_context(context)?;
                    test_api = true;
                    continue;
                }
                if uri.starts_with("dart:") || uri.starts_with("package:test/") {
                    return Err(diagnostic(
                        path,
                        line,
                        format_args!("unsupported library `{uri}`"),
                    ));
                }
                let target = packages.resolve(path, uri).with_context(context)?;
                let other = if let Some(&other) = ids.get(&target) {
                    other
                } else {
                    // Also bounds symlink aliases that can produce endlessly distinct URIs.
                    if modules.len() == 512 {
                        return Err(diagnostic(path, line, "library count limit exceeded"));
                    }
                    let other = modules.len();
                    let imported = parsed.read(&target, share_imports).with_context(context)?;
                    modules.push(module(target.clone(), imported));
                    ids.insert(target, other);
                    other
                };
                if export {
                    exports.push((line, other));
                } else if !imports.contains(&other) {
                    imports.push(other);
                }
            }
            modules[id].imports = imports;
            modules[id].exports = exports;
            modules[id].test_api = test_api;
            id += 1;
        }
        Ok(Self { modules })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsed_imports_reuse_only_successful_reads_within_budget() {
        let project = tempfile::tempdir().unwrap();
        let path = project.path().join("small.dart");
        let text = "int value() => 1;\n";
        fs::write(&path, text).unwrap();

        let mut parsed = ParsedImports::default();
        let cached = parsed.read(&path, true).unwrap();
        assert!(Rc::ptr_eq(&cached, &parsed.read(&path, true).unwrap()));
        assert!(!Rc::ptr_eq(&cached, &parsed.read(&path, false).unwrap()));

        let missing = project.path().join("missing.dart");
        assert!(parsed.read(&missing, true).is_err());
        fs::write(&missing, text).unwrap();
        assert!(parsed.read(&missing, true).is_ok());

        let oversized = project.path().join("oversized.dart");
        fs::write(&oversized, format!("{text}//{}", " ".repeat(1024 * 1024))).unwrap();
        let first = parsed.read(&oversized, true).unwrap();
        assert!(!Rc::ptr_eq(&first, &parsed.read(&oversized, true).unwrap()));
    }

    #[test]
    fn resolves_relative_package_roots_from_the_package_config_directory() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let tool = root.join(".dart_tool");
        fs::create_dir(&tool).unwrap();
        let config = tool.join("package_config.json");
        fs::write(
            &config,
            r#"{"configVersion":2,"packages":[{"name":"example","rootUri":"../","packageUri":"lib/"}]}"#,
        )
        .unwrap();

        let packages = Packages::read(&config).unwrap();
        assert_eq!(
            packages
                .resolve(
                    &root.join("test/calculator_test.dart"),
                    "package:example/calculator.dart"
                )
                .unwrap(),
            root.join("lib/calculator.dart")
        );
    }
}
