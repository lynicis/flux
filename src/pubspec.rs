//! `pubspec.yaml` model and comment-preserving dependency edits.

use crate::version::{Version, VersionConstraint};
use anyhow::{Context, Result, bail};
use serde_norway::{Mapping, Value};
use std::collections::BTreeMap;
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

#[derive(Clone, Debug)]
pub struct Dependency {
    pub source: Source,
    pub constraint: VersionConstraint,
    /// The constraint exactly as written, for rewriting and diagnostics.
    pub constraint_text: Option<String>,
    pub kind: DepKind,
}

#[derive(Clone, Debug, Default)]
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
        Self::from_value(&value)
    }

    pub fn from_value(value: &Value) -> Result<Self> {
        let map = value
            .as_mapping()
            .context("pubspec must be a YAML mapping")?;
        let name = get_string(map, "name").context("pubspec is missing `name`")?;
        validate_package_name(&name)?;
        let version = get_string(map, "version")
            .map(|v| Version::parse(&v))
            .transpose()
            .context("invalid `version`")?;

        let (environment_sdk, environment_flutter) = match map.get("environment") {
            Some(Value::Mapping(env)) => (
                get_string(env, "sdk")
                    .map(|s| VersionConstraint::parse(&s))
                    .transpose()
                    .context("invalid environment.sdk")?,
                get_string(env, "flutter")
                    .map(|s| VersionConstraint::parse(&s))
                    .transpose()
                    .context("invalid environment.flutter")?,
            ),
            Some(Value::String(s)) => (Some(VersionConstraint::parse(s)?), None),
            Some(Value::Null) | None => (None, None),
            Some(_) => bail!("`environment` must be a mapping"),
        };

        let has_workspace = map.contains_key("workspace")
            || get_string(map, "resolution").as_deref() == Some("workspace");

        let mut spec = Self {
            name,
            version,
            environment_sdk,
            environment_flutter,
            has_workspace,
            ..Default::default()
        };
        for (key, kind, target) in [
            ("dependencies", DepKind::Main, &mut spec.dependencies),
            ("dev_dependencies", DepKind::Dev, &mut spec.dev_dependencies),
            (
                "dependency_overrides",
                DepKind::Override,
                &mut spec.dependency_overrides,
            ),
        ] {
            if let Some(Value::Mapping(deps)) = map.get(key) {
                for (dep_name, dep_value) in deps {
                    let dep_name = dep_name
                        .as_str()
                        .with_context(|| format!("`{key}` keys must be strings"))?;
                    validate_package_name(dep_name)?;
                    let dep = parse_dependency(dep_name, dep_value, kind)
                        .with_context(|| format!("dependency `{dep_name}`"))?;
                    target.insert(dep_name.to_string(), dep);
                }
            } else if let Some(other) = map.get(key)
                && !other.is_null()
            {
                bail!("`{key}` must be a mapping");
            }
        }
        Ok(spec)
    }

    pub fn dependency(&self, name: &str) -> Option<&Dependency> {
        self.dependencies
            .get(name)
            .or_else(|| self.dev_dependencies.get(name))
            .or_else(|| self.dependency_overrides.get(name))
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

fn parse_dependency(name: &str, value: &Value, kind: DepKind) -> Result<Dependency> {
    match value {
        Value::String(s) => Ok(Dependency {
            source: Source::Hosted { url: None },
            constraint: VersionConstraint::parse(s)?,
            constraint_text: Some(s.clone()),
            kind,
        }),
        Value::Null => Ok(Dependency {
            source: Source::Hosted { url: None },
            constraint: VersionConstraint::any(),
            constraint_text: None,
            kind,
        }),
        Value::Mapping(map) => {
            // `version` applies to every source kind, so parse it once.
            let version = get_string(map, "version");
            let constraint = match &version {
                Some(v) => VersionConstraint::parse(v)?,
                None => VersionConstraint::any(),
            };
            if let Some(sdk) = get_string(map, "sdk") {
                return Ok(Dependency {
                    source: Source::Sdk { sdk },
                    constraint,
                    constraint_text: version,
                    kind,
                });
            }
            if let Some(path) = get_string(map, "path") {
                return Ok(Dependency {
                    source: Source::Path { path },
                    constraint,
                    constraint_text: version,
                    kind,
                });
            }
            if let Some(git) = map.get("git") {
                let (url, reference, path) = match git {
                    Value::String(url) => (url.clone(), None, None),
                    Value::Mapping(g) => {
                        if g.contains_key("tag_pattern") {
                            bail!("git `tag_pattern` dependencies are not supported");
                        }
                        (
                            get_string(g, "url").context("git dependency is missing `url`")?,
                            get_string(g, "ref"),
                            get_string(g, "path"),
                        )
                    }
                    _ => bail!("`git` must be a URL or mapping"),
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
            let hosted = match map.get("hosted") {
                None | Some(Value::Null) => None,
                Some(Value::String(url)) => Some(url.clone()),
                Some(Value::Mapping(h)) => {
                    Some(get_string(h, "url").context("`hosted` mapping is missing `url`")?)
                }
                Some(_) => bail!("`hosted` must be a URL or mapping"),
            };
            let _ = name;
            Ok(Dependency {
                source: Source::Hosted { url: hosted },
                constraint,
                constraint_text: version,
                kind,
            })
        }
        _ => bail!("dependency must be a string or mapping"),
    }
}

fn get_string(map: &Mapping, key: &str) -> Option<String> {
    match map.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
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
