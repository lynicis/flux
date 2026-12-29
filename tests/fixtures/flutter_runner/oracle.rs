use anyhow::{Context, Result, ensure};
use flux::{CaseName, flutter_option_takes_value};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::{fs, path::Path, process::Command};

pub(super) fn oracle_defines<'a>(
    root: &Path,
    flutter: &'a Command,
) -> (Vec<&'a str>, Option<String>) {
    let mut values = Vec::new();
    let mut flavor = None;
    let mut args = flutter.get_args().skip(4);
    while let Some(arg) = args.next() {
        let arg = arg.to_str().unwrap();
        if arg == "--" {
            break;
        }
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg, None), |(name, value)| (name, Some(value)));
        let mut value = || inline.or_else(|| args.next()?.to_str()).unwrap();
        match name {
            "--dart-define" => {
                if let Some((_, value)) = value().split_once('=') {
                    values.push(value);
                }
            }
            "--flavor" => flavor = Some(value().to_owned()),
            _ if inline.is_none() && flutter_option_takes_value(arg.as_ref()) => {
                args.next();
            }
            _ => {}
        }
    }
    let flavor = flavor.or_else(|| {
        let manifest: Value =
            serde_norway::from_reader(fs::File::open(root.join("pubspec.yaml")).unwrap()).unwrap();
        manifest["flutter"]["default-flavor"]
            .as_str()
            .map(str::to_owned)
    });
    (values, flavor)
}

#[derive(Default)]
pub(super) struct Oracle {
    pub suites: BTreeSet<String>,
    pub(super) uncompiled: BTreeSet<String>,
    pub cases: Vec<(String, CaseName, &'static str)>,
    pub longest_case_ms: u64,
}

impl Oracle {
    pub(super) fn compare(&self, proof: &Value) -> Result<()> {
        for (field, expected) in [
            ("selected", self.suites.iter().collect::<Vec<_>>()),
            ("uncompiled", self.uncompiled.iter().collect()),
            (
                "worker_launches",
                self.suites.difference(&self.uncompiled).collect(),
            ),
        ] {
            let mut actual = proof[field]
                .as_array()
                .with_context(|| format!("missing {field} evidence"))?
                .iter()
                .map(|row| {
                    let path = if field == "selected" {
                        &row["path"]
                    } else {
                        row
                    };
                    path.as_str()
                        .with_context(|| format!("invalid {field} path"))
                })
                .collect::<Result<Vec<_>>>()?;
            actual.sort_unstable();
            ensure!(
                actual == expected,
                "{field} differs from Flutter (missing or replayed suite)"
            );
        }
        let mut cases = proof["cases"]
            .as_array()
            .context("missing case evidence")?
            .iter()
            .map(|row| {
                Ok((
                    row["suite"].as_str().context("invalid case suite")?,
                    CaseName::deserialize(&row["name"])?,
                    row["outcome"].as_str().context("invalid case outcome")?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        cases.sort_unstable();
        ensure!(
            cases.len() == self.cases.len()
                && cases.iter().zip(&self.cases).all(
                    |((path, name, outcome), (expected_path, expected_name, expected_outcome))| {
                        *path == expected_path
                            && name == expected_name
                            && outcome == expected_outcome
                    }
                ),
            "case multiset differs from Flutter (suite, full name, or outcome)"
        );
        Ok(())
    }
}

pub(super) fn oracle<'a>(
    root: &Path,
    stdout: &[u8],
    values: impl Iterator<Item = &'a str> + Clone,
) -> Oracle {
    let root = root.canonicalize().unwrap();
    let mut suites = BTreeMap::new();
    let mut running = BTreeMap::new();
    let mut suite_count = None;
    let mut done = false;
    let mut started = false;
    let mut result = Oracle::default();
    for line in std::str::from_utf8(stdout)
        .unwrap()
        .lines()
        .filter(|line| !line.is_empty())
    {
        let event: Value =
            serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}"));
        let id = |id: &Value| id.as_u64().unwrap();
        match event["type"].as_str().unwrap() {
            "start" => {
                assert!(!started);
                started = true;
            }
            "suite" => {
                let row = &event["suite"];
                let raw = row["path"].as_str().unwrap();
                let path = if raw.starts_with("file://") {
                    url::Url::parse(raw).unwrap().to_file_path().unwrap()
                } else {
                    root.join(raw)
                };
                let relative = path
                    .canonicalize()
                    .unwrap()
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                let relative = if cfg!(windows) {
                    relative.replace('\\', "/")
                } else {
                    relative
                };
                assert!(
                    result.suites.insert(relative.clone()),
                    "Flutter reported the same suite twice: {raw}"
                );
                assert!(
                    suites
                        .insert(id(&row["id"]), (relative, format!("loading {raw}")))
                        .is_none()
                );
            }
            "allSuites" => assert!(suite_count.replace(id(&event["count"])).is_none()),
            "testStart" => {
                let row = &event["test"];
                let (path, load_name) = &suites[&id(&row["suiteID"])];
                let name = row["name"].as_str().unwrap();
                let loading = row["groupIDs"].as_array().unwrap().is_empty() && name == load_name;
                assert!(
                    running
                        .insert(
                            id(&row["id"]),
                            (
                                path.clone(),
                                CaseName::normalize(name, values.clone()),
                                loading,
                                id(&event["time"]),
                            ),
                        )
                        .is_none()
                );
            }
            "testDone" => {
                let (path, name, loading, began) = running
                    .remove(&id(&event["testID"]))
                    .expect("completion for unknown test");
                let outcome = match (
                    event["result"].as_str().unwrap(),
                    event["skipped"].as_bool().unwrap(),
                ) {
                    ("success", false) => "passed",
                    ("success", true) => "skipped",
                    ("failure" | "error", false) => "failed",
                    state => panic!("unknown Flutter test outcome: {state:?}"),
                };
                if loading {
                    if outcome == "failed" {
                        result.uncompiled.insert(path);
                    }
                } else if !event["hidden"].as_bool().unwrap() {
                    result.longest_case_ms = result.longest_case_ms.max(id(&event["time"]) - began);
                    result.cases.push((path, name, outcome));
                }
            }
            "done" => {
                assert!(!done);
                done = true;
            }
            "group" | "error" | "print" | "debug" => {}
            kind => panic!("unknown Flutter JSON event: {kind}"),
        }
    }
    assert!(
        started && done && running.is_empty() && suite_count == Some(suites.len() as u64),
        "incomplete Flutter JSON reference"
    );
    // Flutter can charge a compiler restart to a neighboring loader that subsequently runs.
    for (path, _, _) in &result.cases {
        result.uncompiled.remove(path);
    }
    result.cases.sort_unstable();
    result
}
