//! Reading and writing `pubspec.lock` in pub's format.

use crate::cache::atomic_write;
use crate::pubdev::DEFAULT_HOST;
use crate::pubspec::{
    Source, render_yaml_double_quoted, render_yaml_plain_or_double_quoted, validate_package_name,
};
use crate::resolver::{LockedGit, LockedPackages, Resolution};
use crate::version::Version;
use anyhow::{Context, Result, bail};
use serde_norway::Value;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub enum LockSource {
    Hosted {
        name: String,
        url: String,
        sha256: Option<String>,
    },
    Sdk {
        name: String,
    },
    Git {
        url: String,
        reference: Option<String>,
        resolved_ref: Option<String>,
        path: Option<String>,
    },
    Path {
        path: String,
        relative: bool,
    },
    /// A description we do not model; preserved when re-rendering.
    Other {
        source: String,
        description: Value,
    },
}

impl LockSource {
    pub fn source_name(&self) -> &str {
        match self {
            LockSource::Hosted { .. } => "hosted",
            LockSource::Sdk { .. } => "sdk",
            LockSource::Git { .. } => "git",
            LockSource::Path { .. } => "path",
            LockSource::Other { source, .. } => source,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LockedPackage {
    pub name: String,
    pub version: Version,
    pub dependency: Option<String>,
    pub source: LockSource,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lockfile {
    pub packages: BTreeMap<String, LockedPackage>,
    pub sdks: BTreeMap<String, String>,
}

impl Lockfile {
    pub fn load(path: &Path) -> Result<Option<Self>> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", path.display()));
            }
        };
        let value: Value =
            serde_norway::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        Ok(Some(Self::from_value(&value)?))
    }

    fn from_value(value: &Value) -> Result<Self> {
        let mut lock = Lockfile::default();
        if let Some(Value::Mapping(packages)) = value.get("packages") {
            for (key, entry) in packages {
                let Some(name) = key.as_str() else { continue };
                validate_package_name(name)?;
                let Some(version) = entry.get("version").and_then(|v| v.as_str()) else {
                    bail!("lockfile entry `{name}` has no version");
                };
                let version = Version::parse(version)?;
                let source_name = entry
                    .get("source")
                    .and_then(|v| v.as_str())
                    .unwrap_or("hosted")
                    .to_string();
                let dependency = entry
                    .get("dependency")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let description = entry.get("description").cloned().unwrap_or(Value::Null);
                let source = parse_source(&source_name, &description);
                if let LockSource::Hosted {
                    name: hosted_name, ..
                } = &source
                    && !hosted_name.is_empty()
                {
                    validate_package_name(hosted_name)?;
                }
                lock.packages.insert(
                    name.to_string(),
                    LockedPackage {
                        name: name.to_string(),
                        version,
                        dependency,
                        source,
                    },
                );
            }
        }
        if let Some(Value::Mapping(sdks)) = value.get("sdks") {
            for (key, entry) in sdks {
                if let (Some(key), Some(text)) = (key.as_str(), entry.as_str()) {
                    lock.sdks.insert(key.to_string(), text.to_string());
                }
            }
        }
        Ok(lock)
    }

    pub fn versions(&self) -> BTreeMap<String, Version> {
        self.packages
            .iter()
            .map(|(name, package)| (name.clone(), package.version.clone()))
            .collect()
    }

    pub fn locked(&self) -> LockedPackages {
        let mut git = BTreeMap::new();
        for (name, package) in &self.packages {
            if let LockSource::Git {
                url,
                reference,
                resolved_ref: Some(resolved_ref),
                path,
            } = &package.source
            {
                git.insert(
                    name.clone(),
                    LockedGit {
                        url: url.clone(),
                        reference: reference.clone(),
                        path: path.clone(),
                        resolved_ref: resolved_ref.clone(),
                    },
                );
            }
        }
        LockedPackages {
            versions: self.versions(),
            git,
        }
    }

    pub fn from_resolution(project_root: &Path, resolution: &Resolution) -> Self {
        let mut lock = Lockfile::default();
        for (name, package) in &resolution.packages {
            let source = match &package.source {
                Source::Hosted { url } => LockSource::Hosted {
                    name: name.clone(),
                    url: url.clone().unwrap_or_else(|| DEFAULT_HOST.into()),
                    sha256: package.archive_sha256.clone(),
                },
                Source::Sdk { sdk } => LockSource::Sdk { name: sdk.clone() },
                Source::Git {
                    url,
                    reference,
                    path,
                } => LockSource::Git {
                    url: url.clone(),
                    reference: reference.clone(),
                    resolved_ref: package.resolved_ref.clone(),
                    path: path.clone().or_else(|| Some(".".into())),
                },
                Source::Path { path } => {
                    let abs = PathBuf::from(path);
                    let relative = relative_path(project_root, &abs);
                    LockSource::Path {
                        path: relative
                            .as_ref()
                            .map(|p| path_to_posix(p))
                            .unwrap_or_else(|| path.clone()),
                        relative: relative.is_some(),
                    }
                }
            };
            lock.packages.insert(
                name.clone(),
                LockedPackage {
                    name: name.clone(),
                    version: package.version.clone(),
                    dependency: Some(package.label.to_string()),
                    source,
                },
            );
        }
        if let Some(dart) = &resolution.sdks.dart {
            lock.sdks.insert("dart".into(), dart.clone());
        }
        if let Some(flutter) = &resolution.sdks.flutter {
            lock.sdks.insert("flutter".into(), flutter.clone());
        }
        lock
    }

    pub fn render(&self) -> String {
        let mut out = String::from(
            "# Generated by pub\n# See https://dart.dev/tools/pub/glossary#lockfile\n",
        );
        if self.packages.is_empty() {
            out.push_str("packages: {}\n");
        } else {
            out.push_str("packages:\n");
            for package in self.packages.values() {
                out.push_str(&format!(
                    "  {}:\n",
                    render_yaml_plain_or_double_quoted(&package.name)
                ));
                if let Some(dependency) = &package.dependency {
                    out.push_str(&format!(
                        "    dependency: {}\n",
                        render_yaml_plain_or_double_quoted(dependency)
                    ));
                }
                render_description(&mut out, &package.source);
                out.push_str(&format!(
                    "    source: {}\n",
                    render_yaml_plain_or_double_quoted(package.source.source_name())
                ));
                out.push_str(&format!(
                    "    version: {}\n",
                    render_yaml_double_quoted(&package.version.to_string())
                ));
            }
        }
        if !self.sdks.is_empty() {
            out.push_str("sdks:\n");
            for (key, value) in &self.sdks {
                out.push_str(&format!(
                    "  {}: {}\n",
                    render_yaml_plain_or_double_quoted(key),
                    render_yaml_double_quoted(value)
                ));
            }
        }
        out
    }

    pub fn write(&self, path: &Path) -> Result<()> {
        let rendered = self.render();
        // Skip no-op rewrites so watchers (Flutter, the analyzer) don't reload.
        if std::fs::read_to_string(path).is_ok_and(|existing| existing == rendered) {
            return Ok(());
        }
        atomic_write(path, rendered)
    }
}

fn render_description(out: &mut String, source: &LockSource) {
    match source {
        LockSource::Hosted { name, url, sha256 } => {
            out.push_str("    description:\n");
            out.push_str(&format!(
                "      name: {}\n",
                render_yaml_plain_or_double_quoted(name)
            ));
            if let Some(sha) = sha256 {
                out.push_str(&format!(
                    "      sha256: {}\n",
                    render_yaml_double_quoted(sha)
                ));
            }
            out.push_str(&format!("      url: {}\n", render_yaml_double_quoted(url)));
        }
        LockSource::Sdk { name } => {
            out.push_str(&format!(
                "    description: {}\n",
                render_yaml_plain_or_double_quoted(name)
            ));
        }
        LockSource::Git {
            url,
            reference,
            resolved_ref,
            path,
        } => {
            out.push_str("    description:\n");
            out.push_str(&format!(
                "      path: {}\n",
                render_yaml_plain_or_double_quoted(path.as_deref().unwrap_or("."))
            ));
            if let Some(reference) = reference {
                out.push_str(&format!(
                    "      ref: {}\n",
                    render_yaml_plain_or_double_quoted(reference)
                ));
            }
            if let Some(resolved_ref) = resolved_ref {
                out.push_str(&format!(
                    "      resolved-ref: {}\n",
                    render_yaml_double_quoted(resolved_ref)
                ));
            }
            out.push_str(&format!("      url: {}\n", render_yaml_double_quoted(url)));
        }
        LockSource::Path { path, relative } => {
            out.push_str("    description:\n");
            out.push_str(&format!(
                "      path: {}\n",
                render_yaml_plain_or_double_quoted(path)
            ));
            out.push_str(&format!(
                "      relative: {}\n",
                if *relative { "true" } else { "false" }
            ));
        }
        LockSource::Other { description, .. } => {
            out.push_str("    description:\n");
            match serde_norway::to_string(description) {
                Ok(text) => {
                    for line in text.lines().filter(|l| *l != "---") {
                        out.push_str(&format!("      {line}\n"));
                    }
                }
                Err(_) => out.push_str("      {}\n"),
            }
        }
    }
}

fn parse_source(source: &str, description: &Value) -> LockSource {
    match source {
        "hosted" => {
            let map = description.as_mapping();
            LockSource::Hosted {
                name: map
                    .and_then(|m| m.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                url: map
                    .and_then(|m| m.get("url"))
                    .and_then(Value::as_str)
                    .unwrap_or(DEFAULT_HOST)
                    .to_string(),
                sha256: map
                    .and_then(|m| m.get("sha256"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
            }
        }
        "sdk" => LockSource::Sdk {
            name: description.as_str().unwrap_or("flutter").to_string(),
        },
        "git" => {
            let map = description.as_mapping();
            LockSource::Git {
                url: map
                    .and_then(|m| m.get("url"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                reference: map.and_then(|m| m.get("ref")).and_then(value_as_string),
                resolved_ref: map
                    .and_then(|m| m.get("resolved-ref"))
                    .and_then(value_as_string),
                path: map.and_then(|m| m.get("path")).and_then(value_as_string),
            }
        }
        "path" => {
            let map = description.as_mapping();
            LockSource::Path {
                path: map
                    .and_then(|m| m.get("path"))
                    .and_then(value_as_string)
                    .unwrap_or_else(|| ".".into()),
                relative: map
                    .and_then(|m| m.get("relative"))
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
            }
        }
        other => LockSource::Other {
            source: other.to_string(),
            description: description.clone(),
        },
    }
}

fn value_as_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Render a relative `Path` using forward slashes so lockfiles match pub across OSes.
fn path_to_posix(path: &Path) -> String {
    let parts: Vec<String> = path
        .components()
        .map(|c| match c {
            Component::CurDir => ".".into(),
            Component::ParentDir => "..".into(),
            Component::Normal(s) => s.to_string_lossy().into_owned(),
            other => other.as_os_str().to_string_lossy().into_owned(),
        })
        .collect();
    if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}

/// Render `target` relative to `base`, when they share a prefix.
pub fn relative_path(base: &Path, target: &Path) -> Option<PathBuf> {
    if !base.is_absolute() || !target.is_absolute() {
        return None;
    }
    let base_parts: Vec<Component> = base.components().collect();
    let target_parts: Vec<Component> = target.components().collect();
    if base_parts.first() != target_parts.first() {
        return None;
    }
    let mut common = 0;
    while common < base_parts.len()
        && common < target_parts.len()
        && base_parts[common] == target_parts[common]
    {
        common += 1;
    }
    let mut out = PathBuf::new();
    for _ in common..base_parts.len() {
        out.push("..");
    }
    for part in &target_parts[common..] {
        out.push(part.as_os_str());
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = r#"# Generated by pub
packages:
  async:
    dependency: transitive
    description:
      name: async
      sha256: "e2eb0491ba5ddb6177742d2da23904574082139b07c1e33b8503b9f46f3e1a37"
      url: "https://pub.dev"
    source: hosted
    version: "2.13.1"
  flutter:
    dependency: "direct main"
    description: flutter
    source: sdk
    version: "0.0.0"
  local:
    dependency: "direct main"
    description:
      path: "../local"
      relative: true
    source: path
    version: "1.2.3"
sdks:
  dart: ">=3.14.2 <4.0.0"
  flutter: ">=3.47.0"
"#;

    #[test]
    fn parses_lockfiles() {
        let value: Value = serde_norway::from_str(LOCK).unwrap();
        let lock = Lockfile::from_value(&value).unwrap();
        assert_eq!(lock.packages.len(), 3);
        assert_eq!(lock.packages["async"].version.to_string(), "2.13.1");
        assert_eq!(
            lock.packages["async"].source,
            LockSource::Hosted {
                name: "async".into(),
                url: "https://pub.dev".into(),
                sha256: Some(
                    "e2eb0491ba5ddb6177742d2da23904574082139b07c1e33b8503b9f46f3e1a37".into()
                ),
            }
        );
        assert_eq!(
            lock.packages["flutter"].source,
            LockSource::Sdk {
                name: "flutter".into()
            }
        );
        assert_eq!(
            lock.packages["local"].source,
            LockSource::Path {
                path: "../local".into(),
                relative: true
            }
        );
        assert_eq!(lock.sdks["dart"], ">=3.14.2 <4.0.0");
        assert_eq!(lock.versions()["local"].to_string(), "1.2.3");
    }

    #[test]
    fn round_trips_rendered_lockfiles() {
        let value: Value = serde_norway::from_str(LOCK).unwrap();
        let lock = Lockfile::from_value(&value).unwrap();
        let rendered = lock.render();
        let reparsed = Lockfile::from_value(&serde_norway::from_str(&rendered).unwrap()).unwrap();
        assert_eq!(lock, reparsed);
        assert!(rendered.contains("  flutter:\n    dependency: \"direct main\"\n    description: flutter\n    source: sdk\n    version: \"0.0.0\"\n"));
        assert!(rendered.contains("      relative: true\n"));
    }

    #[test]
    fn round_trips_paths_with_backslashes() {
        let mut lock = Lockfile::default();
        lock.packages.insert(
            "local".into(),
            LockedPackage {
                name: "local".into(),
                version: Version::parse("1.0.0").unwrap(),
                dependency: Some("direct main".into()),
                source: LockSource::Path {
                    path: "../p\\ath".into(),
                    relative: true,
                },
            },
        );
        let rendered = lock.render();
        let reparsed = Lockfile::from_value(&serde_norway::from_str(&rendered).unwrap()).unwrap();
        assert_eq!(lock, reparsed);
    }

    #[test]
    fn computes_relative_paths() {
        let root = std::env::current_dir().unwrap();
        let a_b_c = root.join("a").join("b").join("c");
        let a_d = root.join("a").join("d");
        let a_b = root.join("a").join("b");

        assert_eq!(
            relative_path(&a_b_c, &a_d).unwrap(),
            PathBuf::from("..").join("..").join("d")
        );
        assert_eq!(
            relative_path(&a_b, &a_b.join("c")).unwrap(),
            PathBuf::from("c")
        );
        assert_eq!(relative_path(&a_b, &a_b).unwrap(), PathBuf::from("."));
    }

    #[test]
    fn writes_lockfile_to_disk() {
        let dir = tempfile::tempdir().unwrap();
        let value: Value = serde_norway::from_str(LOCK).unwrap();
        let lock = Lockfile::from_value(&value).unwrap();
        let path = dir.path().join("pubspec.lock");
        lock.write(&path).unwrap();
        let loaded = Lockfile::load(&path).unwrap().unwrap();
        assert_eq!(loaded.packages.len(), 3);
    }

    #[test]
    fn round_trips_numeric_git_refs_and_rejects_bad_names() {
        let mut lock = Lockfile::default();
        lock.packages.insert(
            "demo".into(),
            LockedPackage {
                name: "demo".into(),
                version: Version::new(1, 0, 0),
                dependency: Some("direct main".into()),
                source: LockSource::Git {
                    url: "https://example.com/demo.git".into(),
                    reference: Some("1234".into()),
                    resolved_ref: Some("1234567890123456789012345678901234567890".into()),
                    path: Some("123".into()),
                },
            },
        );
        let rendered = lock.render();
        let reparsed = Lockfile::from_value(&serde_norway::from_str(&rendered).unwrap()).unwrap();
        assert_eq!(lock, reparsed);

        let bad: Value = serde_norway::from_str(
            "packages:\n  ../evil:\n    source: hosted\n    version: \"1.0.0\"\n",
        )
        .unwrap();
        assert!(Lockfile::from_value(&bad).is_err());
    }
}
