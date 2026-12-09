//! `flux.yaml` script configuration and execution.

use anyhow::{Context, Result, bail};
use serde_norway::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Returned when a user script finishes with a non-zero exit code.
#[derive(Debug)]
pub struct ScriptExit(pub i32);

impl fmt::Display for ScriptExit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "script exited with status {}", self.0)
    }
}

impl std::error::Error for ScriptExit {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Script {
    pub run: String,
    pub description: Option<String>,
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub name: Option<String>,
    pub scripts: BTreeMap<String, Script>,
}

impl Config {
    pub fn parse(text: &str) -> Result<Self> {
        let value: Value = serde_norway::from_str(text)?;
        let Some(map) = value.as_mapping() else {
            bail!("flux.yaml must be a YAML mapping");
        };
        let name = map.get("name").and_then(Value::as_str).map(str::to_string);
        let mut scripts = BTreeMap::new();
        if let Some(Value::Mapping(entries)) = map.get("scripts") {
            for (key, value) in entries {
                let Some(name) = key.as_str() else {
                    bail!("script names must be strings");
                };
                scripts.insert(name.to_string(), parse_script(name, value)?);
            }
        } else if let Some(other) = map.get("scripts")
            && !other.is_null()
        {
            bail!("`scripts` must be a mapping");
        }
        Ok(Self { name, scripts })
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("parsing {}", path.display()))
    }

    /// Extract scripts from a `flux:` section in a `pubspec.yaml` file.
    /// Returns `None` if no `flux:` section exists.
    pub fn from_pubspec(text: &str) -> Result<Option<Self>> {
        let value: Value = serde_norway::from_str(text)?;
        let Some(map) = value.as_mapping() else {
            return Ok(None);
        };
        let Some(flux) = map.get("flux") else {
            return Ok(None);
        };
        let Some(flux_map) = flux.as_mapping() else {
            bail!("`flux` in pubspec.yaml must be a mapping");
        };
        let mut scripts = BTreeMap::new();
        if let Some(Value::Mapping(entries)) = flux_map.get("scripts") {
            for (key, value) in entries {
                let Some(name) = key.as_str() else {
                    bail!("script names must be strings");
                };
                scripts.insert(name.to_string(), parse_script(name, value)?);
            }
        } else if let Some(other) = flux_map.get("scripts")
            && !other.is_null()
        {
            bail!("`flux.scripts` in pubspec.yaml must be a mapping");
        }
        Ok(Some(Self {
            name: None,
            scripts,
        }))
    }
}

fn parse_script(name: &str, value: &Value) -> Result<Script> {
    match value {
        Value::String(run) if !run.trim().is_empty() => Ok(Script {
            run: run.clone(),
            description: None,
            env: BTreeMap::new(),
        }),
        Value::String(_) => bail!("script `{name}` has an empty command"),
        Value::Mapping(map) => {
            let run = map
                .get("run")
                .and_then(Value::as_str)
                .with_context(|| format!("script `{name}` is missing `run`"))?
                .to_string();
            if run.trim().is_empty() {
                bail!("script `{name}` has an empty command");
            }
            let description = map
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_string);
            let mut env = BTreeMap::new();
            if let Some(Value::Mapping(entries)) = map.get("env") {
                for (key, value) in entries {
                    let (Some(key), Some(value)) = (key.as_str(), scalar(value)) else {
                        bail!("script `{name}` has an invalid `env` entry");
                    };
                    env.insert(key.to_string(), value);
                }
            }
            Ok(Script {
                run,
                description,
                env,
            })
        }
        _ => bail!("script `{name}` must be a string or mapping"),
    }
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Walk up from `start` looking for `flux.yaml`, then falling back to
/// `pubspec.yaml` with a `flux:` scripts section.
pub fn find_config(start: &Path) -> Result<Option<(PathBuf, Config)>> {
    for dir in start.ancestors() {
        let path = dir.join("flux.yaml");
        if path.is_file() {
            return Ok(Some((dir.to_path_buf(), Config::load(&path)?)));
        }
    }
    for dir in start.ancestors() {
        let path = dir.join("pubspec.yaml");
        if path.is_file() {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            if let Some(config) = Config::from_pubspec(&text)
                .with_context(|| format!("parsing {} flux scripts", path.display()))?
            {
                return Ok(Some((dir.to_path_buf(), config)));
            }
        }
    }
    Ok(None)
}

pub fn init(dir: &Path, name: Option<String>) -> Result<PathBuf> {
    let path = dir.join("flux.yaml");
    if path.exists() {
        bail!("{} already exists", path.display());
    }
    let name = name.unwrap_or_else(|| {
        dir.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "app".into())
    });
    let contents = format!(
        "# flux scripts — run with `flux run <script>`\nname: {}\nscripts:\n  get: flux get\n  test: flutter test\n  analyze: dart analyze\n  build: flutter build apk\n",
        crate::pubspec::render_constraint(&name)
    );
    std::fs::write(&path, contents).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

pub fn print_list(config: &Config) {
    if config.scripts.is_empty() {
        println!("No scripts defined in flux.yaml or pubspec.yaml.");
        return;
    }
    let width = config.scripts.keys().map(String::len).max().unwrap_or(0);
    for (name, script) in &config.scripts {
        match &script.description {
            Some(description) => println!("{name:width$}  {description}"),
            None => println!("{name}"),
        }
    }
}

pub fn execute(project_dir: &Path, config: &Config, name: &str, args: &[String]) -> Result<()> {
    let Some(script) = config.scripts.get(name) else {
        let available = config
            .scripts
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if available.is_empty() {
            bail!("script `{name}` is not defined in flux.yaml or pubspec.yaml");
        }
        bail!(
            "script `{name}` is not defined in flux.yaml or pubspec.yaml (available: {available})"
        );
    };

    let mut command = build_shell_command(&script.run, name, args);
    command
        .current_dir(project_dir)
        .env("FLUX_ROOT", project_dir)
        .env("FLUX_SCRIPT", name)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    for (key, value) in &script.env {
        command.env(key, value);
    }
    let status = command
        .status()
        .with_context(|| format!("running script `{name}`"))?;
    if !status.success() {
        return Err(ScriptExit(status.code().unwrap_or(1)).into());
    }
    Ok(())
}

#[cfg(not(windows))]
fn build_shell_command(run: &str, name: &str, args: &[String]) -> Command {
    let program = if uses_positional(run) {
        run.to_string()
    } else {
        format!("{run} \"$@\"")
    };
    let mut command = Command::new("sh");
    command.arg("-c").arg(program).arg(name).args(args);
    command
}

#[cfg(windows)]
fn build_shell_command(run: &str, _name: &str, args: &[String]) -> Command {
    let mut command = Command::new("cmd");
    command.arg("/C").arg(run).args(args);
    command
}

fn uses_positional(command: &str) -> bool {
    command.contains("$@")
        || command.contains("${@}")
        || command.contains("$*")
        || command.contains("${*}")
        || (1..=9).any(|index| {
            command.contains(&format!("${index}")) || command.contains(&format!("${{{index}"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"name: demo
scripts:
  test: flutter test
  analyze:
    run: dart analyze
    description: Static analysis
    env:
      CI: "1"
"#;

    #[test]
    fn parses_scripts() {
        let config = Config::parse(CONFIG).unwrap();
        assert_eq!(config.name.as_deref(), Some("demo"));
        assert_eq!(config.scripts["test"].run, "flutter test");
        assert_eq!(
            config.scripts["analyze"].description.as_deref(),
            Some("Static analysis")
        );
        assert_eq!(config.scripts["analyze"].env["CI"], "1");
    }

    #[test]
    fn quotes_initialized_names() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path(), Some("demo: tools".into())).unwrap();
        let config = Config::load(&dir.path().join("flux.yaml")).unwrap();
        assert_eq!(config.name.as_deref(), Some("demo: tools"));

        let dir2 = tempfile::tempdir().unwrap();
        init(dir2.path(), Some("1234".into())).unwrap();
        let config2 = Config::load(&dir2.path().join("flux.yaml")).unwrap();
        assert_eq!(config2.name.as_deref(), Some("1234"));
    }

    #[test]
    fn detects_positional_arguments() {
        assert!(uses_positional("echo $1"));
        assert!(uses_positional("echo ${1:-default}"));
        assert!(uses_positional("run \"$@\""));
        assert!(uses_positional("run \"$*\""));
        assert!(uses_positional("run \"${*}\""));
        assert!(!uses_positional("flutter test"));
    }

    #[test]
    fn returns_script_exit_code_without_aborting_process() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::parse("scripts:\n  fail: exit 7\n").unwrap();
        let err = execute(dir.path(), &config, "fail", &[]).unwrap_err();
        assert_eq!(err.downcast_ref::<ScriptExit>().unwrap().0, 7);
    }

    #[test]
    fn rejects_invalid_scripts() {
        assert!(Config::parse("scripts:\n  broken:\n    description: nope\n").is_err());
        assert!(Config::parse("scripts:\n  empty: ''\n").is_err());
    }

    #[test]
    fn initializes_and_finds_configs() {
        let dir = tempfile::tempdir().unwrap();
        let path = init(dir.path(), Some("demo".into())).unwrap();
        assert!(path.is_file());
        assert!(init(dir.path(), None).is_err());

        let nested = dir.path().join("a/b");
        std::fs::create_dir_all(&nested).unwrap();
        let (found_dir, config) = find_config(&nested).unwrap().unwrap();
        assert_eq!(found_dir, dir.path());
        assert_eq!(config.scripts["test"].run, "flutter test");
    }

    const PUBSPEC_WITH_FLUX: &str = r#"name: my_app
description: A Flutter app
publish_to: 'none'
version: 1.0.0+1

environment:
  sdk: ^3.14.2

dependencies:
  flutter:
    sdk: flutter

flux:
  scripts:
    test: flutter test
    analyze:
      run: dart analyze
      description: Static analysis
      env:
        CI: "1"
"#;

    #[test]
    fn parses_scripts_from_pubspec() {
        let config = Config::from_pubspec(PUBSPEC_WITH_FLUX).unwrap().unwrap();
        assert_eq!(config.scripts["test"].run, "flutter test");
        assert_eq!(
            config.scripts["analyze"].description.as_deref(),
            Some("Static analysis")
        );
        assert_eq!(config.scripts["analyze"].env["CI"], "1");
    }

    #[test]
    fn from_pubspec_returns_none_without_flux_section() {
        let text = "name: my_app\nenvironment:\n  sdk: ^3.14.2\n";
        assert!(Config::from_pubspec(text).unwrap().is_none());
    }

    #[test]
    fn from_pubspec_returns_empty_config_for_flux_without_scripts() {
        let text = "name: my_app\nflux:\n  other: value\n";
        let config = Config::from_pubspec(text).unwrap().unwrap();
        assert!(config.scripts.is_empty());
    }

    #[test]
    fn from_pubspec_rejects_malformed_scripts() {
        let text = "name: my_app\nflux:\n  scripts: not_a_mapping\n";
        assert!(Config::from_pubspec(text).is_err());
    }

    #[test]
    fn find_config_falls_back_to_pubspec() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pubspec.yaml"), PUBSPEC_WITH_FLUX).unwrap();
        let (found_dir, config) = find_config(dir.path()).unwrap().unwrap();
        assert_eq!(found_dir, dir.path());
        assert_eq!(config.scripts["test"].run, "flutter test");
    }

    #[test]
    fn find_config_prefers_flux_yaml_over_pubspec() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pubspec.yaml"), PUBSPEC_WITH_FLUX).unwrap();
        std::fs::write(
            dir.path().join("flux.yaml"),
            "scripts:\n  lint: dart lint\n",
        )
        .unwrap();
        let (_, config) = find_config(dir.path()).unwrap().unwrap();
        assert!(config.scripts.contains_key("lint"));
        assert!(!config.scripts.contains_key("test"));
    }
}
