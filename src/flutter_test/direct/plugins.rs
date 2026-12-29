use std::collections::{BTreeMap, HashSet};

use crate::version::{Version, VersionConstraint};
use anyhow::{Context, Result, bail, ensure};
use serde_norway::{Mapping, Value};

pub(super) struct Declaration<'a> {
    pub(super) name: &'a str,
    pub(super) plugin: Value,
    pub(super) environment: Value,
}

struct Platform<'a> {
    interface: &'a str,
    default: Option<&'a str>,
    inline: bool,
}

pub(super) fn validate(declarations: &[Declaration<'_>]) -> Result<()> {
    let mut packages = HashSet::new();
    let mut platforms = BTreeMap::new();
    for entry in declarations {
        let name = entry.name;
        validate_flutter_environment(&entry.environment)
            .with_context(|| format!("plugin {name}"))?;
        ensure!(package_name(name), "invalid plugin package name {name:?}");
        ensure!(
            packages.insert(name),
            "duplicate plugin declaration for {name}"
        );
        let spec = entry
            .plugin
            .as_mapping()
            .with_context(|| format!("plugin {name}: expected a mapping"))?;
        ensure!(
            !["androidPackage", "iosPrefix", "pluginClass"]
                .into_iter()
                .any(|key| spec.contains_key(key)),
            "plugin {name}: legacy or mixed plugin declarations are unsupported"
        );

        let implements = optional_string(spec, "implements", true, package_name)
            .with_context(|| format!("plugin {name}"))?;
        let fields = spec
            .get("platforms")
            .and_then(Value::as_mapping)
            .filter(|fields| !fields.is_empty())
            .with_context(|| format!("plugin {name}: expected a nonempty platforms mapping"))?;
        for (key, value) in fields {
            let platform = match key.as_str() {
                Some(key @ ("android" | "ios" | "linux" | "macos" | "windows" | "web")) => key,
                key => bail!("plugin {name}: unsupported platform {key:?}"),
            };
            let config = value
                .as_mapping()
                .with_context(|| format!("plugin {name}:{platform}: expected a mapping"))?;
            let entry = parse_platform(name, platform, implements, config)
                .with_context(|| format!("plugin {name}:{platform}"))?;
            platforms.insert((name, platform), entry);
        }
    }

    // No registration runs on the qualified JIT paths. Reject competing
    // candidates rather than replaying Flutter's direct-dependency tiebreaks.
    let mut candidates = BTreeMap::new();
    for (&(name, platform), entry) in &platforms {
        if entry.inline {
            add_candidate(&mut candidates, entry.interface, platform, name)?;
        }
        if let Some(target) = entry.default {
            let endorsed = platforms.get(&(target, platform)).filter(|entry| {
                entry.inline && (entry.interface == name || entry.interface == target)
            });
            ensure!(
                endorsed.is_some(),
                "plugin {name}:{platform}: default package {target} has no compatible inline implementation"
            );
            add_candidate(&mut candidates, name, platform, target)?;
        }
    }
    Ok(())
}

fn validate_flutter_environment(environment: &Value) -> Result<()> {
    if environment.is_null() {
        return Ok(());
    }
    let fields = environment
        .as_mapping()
        .context("expected a plugin environment mapping")?;
    let Some(constraint) = fields.get("flutter").filter(|value| !value.is_null()) else {
        return Ok(());
    };
    let text = constraint
        .as_str()
        .context("expected a Flutter version constraint string")?
        .trim();
    if let Some(version) = text.strip_prefix('^') {
        Version::parse(version)?;
    } else if text != "any" {
        ensure!(
            !text.is_empty() && !text.contains(['|', '^']) && !text.eq_ignore_ascii_case("any"),
            "invalid Flutter version constraint"
        );
        VersionConstraint::parse(text)?;
    }
    Ok(())
}

fn add_candidate<'a>(
    candidates: &mut BTreeMap<(&'a str, &'a str), &'a str>,
    interface: &'a str,
    platform: &'a str,
    name: &'a str,
) -> Result<()> {
    let previous = candidates.entry((interface, platform)).or_insert(name);
    ensure!(
        *previous == name,
        "plugin {interface}:{platform} has competing implementations {previous} and {name}"
    );
    Ok(())
}

fn parse_platform<'a>(
    name: &'a str,
    platform: &str,
    implements: Option<&'a str>,
    config: &'a Mapping,
) -> Result<Platform<'a>> {
    // Match fields read by the pinned stock test tooling, not build-only extensions.
    let default = optional_string(config, "default_package", false, package_name)?;
    let native_class = optional_string(config, "pluginClass", platform != "web", identifier)?;
    let (native, dart) = if platform == "web" {
        let file = optional_string(config, "fileName", false, dart_file_name)?;
        ensure!(
            native_class.is_some() == file.is_some(),
            "web pluginClass and fileName must appear together"
        );
        (native_class.is_some(), false)
    } else {
        let dart_class = optional_string(config, "dartPluginClass", false, identifier)?;
        let file = optional_string(config, "dartFileName", true, dart_file_name)?;
        ensure!(
            file.is_none() || dart_class.is_some(),
            "dartFileName requires dartPluginClass"
        );
        if platform == "android" {
            let package = optional_string(config, "package", true, identifier)?;
            ensure!(
                native_class.is_some() == package.is_some(),
                "Android pluginClass and package must appear together"
            );
        }
        if platform == "windows"
            && let Some(variants) = config.get("supportedVariants").filter(|v| !v.is_null())
        {
            ensure!(
                variants
                    .as_sequence()
                    .is_some_and(|variants| variants.iter().all(Value::is_string)),
                "supportedVariants must be a list of strings"
            );
        }
        let ffi = optional_bool(config, "ffiPlugin")?;
        let shared =
            matches!(platform, "ios" | "macos") && optional_bool(config, "sharedDarwinSource")?;
        (
            native_class.is_some() || ffi || shared,
            dart_class.is_some(),
        )
    };
    let inline = native || dart;
    if let Some(target) = default {
        // Stock skips native constructors for default maps but still reads
        // the Dart class; both pins allow this explicit self-reference.
        let self_implementation = target == name && implements == Some(name) && dart && !native;
        ensure!(
            self_implementation || (!inline && implements.is_none() && target != name),
            "default_package {target} conflicts with an inline implementation, implements, or the package itself"
        );
    } else {
        ensure!(
            inline,
            "expected an inline implementation or default_package"
        );
    }
    Ok(Platform {
        interface: implements.unwrap_or(name),
        default,
        inline,
    })
}

fn optional_string<'a>(
    config: &'a Mapping,
    key: &str,
    nullable: bool,
    valid: fn(&str) -> bool,
) -> Result<Option<&'a str>> {
    match config.get(key) {
        None => Ok(None),
        Some(Value::Null) if nullable => Ok(None),
        Some(Value::String(value)) if valid(value) => Ok(Some(value)),
        _ => bail!("invalid {key}: expected a valid string"),
    }
}

fn optional_bool(config: &Mapping, key: &str) -> Result<bool> {
    match config.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        _ => bail!("invalid {key}: expected a boolean"),
    }
}

fn identifier(value: &str) -> bool {
    value.split('.').all(|segment| {
        let mut bytes = segment.bytes();
        bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'$'))
            && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'))
    })
}

fn package_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn dart_file_name(value: &str) -> bool {
    value.ends_with(".dart")
        && !value.contains("..")
        && value
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declarations(yaml: &[(&'static str, &str)]) -> Vec<Declaration<'static>> {
        yaml.iter()
            .map(|&(name, spec)| Declaration {
                name,
                plugin: serde_norway::from_str(spec).unwrap(),
                environment: Value::Null,
            })
            .collect()
    }

    #[test]
    fn validates_flutter_constraints_even_without_registration() {
        let mut plugin =
            declarations(&[("example", "platforms: {linux: {dartPluginClass: Example}}")]);
        for (environment, valid) in [
            ("flutter: '>=2.11.0 <4.0.0'", true),
            ("flutter: '^3.0.0'", true),
            ("flutter: any", true),
            ("flutter: null", true),
            ("false", false),
            ("flutter: false", false),
            ("flutter: 'not a version'", false),
            ("flutter: '^3.0.0 <4.0.0'", false),
            ("flutter: '3.0.0 || 3.1.0'", false),
        ] {
            plugin[0].environment = serde_norway::from_str(environment).unwrap();
            assert_eq!(validate(&plugin).is_ok(), valid, "{environment}");
        }
    }

    #[test]
    fn accepts_federated_plugins_with_different_platform_implementations() {
        validate(&declarations(&[
            ("example", "platforms:\n  android: {package: dev.example, pluginClass: Example}\n  ios: {ffiPlugin: true, sharedDarwinSource: true, swiftPackage: true}\n  macos: {default_package: example_macos}\n  windows: {default_package: example_windows}\n  web: {default_package: example_web}"),
            ("example_macos", "implements: example\nplatforms:\n  macos: {pluginClass: ExampleNative, dartPluginClass: ExampleDart, dartFileName: src/example.dart, fileName: ignored.dart}"),
            ("example_windows", "implements: example\nplatforms:\n  windows: {dartPluginClass: ExampleWindows, dartFileName: null, supportedVariants: [win32]}"),
            ("example_web", "implements: example\nplatforms:\n  web: {pluginClass: ExampleWeb, fileName: src/example_web.dart}"),
        ]))
        .unwrap();
    }

    #[test]
    fn accepts_stock_explicit_self_implementation_and_default() {
        validate(&declarations(&[(
            "example",
            "implements: example\nplatforms:\n  linux: {default_package: example, dartPluginClass: Example}",
        )]))
        .unwrap();
    }

    #[test]
    fn rejects_malformed_or_unrecognized_yaml_fields() {
        for yaml in [
            "platforms: null",
            "platforms: {linux: null}",
            "platforms: {other: {dartPluginClass: Example}}",
            "platforms: {linux: {dartPluginClass: null}}",
            "platforms: {linux: {dartPluginClass: Example, dartFileName: 123}}",
            "platforms: {linux: {dartPluginClass: Example, dartFileName: src/../example.dart}}",
            "platforms: {linux: {pluginClass: Example, dartFileName: example.dart}}",
            "platforms: {android: {pluginClass: Example, dartPluginClass: ExampleDart}}",
            "platforms: {android: {package: false, dartPluginClass: Example}}",
            "platforms: {ios: {ffiPlugin: true, sharedDarwinSource: 'true'}}",
            "platforms: {windows: {pluginClass: Example, supportedVariants: [win32, 1]}}",
            "platforms: {web: {pluginClass: Example, fileName: true}}",
            "implements: [example]\nplatforms: {linux: {ffiPlugin: true}}",
            "pluginClass: null\nplatforms: {linux: {ffiPlugin: true}}",
            "androidPackage: dev.example\niosPrefix: false\npluginClass: Example",
            "androidPackage: dev.example\npluginClass: Example",
        ] {
            assert!(
                validate(&declarations(&[("example", yaml)])).is_err(),
                "{yaml}"
            );
        }
    }

    #[test]
    fn rejects_contradictory_endorsements_on_any_platform() {
        for yaml in [
            "implements: other\nplatforms: {linux: {default_package: example}}",
            "platforms: {linux: {default_package: example, dartPluginClass: Example}}",
            "platforms: {linux: {default_package: example_impl, dartPluginClass: Example}}",
            "platforms: {linux: {default_package: example_impl}}",
        ] {
            assert!(
                validate(&declarations(&[
                    ("example", yaml),
                    (
                        "example_impl",
                        "implements: example\nplatforms: {macos: {dartPluginClass: Example}}"
                    ),
                ]))
                .is_err(),
                "{yaml}"
            );
        }
    }

    #[test]
    fn rejects_multiple_dart_candidates_even_with_an_endorsed_default() {
        let error = validate(&declarations(&[
            (
                "example",
                "platforms: {windows: {default_package: preferred}}",
            ),
            (
                "preferred",
                "implements: example\nplatforms: {windows: {dartPluginClass: Preferred}}",
            ),
            (
                "alternate",
                "implements: example\nplatforms: {windows: {dartPluginClass: Alternate}}",
            ),
        ]))
        .unwrap_err();
        assert!(error.to_string().contains("example:windows"));
    }
}
