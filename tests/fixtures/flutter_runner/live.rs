use serde_json::Value;
use std::{fs, path::Path};

// Use the same versions in the offline projects and the CI cache seed.
pub(super) fn dependencies(sdk: &Path, names: &[&str]) -> String {
    let version: Value = serde_json::from_reader(
        fs::File::open(sdk.join("bin/cache/flutter.version.json")).unwrap(),
    )
    .unwrap();
    let manifest = match version["frameworkVersion"].as_str().unwrap() {
        "3.47.9" => include_str!("live_pubspec-3.47.9.yaml"),
        _ => include_str!("live_pubspec.yaml"),
    };
    let seed: Value = serde_norway::from_str(manifest).unwrap();
    names
        .iter()
        .map(|&name| {
            let pin = seed["dependencies"][name].as_str().unwrap();
            format!("  {name}: {pin}\n")
        })
        .collect()
}
