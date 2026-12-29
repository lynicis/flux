//! `pubspec.yaml` model and comment-preserving dependency edits.

use crate::version::{Version, VersionConstraint};
use anyhow::{Context, Result, bail};
use serde_norway::{Mapping, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    /// Hosted on pub.dev (or a custom hosted URL).
    Hosted {
        url: Option<String>,
    },
    Path {
        path: String,
    },
    Sdk {
        sdk: String,
    },
    Git {
        url: String,
        reference: Option<String>,
        path: Option<String>,
    },
}

impl Source {
    pub fn label(&self) -> String {
        match self {
            Source::Hosted { url: None } => "hosted".into(),
            Source::Hosted { url: Some(u) } => format!("hosted {u}"),
            Source::Path { path } => format!("path {path}"),
            Source::Sdk { sdk } => format!("sdk {sdk}"),
            Source::Git { url, .. } => format!("git {url}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DepKind {
    Main,
    Dev,
    Override,
}

impl DepKind {
    pub fn section(self) -> &'static str {
        match self {
            DepKind::Main => "dependencies",
            DepKind::Dev => "dev_dependencies",
            DepKind::Override => "dependency_overrides",
        }
    }

    pub fn lock_label(self) -> &'static str {
        match self {
            DepKind::Main => "direct main",
            DepKind::Dev => "direct dev",
            DepKind::Override => "direct overridden",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dependency {
    pub source: Source,
    pub constraint: VersionConstraint,
    /// The constraint exactly as written, for rewriting and diagnostics.
    pub constraint_text: Option<String>,
    pub kind: DepKind,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pubspec {
    pub name: String,
    pub version: Option<Version>,
    pub environment_sdk: Option<VersionConstraint>,
    pub environment_flutter: Option<VersionConstraint>,
    pub dependencies: BTreeMap<String, Dependency>,
    pub dev_dependencies: BTreeMap<String, Dependency>,
    pub dependency_overrides: BTreeMap<String, Dependency>,
    pub has_workspace: bool,
}

impl Pubspec {
    pub fn load(path: &Path) -> Result<(Self, String)> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let spec = Self::parse(&text).with_context(|| format!("parsing {}", path.display()))?;
        Ok((spec, text))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let value: Value = serde_norway::from_str(text)?;
        Self::from_dom(Dom::Yaml(&value))
    }

    pub(crate) fn read_dependency_overrides(project: &Path) -> Result<Option<String>> {
        let path = project.join("pubspec_overrides.yaml");
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub(crate) fn apply_dependency_overrides(&mut self, text: Option<&str>) -> Result<()> {
        let Some(text) = text else { return Ok(()) };
        let value: Value =
            serde_norway::from_str(text).context("parsing pubspec_overrides.yaml")?;
        if let Some(section) = Dom::Yaml(&value).get(DepKind::Override.section()) {
            self.dependency_overrides = parse_dependency_section(section, DepKind::Override)?;
        }
        Ok(())
    }

    pub fn from_value(value: &Value) -> Result<Self> {
        Self::from_dom(Dom::Yaml(value))
    }

    /// Parse a pubspec delivered as JSON, as pub.dev version metadata does,
    /// without converting it to a YAML DOM first.
    pub fn from_json(value: &serde_json::Value) -> Result<Self> {
        Self::from_dom(Dom::Json(value))
    }

    fn from_dom(value: Dom<'_>) -> Result<Self> {
        let name = value
            .get("name")
            .and_then(|v| v.scalar_string())
            .context("pubspec is missing `name`")?;
        validate_package_name(&name)?;
        let version = value
            .get("version")
            .and_then(|v| v.scalar_string())
            .map(|v| Version::parse(&v))
            .transpose()
            .context("invalid `version`")?;

        let (environment_sdk, environment_flutter) = match value.get("environment") {
            Some(env) => env.environment_pair()?,
            None => (None, None),
        };

        let has_workspace = value.get("workspace").is_some()
            || value
                .get("resolution")
                .and_then(|v| v.scalar_string())
                .as_deref()
                == Some("workspace");

        let mut spec = Self {
            name,
            version,
            environment_sdk,
            environment_flutter,
            has_workspace,
            ..Default::default()
        };
        for (kind, target) in [
            (DepKind::Main, &mut spec.dependencies),
            (DepKind::Dev, &mut spec.dev_dependencies),
            (DepKind::Override, &mut spec.dependency_overrides),
        ] {
            if let Some(section) = value.get(kind.section()) {
                *target = parse_dependency_section(section, kind)?;
            }
        }
        Ok(spec)
    }

    /// Language version as pub records it in `package_config.json`.
    pub fn language_version(&self) -> String {
        let Some(constraint) = &self.environment_sdk else {
            return "2.7".into();
        };
        match constraint.bounds().lower {
            Some((v, _)) => format!("{}.{}", v.major, v.minor),
            None => "2.7".into(),
        }
    }
}

pub(crate) fn requires_flutter(root: &Path) -> Result<bool> {
    fn read(path: &Path) -> Result<Value> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        // Test dispatch doesn't need to parse constraints or validate dependency sources.
        serde_norway::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    let mut pending = vec![root.to_path_buf()];
    let mut seen: HashSet<_> = root.canonicalize().into_iter().collect();
    let mut overrides = None;
    while let Some(dir) = pending.pop() {
        let is_root = dir == root;
        let path = dir.join("pubspec.yaml");
        let manifest = if is_root {
            let manifest = read(&path)?;
            overrides = manifest.get(DepKind::Override.section()).cloned();
            manifest
        } else {
            // A copied standalone project need not have every dependency's sources.
            if !path.is_file() {
                continue;
            }
            let Ok(manifest) = read(&path) else { continue };
            manifest
        };
        if (is_root && manifest.get("flutter").is_some())
            || manifest
                .get("environment")
                .is_some_and(|env| env.get("flutter").is_some())
        {
            return Ok(true);
        }
        for kind in [DepKind::Main, DepKind::Dev, DepKind::Override] {
            if !is_root && kind != DepKind::Main {
                continue;
            }
            let Some(deps) = manifest.get(kind.section()).and_then(Value::as_mapping) else {
                continue;
            };
            for (name, declared) in deps {
                let overridden = name.as_str().and_then(|name| overrides.as_ref()?.get(name));
                let (dep, base) = overridden.map_or((declared, dir.as_path()), |dep| (dep, root));
                if dep.get("sdk").and_then(Value::as_str) == Some("flutter") {
                    return Ok(true);
                }
                if kind != DepKind::Override
                    && let Some(path) = dep.get("path").and_then(Value::as_str)
                    && let Ok(dir) = base.join(path).canonicalize()
                    && seen.insert(dir.clone())
                {
                    pending.push(dir);
                }
            }
        }
    }
    Ok(false)
}

/// The (sdk, flutter) environment constraints of a JSON pubspec, without a
/// full parse; used to order pub.dev version candidates cheaply.
pub(crate) fn json_environment(
    raw: &serde_json::Value,
) -> Result<(Option<VersionConstraint>, Option<VersionConstraint>)> {
    match Dom::Json(raw).get("environment") {
        Some(env) => env.environment_pair(),
        None => Ok((None, None)),
    }
}

fn parse_dependency_section(
    section: Dom<'_>,
    kind: DepKind,
) -> Result<BTreeMap<String, Dependency>> {
    let mut dependencies = BTreeMap::new();
    if section.is_null() {
        return Ok(dependencies);
    }
    if !section.is_mapping() {
        bail!("`{}` must be a mapping", kind.section());
    }
    for (name, value) in section.entries()? {
        let dependency =
            parse_dependency(value, kind).with_context(|| format!("dependency `{name}`"))?;
        validate_package_name(&name)?;
        dependencies.insert(name, dependency);
    }
    Ok(dependencies)
}

fn parse_dependency(value: Dom<'_>, kind: DepKind) -> Result<Dependency> {
    if let Some(s) = value.as_str() {
        return Ok(Dependency {
            source: Source::Hosted { url: None },
            constraint: VersionConstraint::parse(s)?,
            constraint_text: Some(s.to_string()),
            kind,
        });
    }
    if value.is_null() {
        return Ok(Dependency {
            source: Source::Hosted { url: None },
            constraint: VersionConstraint::any(),
            constraint_text: None,
            kind,
        });
    }
    if !value.is_mapping() {
        bail!("dependency must be a string or mapping");
    }
    // `version` applies to every source kind, so parse it once.
    let version = value.get("version").and_then(|v| v.scalar_string());
    let constraint = match &version {
        Some(v) => VersionConstraint::parse(v)?,
        None => VersionConstraint::any(),
    };
    if let Some(sdk) = value.get("sdk").and_then(|v| v.scalar_string()) {
        return Ok(Dependency {
            source: Source::Sdk { sdk },
            constraint,
            constraint_text: version,
            kind,
        });
    }
    if let Some(path) = value.get("path").and_then(|v| v.scalar_string()) {
        return Ok(Dependency {
            source: Source::Path { path },
            constraint,
            constraint_text: version,
            kind,
        });
    }
    if let Some(git) = value.get("git") {
        let (url, reference, path) = if let Some(url) = git.as_str() {
            (url.to_string(), None, None)
        } else if git.is_mapping() {
            if git.get("tag_pattern").is_some() {
                bail!("git `tag_pattern` dependencies are not supported");
            }
            (
                git.get("url")
                    .and_then(|v| v.scalar_string())
                    .context("git dependency is missing `url`")?,
                git.get("ref").and_then(|v| v.scalar_string()),
                git.get("path").and_then(|v| v.scalar_string()),
            )
        } else {
            bail!("`git` must be a URL or mapping");
        };
        return Ok(Dependency {
            source: Source::Git {
                url,
                reference,
                path,
            },
            constraint,
            constraint_text: version,
            kind,
        });
    }

    // Hosted dependency: {version: "^1.0.0", hosted: ...}
    let hosted = match value.get("hosted") {
        None => None,
        Some(h) if h.is_null() => None,
        Some(h) if h.is_mapping() => Some(
            h.get("url")
                .and_then(|v| v.scalar_string())
                .context("`hosted` mapping is missing `url`")?,
        ),
        Some(h) if h.as_str().is_some() => h.scalar_string(),
        Some(_) => bail!("`hosted` must be a URL or mapping"),
    };
    Ok(Dependency {
        source: Source::Hosted { url: hosted },
        constraint,
        constraint_text: version,
        kind,
    })
}

/// A read-only view over a YAML or JSON value tree, so pubspecs parse
/// identically from `pubspec.yaml` files and pub.dev JSON metadata.
#[derive(Clone, Copy)]
pub(crate) enum Dom<'a> {
    Yaml(&'a Value),
    Json(&'a serde_json::Value),
}

impl<'a> Dom<'a> {
    fn as_str(&self) -> Option<&'a str> {
        match self {
            Dom::Yaml(v) => v.as_str(),
            Dom::Json(v) => v.as_str(),
        }
    }

    /// A scalar rendered as a string; YAML and JSON both keep bare numbers
    /// out of string position, so stringify them like pub does.
    fn scalar_string(&self) -> Option<String> {
        match self {
            Dom::Yaml(Value::String(s)) => Some(s.clone()),
            Dom::Yaml(Value::Number(n)) => Some(n.to_string()),
            Dom::Json(serde_json::Value::String(s)) => Some(s.clone()),
            Dom::Json(serde_json::Value::Number(n)) => Some(n.to_string()),
            _ => None,
        }
    }

    fn is_null(&self) -> bool {
        matches!(
            self,
            Dom::Yaml(Value::Null) | Dom::Json(serde_json::Value::Null)
        )
    }

    fn is_mapping(&self) -> bool {
        matches!(
            self,
            Dom::Yaml(Value::Mapping(_)) | Dom::Json(serde_json::Value::Object(_))
        )
    }

    fn get(&self, key: &str) -> Option<Dom<'a>> {
        match self {
            Dom::Yaml(v) => v.as_mapping().and_then(|m| m.get(key)).map(Dom::Yaml),
            Dom::Json(v) => v.as_object().and_then(|m| m.get(key)).map(Dom::Json),
        }
    }

    /// Mapping entries as (key, value); keys must be string-like scalars.
    fn entries(&self) -> Result<Vec<(String, Dom<'a>)>> {
        let mut out = Vec::new();
        match self {
            Dom::Yaml(Value::Mapping(map)) => {
                for (key, value) in map {
                    let Value::String(key) = key else {
                        bail!("mapping keys must be strings");
                    };
                    out.push((key.clone(), Dom::Yaml(value)));
                }
            }
            Dom::Json(serde_json::Value::Object(map)) => {
                for (key, value) in map {
                    out.push((key.clone(), Dom::Json(value)));
                }
            }
            _ => bail!("expected a mapping"),
        }
        Ok(out)
    }

    /// The `environment` section's (sdk, flutter) constraints.
    fn environment_pair(&self) -> Result<(Option<VersionConstraint>, Option<VersionConstraint>)> {
        if self.is_mapping() {
            let sdk = self
                .get("sdk")
                .and_then(|v| v.scalar_string())
                .map(|s| VersionConstraint::parse(&s))
                .transpose()
                .context("invalid environment.sdk")?;
            let flutter = self
                .get("flutter")
                .and_then(|v| v.scalar_string())
                .map(|s| VersionConstraint::parse(&s))
                .transpose()
                .context("invalid environment.flutter")?;
            Ok((sdk, flutter))
        } else if let Some(s) = self.as_str() {
            Ok((Some(VersionConstraint::parse(s)?), None))
        } else if self.is_null() {
            Ok((None, None))
        } else {
            bail!("`environment` must be a mapping")
        }
    }
}

/// Validate a Dart/pub package name (lowercase ASCII letters, digits, underscores).
pub fn validate_package_name(name: &str) -> Result<()> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        bail!("invalid package name `{name}`");
    }
    Ok(())
}

fn is_yaml_reserved_or_number(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "true"
            | "false"
            | "null"
            | "~"
            | "yes"
            | "no"
            | "on"
            | "off"
            | ".inf"
            | "-.inf"
            | "+.inf"
            | ".nan"
    ) {
        return true;
    }
    if lower.starts_with("0x") || lower.starts_with("0o") {
        return true;
    }
    s.parse::<f64>().is_ok()
}

fn is_plain_scalar(s: &str) -> bool {
    !s.is_empty()
        && !is_yaml_reserved_or_number(s)
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+/^-".contains(&b))
        && !s.starts_with([
            '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%',
            '@', '`',
        ])
}

/// Render a constraint or scalar as a YAML single-quoted or plain scalar safe after `key:`.
pub fn render_constraint(s: &str) -> String {
    if is_plain_scalar(s) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "''"))
    }
}

/// Render a string as an escaped double-quoted YAML scalar.
pub fn render_yaml_double_quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Render a YAML scalar as plain when unambiguous, otherwise double-quoted (pub lockfile style).
pub fn render_yaml_plain_or_double_quoted(value: &str) -> String {
    if !value.is_empty()
        && !is_yaml_reserved_or_number(value)
        && value
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))
    {
        value.to_string()
    } else {
        render_yaml_double_quoted(value)
    }
}

/// Set `name` in `section`, replacing any existing entry (with its mapping body).
pub fn set_dependency(text: &str, section: &str, name: &str, rendered: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let had_final_newline = text.ends_with('\n');

    let Some((header, end)) = section_range(&lines, section) else {
        // Append a new top-level section.
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        lines.push(String::new());
        lines.push(format!("{section}:"));
        lines.push(format!("  {name}: {rendered}"));
        return finish(lines, true);
    };

    if let Some(mut map) = inline_section_mapping(&lines[header], section) {
        let value =
            serde_norway::from_str(rendered).unwrap_or_else(|_| Value::String(rendered.into()));
        map.insert(Value::String(name.to_string()), value);
        replace_inline_section(&mut lines, header, section, &map);
        return finish(lines, had_final_newline);
    }

    let indent = mapping_indent(&lines, header + 1, end).unwrap_or(2);
    let spaces = " ".repeat(indent);
    if let Some((start, stop)) = entry_range(&lines, header + 1, end, name) {
        lines.splice(start..stop, [format!("{spaces}{name}: {rendered}")]);
    } else {
        let mut at = end;
        while at > header + 1
            && (is_blank(&lines[at - 1])
                || (indent_of(&lines[at - 1]) == 0 && is_comment(&lines[at - 1])))
        {
            at -= 1;
        }
        lines.insert(at, format!("{spaces}{name}: {rendered}"));
    }
    finish(lines, had_final_newline)
}

/// Remove `name` (with its mapping body) from `section`.
pub fn remove_dependency(text: &str, section: &str, name: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let had_final_newline = text.ends_with('\n');
    let Some((header, end)) = section_range(&lines, section) else {
        return finish(lines, had_final_newline);
    };
    if let Some(mut map) = inline_section_mapping(&lines[header], section) {
        map.remove(Value::String(name.to_string()));
        replace_inline_section(&mut lines, header, section, &map);
        return finish(lines, had_final_newline);
    }
    if let Some((start, stop)) = entry_range(&lines, header + 1, end, name) {
        lines.drain(start..stop);
    }
    finish(lines, had_final_newline)
}

fn finish(lines: Vec<String>, newline: bool) -> String {
    let mut out = lines.join("\n");
    if newline {
        out.push('\n');
    }
    out
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

fn is_comment(line: &str) -> bool {
    line.trim_start().starts_with('#')
}

/// Byte index range of a top-level section body: (header index, exclusive end).
fn section_range(lines: &[String], section: &str) -> Option<(usize, usize)> {
    let header = lines.iter().position(|l| {
        if indent_of(l) != 0 || is_comment(l) {
            return false;
        }
        let Some(tail) = l
            .trim_end()
            .strip_prefix(section)
            .and_then(|r| r.strip_prefix(':'))
        else {
            return false;
        };
        let tail = tail.trim_start();
        tail.is_empty() || tail.starts_with('#') || tail.starts_with('{') || tail.starts_with('[')
    })?;
    let mut end = header + 1;
    while end < lines.len() {
        let line = &lines[end];
        if is_blank(line) || is_comment(line) {
            end += 1;
            continue;
        }
        if indent_of(line) == 0 {
            break;
        }
        end += 1;
    }
    Some((header, end))
}

/// The inline mapping on a `section: {...}` header line, if present.
fn inline_section_mapping(line: &str, section: &str) -> Option<Mapping> {
    let rest = line
        .trim_end()
        .strip_prefix(section)?
        .strip_prefix(':')?
        .trim();
    if rest.is_empty() || rest.starts_with('#') {
        return None;
    }
    match serde_norway::from_str(rest).ok()? {
        Value::Mapping(map) => Some(map),
        _ => None,
    }
}

/// Rewrite an inline section as a block mapping, keeping the edited entries.
fn replace_inline_section(lines: &mut Vec<String>, header: usize, section: &str, map: &Mapping) {
    if map.is_empty() {
        lines[header] = format!("{section}: {{}}");
        return;
    }
    let text =
        serde_norway::to_string(&Value::Mapping(map.clone())).unwrap_or_else(|_| String::new());
    let mut replacement = vec![format!("{section}:")];
    for line in text.lines().filter(|line| *line != "---") {
        replacement.push(format!("  {line}"));
    }
    lines.splice(header..=header, replacement);
}

/// Indentation used by the first entry of a section, defaulting to two spaces.
fn mapping_indent(lines: &[String], from: usize, end: usize) -> Option<usize> {
    (from..end)
        .find(|&i| !is_blank(&lines[i]) && !is_comment(&lines[i]))
        .map(|i| indent_of(&lines[i]))
}

/// Range of an entry and its continuation lines, including blank lines inside
/// the mapping but not the blank separator that follows it.
fn entry_range(lines: &[String], from: usize, end: usize, name: &str) -> Option<(usize, usize)> {
    let indent = mapping_indent(lines, from, end)?;
    let start = (from..end).find(|&i| {
        indent_of(&lines[i]) == indent
            && !is_comment(&lines[i])
            && lines[i].trim_start().starts_with(&format!("{name}:"))
    })?;
    let mut stop = start + 1;
    while stop < end {
        if !is_blank(&lines[stop]) && !is_comment(&lines[stop]) && indent_of(&lines[stop]) <= indent
        {
            break;
        }
        stop += 1;
    }
    while stop > start + 1 && (is_blank(&lines[stop - 1]) || is_comment(&lines[stop - 1])) {
        stop -= 1;
    }
    Some((start, stop))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"name: sample
description: demo
version: 1.0.0+1
publish_to: 'none'

environment:
  sdk: ^3.14.2

dependencies:
  flutter:
    sdk: flutter
  http: ^1.2.0

  # cupertino icons
  cupertino_icons: ^1.0.8

dev_dependencies:
  flutter_test:
    sdk: flutter
  flutter_lints: ^6.0.0

flutter:
  uses-material-design: true
"#;

    #[test]
    fn parses_json_pubspecs_like_yaml() {
        let yaml = r#"
name: demo
version: 1.2.3
environment:
  sdk: ">=3.0.0 <4.0.0"
  flutter: ">=3.10.0"
dependencies:
  http: ^1.0.0
  local:
    path: ../local
  flutter:
    sdk: flutter
  git_pkg:
    git:
      url: https://example.com/x.git
      ref: main
      path: sub
  custom:
    hosted: https://custom.pub
dev_dependencies:
  test: any
dependency_overrides:
  http: ^2.0.0
"#;
        let json = serde_json::json!({
            "name": "demo",
            "version": "1.2.3",
            "environment": {"sdk": ">=3.0.0 <4.0.0", "flutter": ">=3.10.0"},
            "dependencies": {
                "http": "^1.0.0",
                "local": {"path": "../local"},
                "flutter": {"sdk": "flutter"},
                "git_pkg": {"git": {
                    "url": "https://example.com/x.git",
                    "ref": "main",
                    "path": "sub"
                }},
                "custom": {"hosted": "https://custom.pub"}
            },
            "dev_dependencies": {"test": "any"},
            "dependency_overrides": {"http": "^2.0.0"}
        });
        let yaml = Pubspec::parse(yaml).unwrap();
        let json = Pubspec::from_json(&json).unwrap();
        assert_eq!(json.name, yaml.name);
        assert_eq!(
            json.version.as_ref().map(|v| v.to_string()),
            yaml.version.as_ref().map(|v| v.to_string())
        );
        assert_eq!(
            json.environment_sdk.as_ref().map(|c| c.to_string()),
            yaml.environment_sdk.as_ref().map(|c| c.to_string())
        );
        assert_eq!(
            json.environment_flutter.as_ref().map(|c| c.to_string()),
            yaml.environment_flutter.as_ref().map(|c| c.to_string())
        );
        let summarize = |spec: &Pubspec| {
            let mut rows: Vec<String> = Vec::new();
            for (name, dep) in spec
                .dependencies
                .iter()
                .chain(spec.dev_dependencies.iter())
                .chain(spec.dependency_overrides.iter())
            {
                rows.push(format!(
                    "{name} {} {}",
                    dep.constraint_text.clone().unwrap_or_default(),
                    dep.source.label()
                ));
            }
            rows
        };
        assert_eq!(summarize(&json), summarize(&yaml));
    }

    #[test]
    fn parses_pubspec() {
        let p = Pubspec::parse(SAMPLE).unwrap();
        assert_eq!(p.name, "sample");
        assert_eq!(p.version.as_ref().unwrap().to_string(), "1.0.0+1");
        assert_eq!(
            p.environment_sdk.as_ref().unwrap().to_string(),
            ">=3.14.2 <4.0.0"
        );
        assert_eq!(p.dependencies.len(), 3);
        assert_eq!(
            p.dependencies["flutter"].source,
            Source::Sdk {
                sdk: "flutter".into()
            }
        );
        assert!(
            p.dependencies["http"]
                .constraint
                .allows(&crate::version::Version::parse("1.5.0").unwrap())
        );
        assert_eq!(p.dev_dependencies.len(), 2);
        assert_eq!(p.language_version(), "3.14");
    }

    #[test]
    fn parses_sources() {
        let text = r#"name: x
dependencies:
  a: {path: ../a}
  b: {git: {url: https://example.com/b.git, ref: main}}
  c: {git: https://example.com/c.git}
  d: {hosted: {url: https://my.pub, name: d}, version: ^2.0.0}
dependency_overrides:
  a: {path: ../a2}
"#;
        let p = Pubspec::parse(text).unwrap();
        assert_eq!(
            p.dependencies["a"].source,
            Source::Path {
                path: "../a".into()
            }
        );
        assert_eq!(
            p.dependencies["b"].source,
            Source::Git {
                url: "https://example.com/b.git".into(),
                reference: Some("main".into()),
                path: None
            }
        );
        assert_eq!(
            p.dependencies["d"].source,
            Source::Hosted {
                url: Some("https://my.pub".into())
            }
        );
        assert_eq!(p.dependencies["d"].constraint.to_string(), ">=2.0.0 <3.0.0");
        assert_eq!(p.dependency_overrides["a"].kind, DepKind::Override);
    }

    #[test]
    fn adds_and_replaces_dependencies() {
        let out = set_dependency(SAMPLE, "dependencies", "dio", "^5.4.0");
        let p = Pubspec::parse(&out).unwrap();
        assert_eq!(
            p.dependencies["dio"].constraint_text.as_deref(),
            Some("^5.4.0")
        );
        assert!(out.contains("  # cupertino icons\n"));
        // dev section untouched
        assert!(out.contains("dev_dependencies:\n  flutter_test:"));

        let out = set_dependency(&out, "dependencies", "http", "^1.6.0");
        let p = Pubspec::parse(&out).unwrap();
        assert_eq!(
            p.dependencies["http"].constraint_text.as_deref(),
            Some("^1.6.0")
        );
        assert_eq!(out.matches("  http:").count(), 1);
    }

    #[test]
    fn replaces_mapping_entry_entirely() {
        let out = set_dependency(SAMPLE, "dependencies", "flutter", "^9.0.0");
        let p = Pubspec::parse(&out).unwrap();
        assert_eq!(
            p.dependencies["flutter"].source,
            Source::Hosted { url: None }
        );
        assert!(!out.contains("  flutter:\n    sdk: flutter"));
    }

    #[test]
    fn removes_dependencies() {
        let out = remove_dependency(SAMPLE, "dependencies", "http");
        let p = Pubspec::parse(&out).unwrap();
        assert!(!p.dependencies.contains_key("http"));
        assert!(p.dependencies.contains_key("cupertino_icons"));
        assert!(out.contains("# cupertino icons"));

        let out = remove_dependency(&out, "dev_dependencies", "flutter_lints");
        let p = Pubspec::parse(&out).unwrap();
        assert!(!p.dev_dependencies.contains_key("flutter_lints"));
    }

    #[test]
    fn creates_missing_section() {
        let out = set_dependency("name: x\n", "dev_dependencies", "test", "^1.25.0");
        let p = Pubspec::parse(&out).unwrap();
        assert_eq!(
            p.dev_dependencies["test"].constraint_text.as_deref(),
            Some("^1.25.0")
        );
    }

    #[test]
    fn edits_mappings_with_existing_indentation() {
        let text = "name: x\ndependencies:\n    http: ^1.0.0\n    local:\n        path: ../p\n";
        let out = set_dependency(text, "dependencies", "dio", "^5.0.0");
        let p = Pubspec::parse(&out).unwrap();
        assert_eq!(
            p.dependencies["dio"].constraint_text.as_deref(),
            Some("^5.0.0")
        );
        assert!(out.contains("    dio: ^5.0.0"), "{out}");

        let out = remove_dependency(&out, "dependencies", "http");
        let p = Pubspec::parse(&out).unwrap();
        assert!(!p.dependencies.contains_key("http"));
        assert!(p.dependencies.contains_key("local"));
    }

    #[test]
    fn edits_inline_dependency_sections() {
        let text = "name: x\ndependencies: {http: ^1.0.0}\n";
        let out = set_dependency(text, "dependencies", "dio", "^5.0.0");
        let p = Pubspec::parse(&out).unwrap();
        assert!(p.dependencies.contains_key("http"));
        assert!(p.dependencies.contains_key("dio"));
        assert_eq!(out.matches("dependencies:").count(), 1);

        let out = remove_dependency(&out, "dependencies", "http");
        let p = Pubspec::parse(&out).unwrap();
        assert!(!p.dependencies.contains_key("http"));
        assert!(p.dependencies.contains_key("dio"));
    }

    #[test]
    fn spans_blank_lines_inside_mappings() {
        let text = "name: x\ndependencies:\n  demo:\n    path: ../demo\n\n    version: ^2.0.0\n";
        let out = set_dependency(text, "dependencies", "demo", "^9.0.0");
        let p = Pubspec::parse(&out).unwrap();
        assert_eq!(
            p.dependencies["demo"].constraint_text.as_deref(),
            Some("^9.0.0")
        );
        assert!(!out.contains("version: ^2.0.0"), "{out}");
    }

    #[test]
    fn keeps_version_on_non_hosted_sources() {
        let text = "name: x\ndependencies:\n  a: {path: ../a, version: ^2.0.0}\n  b: {git: {url: u, ref: main}, version: ^3.0.0}\n  c: {sdk: flutter, version: ^4.0.0}\n";
        let p = Pubspec::parse(text).unwrap();
        assert_eq!(
            p.dependencies["a"].constraint_text.as_deref(),
            Some("^2.0.0")
        );
        assert_eq!(
            p.dependencies["b"].constraint_text.as_deref(),
            Some("^3.0.0")
        );
        assert_eq!(
            p.dependencies["c"].constraint_text.as_deref(),
            Some("^4.0.0")
        );
    }

    #[test]
    fn rejects_git_tag_pattern() {
        let text = "name: x\ndependencies:\n  a: {git: {url: u, tag_pattern: 'v{{version}}'}}\n";
        assert!(Pubspec::parse(text).is_err());
    }

    #[test]
    fn quotes_ambiguous_constraints() {
        assert_eq!(render_constraint(">=1.0.0 <2.0.0"), "'>=1.0.0 <2.0.0'");
        assert_eq!(render_constraint("^1.2.3"), "^1.2.3");
        assert_eq!(render_constraint("123"), "'123'");
        assert_eq!(render_constraint("true"), "'true'");
        assert_eq!(render_constraint("null"), "'null'");
    }

    #[test]
    fn rejects_invalid_package_names() {
        assert!(Pubspec::parse("name: ../evil\n").is_err());
        assert!(Pubspec::parse("name: app\ndependencies:\n  ../evil: ^1.0.0\n").is_err());
        assert!(Pubspec::parse("name: app\ndependencies:\n  a/b: ^1.0.0\n").is_err());
        assert!(Pubspec::parse("name: app\ndependencies:\n  123: any\n").is_err());
    }

    #[test]
    fn edits_sections_with_header_and_column_zero_comments() {
        let text = "name: x\ndependencies: # runtime\n  flutter:\n    sdk: flutter\n# local packages\n  http: ^1.0.0\n\n# dev section\ndev_dependencies:\n  test: ^1.0.0\n";
        let out = set_dependency(text, "dependencies", "http", "^1.5.0");
        let p = Pubspec::parse(&out).unwrap();
        assert_eq!(out.matches("dependencies:").count(), 2); // dependencies + dev_dependencies
        assert_eq!(out.matches("  http:").count(), 1);
        assert_eq!(
            p.dependencies["http"].constraint_text.as_deref(),
            Some("^1.5.0")
        );

        let out = set_dependency(&out, "dependencies", "dio", "^5.0.0");
        assert!(
            out.contains("  dio: ^5.0.0\n\n# dev section\ndev_dependencies:"),
            "{out}"
        );

        let out = remove_dependency(&out, "dependencies", "http");
        let p = Pubspec::parse(&out).unwrap();
        assert!(!p.dependencies.contains_key("http"));
        assert!(p.dependencies.contains_key("dio"));
    }
}
