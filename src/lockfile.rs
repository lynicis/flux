//! Reading and writing `pubspec.lock` in pub's format.

use crate::pubspec::Source;
use crate::resolver::Resolution;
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

    pub fn from_resolution(project_root: &Path, resolution: &Resolution) -> Self {
        let mut lock = Lockfile::default();
        for (name, package) in &resolution.packages {
            let source = match &package.source {
                Source::Hosted { url } => LockSource::Hosted {
                    name: name.clone(),
                    url: url.clone().unwrap_or_else(|| "https://pub.dev".into()),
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
                            .map(|p| p.to_string_lossy().into_owned())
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
                out.push_str(&format!("  {}:\n", plain_or_quoted(&package.name)));
                if let Some(dependency) = &package.dependency {
                    out.push_str(&format!(
                        "    dependency: {}\n",
                        plain_or_quoted(dependency)
                    ));
                }
                render_description(&mut out, &package.source);
                out.push_str(&format!("    source: {}\n", package.source.source_name()));
                out.push_str(&format!("    version: \"{}\"\n", package.version));
            }
        }
        if !self.sdks.is_empty() {
            out.push_str("sdks:\n");
            for (key, value) in &self.sdks {
                out.push_str(&format!("  {key}: \"{value}\"\n"));
            }
        }
        out
    }

    pub fn write(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, self.render()).with_context(|| format!("writing {}", path.display()))
    }
}

fn render_description(out: &mut String, source: &LockSource) {
    match source {
        LockSource::Hosted { name, url, sha256 } => {
            out.push_str("    description:\n");
            out.push_str(&format!("      name: {}\n", plain_or_quoted(name)));
            if let Some(sha) = sha256 {
                out.push_str(&format!("      sha256: \"{sha}\"\n"));
            }
            out.push_str(&format!("      url: \"{url}\"\n"));
        }
        LockSource::Sdk { name } => {
            out.push_str(&format!("    description: {}\n", plain_or_quoted(name)));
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
                plain_or_quoted(path.as_deref().unwrap_or("."))
            ));
            if let Some(reference) = reference {
                out.push_str(&format!("      ref: {}\n", plain_or_quoted(reference)));
            }
            if let Some(resolved_ref) = resolved_ref {
                out.push_str(&format!("      resolved-ref: {resolved_ref}\n"));
            }
            out.push_str(&format!("      url: \"{url}\"\n"));
        }
        LockSource::Path { path, relative } => {
            out.push_str("    description:\n");
            out.push_str(&format!("      path: {}\n", plain_or_quoted(path)));
            out.push_str(&format!(
                "      relative: {}\n",
                if *relative { "true" } else { "false" }
            ));
        }
        LockSource::Other { description, .. } => {
            out.push_str("    description:\n");
            match serde_norway::to_string(description) {
                Ok(text) => {
                    for line in text.lines() {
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
                    .unwrap_or("https://pub.dev")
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
                reference: map
                    .and_then(|m| m.get("ref"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                resolved_ref: map
                    .and_then(|m| m.get("resolved-ref"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                path: map
                    .and_then(|m| m.get("path"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
            }
        }
        "path" => {
            let map = description.as_mapping();
            LockSource::Path {
                path: map
                    .and_then(|m| m.get("path"))
                    .and_then(Value::as_str)
                    .unwrap_or(".")
                    .to_string(),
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

fn plain_or_quoted(value: &str) -> String {
    if is_plain_safe(value) {
        value.to_string()
    } else {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn is_plain_safe(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "true" | "false" | "null" | "~" | "yes" | "no" | "on" | "off"
    ) {
        return false;
    }
    let mut chars = value.chars();
    let first = chars.next().unwrap();
    if !(first.is_ascii_alphanumeric() || first == '_') {
        return false;
    }
    value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))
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
        let reparsed =
            Lockfile::from_value(&serde_norway::from_str(&rendered).unwrap()).unwrap();
        assert_eq!(lock, reparsed);
    }

    #[test]
    fn computes_relative_paths() {
        assert_eq!(
            relative_path(Path::new("/a/b/c"), Path::new("/a/d")).unwrap(),
            PathBuf::from("../../d")
        );
        assert_eq!(
            relative_path(Path::new("/a/b"), Path::new("/a/b/c")).unwrap(),
            PathBuf::from("c")
        );
        assert_eq!(
            relative_path(Path::new("/a/b"), Path::new("/a/b")).unwrap(),
            PathBuf::from(".")
        );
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
}
