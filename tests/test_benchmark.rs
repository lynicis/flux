use anyhow::{Context, Result, bail, ensure};
use flux::sdk::Sdk;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

#[path = "fixtures/flutter_runner/oracle.rs"]
mod oracle;
#[path = "fixtures/flutter_runner/qualification.rs"]
mod qualification;
#[path = "fixtures/flutter_runner/qualification_host.rs"]
mod qualification_host;

const CALCULATOR: &str = include_str!("fixtures/standalone_test/calculator.dart");
const SUITE: &str = include_str!("fixtures/standalone_test/calculator_test.dart");
const FLUX: &str = env!("CARGO_BIN_EXE_flux");

fn run(command: &mut Command) -> Result<()> {
    let output = command
        .output()
        .with_context(|| format!("running {command:?}"))?;
    if !output.status.success() {
        bail!(
            "{command:?} failed with {}:\n{}{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

fn median_and_best(samples: &mut [f64]) -> (f64, f64) {
    samples.sort_by(f64::total_cmp);
    let len = samples.len();
    (
        (samples[(len - 1) / 2] + samples[len / 2]) / 2.0,
        samples[0],
    )
}

fn benchmark(
    sdk_root: &Path,
    dependency: &str,
    suite: &str,
    mut baseline: Command,
    label: &str,
    runs: usize,
) -> Result<()> {
    let project = tempfile::tempdir().context("creating benchmark project")?;
    let root = project.path();
    fs::create_dir(root.join("lib"))?;
    fs::create_dir(root.join("test"))?;
    fs::write(root.join("lib/calculator.dart"), CALCULATOR)?;
    fs::write(root.join("test/calculator_test.dart"), suite)?;
    fs::write(
        root.join("pubspec.yaml"),
        format!(
            "name: my_app\nenvironment:\n  sdk: '>=3.0.0 <4.0.0'\ndev_dependencies:\n  {dependency}\n"
        ),
    )?;

    run(Command::new(FLUX)
        .current_dir(root)
        .env("FLUTTER_ROOT", sdk_root)
        .arg("get"))?;
    let mut flux_test = Command::new(FLUX);
    flux_test
        .current_dir(root)
        .env("FLUTTER_ROOT", sdk_root)
        .arg("test");
    baseline.current_dir(root);
    let mut commands = [baseline, flux_test];
    for command in &mut commands {
        run(command)?;
    }

    let mut samples = [Vec::with_capacity(runs), Vec::with_capacity(runs)];
    for round in 0..runs {
        for index in [round % 2, 1 - round % 2] {
            let start = Instant::now();
            run(&mut commands[index])?;
            samples[index].push(start.elapsed().as_secs_f64() * 1000.0);
        }
    }

    let (baseline_median, baseline_best) = median_and_best(&mut samples[0]);
    let (flux_median, flux_best) = median_and_best(&mut samples[1]);
    println!("\n| Command | Median | Best |");
    println!("| --- | ---: | ---: |");
    println!("| {label} | {baseline_median:.2} ms | {baseline_best:.2} ms |");
    println!("| flux test | {flux_median:.2} ms | {flux_best:.2} ms |");
    println!(
        "Flux median minus baseline: {:+.2} ms",
        flux_median - baseline_median
    );
    Ok(())
}

#[test]
#[ignore = "requires the Flutter SDK and pub.dev access"]
fn flux_test_vs_sdk_runners() -> Result<()> {
    let runs = std::env::var("FLUX_BENCHMARK_RUNS")
        .ok()
        .map(|value| value.parse::<usize>())
        .transpose()
        .context("parsing FLUX_BENCHMARK_RUNS")?
        .unwrap_or(5);
    ensure!(runs > 0, "FLUX_BENCHMARK_RUNS must be positive");

    let sdk = Sdk::detect()?;
    let root = sdk
        .flutter_root
        .context("the test benchmarks require Flutter")?
        .canonicalize()?;
    let mut dart = Command::new(root.join("bin/cache/dart-sdk/bin").join(if cfg!(windows) {
        "dart.exe"
    } else {
        "dart"
    }));
    dart.arg("test");
    let mut flutter = Command::new(root.join("bin").join(if cfg!(windows) {
        "flutter.bat"
    } else {
        "flutter"
    }));
    flutter.args(["test", "--no-pub"]);

    let flutter_version = sdk
        .flutter_version
        .map_or_else(|| "unknown".to_string(), |version| version.to_string());
    println!(
        "\nFlutter {flutter_version}, Dart {}, flux {}",
        sdk.dart_version,
        env!("CARGO_PKG_VERSION")
    );
    println!("Runs per command: {runs} (after one warmup each)");
    benchmark(&root, "test: ^1.25.0", SUITE, dart, "dart test", runs)?;
    benchmark(
        &root,
        "flutter_test: {sdk: flutter}",
        &SUITE.replace(
            "package:test/test.dart",
            "package:flutter_test/flutter_test.dart",
        ),
        flutter,
        "flutter test --no-pub",
        runs,
    )
}

#[test]
fn qualification_uses_ratio_of_medians_and_keeps_slow_pairs_in_p95() {
    let (median, p95) = qualification::distribution(&[1, 3, 7, 100]);
    assert_eq!((median, p95), (5.0, 100));
    let (median, p95) = qualification::distribution(&[3]);
    assert_eq!((median, p95), (3.0, 3));
}

#[test]
fn qualification_rejects_fallback_wrong_compiler_and_missing_invocation_evidence() {
    let good = serde_json::json!({
        "version": 1, "route": "direct", "compiler": "daemon_incremental",
        "exit_code": 0, "recoveries": 0,
        "phases_us": {"admission": 0, "probe": 0, "compiler": 0, "bundle": 0,
            "hooks": 0, "native": 0, "assembly": 0, "workers": 0, "total": 1},
        "cache": {"kernel": ["miss"], "kernel_storage": ["pinned"]}
    });
    assert!(qualification::invocation(&good, "daemon_incremental", 0).is_ok());
    assert!(qualification::invocation(&serde_json::Value::Null, "daemon_incremental", 0).is_err());
    for (field, value) in [("route", "flutter_fallback"), ("compiler", "stateless")] {
        let mut invalid = good.clone();
        invalid[field] = serde_json::json!(value);
        assert!(qualification::invocation(&invalid, "daemon_incremental", 0).is_err());
    }
}

#[test]
fn qualification_detects_lost_duplicate_cases_and_worker_replay() {
    use flux::CaseName;
    use serde_json::json;

    let path = "test/duplicate_test.dart";
    let expected = oracle::Oracle {
        suites: [path.to_owned()].into(),
        cases: (0..2)
            .map(|_| {
                (
                    path.to_owned(),
                    CaseName::normalize("duplicate", std::iter::empty()),
                    "passed",
                )
            })
            .collect(),
        ..Default::default()
    };
    let case = json!({"suite": path, "name": "duplicate", "outcome": "passed"});
    let mut evidence = json!({
        "selected": [{"path":path}], "uncompiled": [], "worker_launches": [path],
        "cases": [case, case],
    });
    expected.compare(&evidence).unwrap();
    evidence["cases"] = json!([case]);
    assert!(expected.compare(&evidence).is_err());
    evidence["cases"] = json!([case, case]);
    evidence["worker_launches"] = json!([path, path]);
    assert!(expected.compare(&evidence).is_err());
}

#[test]
#[ignore = "opt in with a release build, the seeded public SDK, and FLUX_QUALIFICATION_OUT"]
fn flutter_runner_public_smoke() -> Result<()> {
    qualification::run("smoke")
}

#[test]
#[ignore = "opt in: 10 warm pairs or three cold pairs per public workload and mode"]
fn flutter_runner_public_qualification() -> Result<()> {
    qualification::run("public")
}

#[test]
#[ignore = "opt in locally: controlled reference host and disposable private exports"]
fn flutter_runner_garage_qualification() -> Result<()> {
    qualification::run("garage")
}

#[test]
fn median_and_best_handle_one_odd_and_even_sample_counts() {
    assert_eq!(median_and_best(&mut [3.0]), (3.0, 3.0));
    assert_eq!(median_and_best(&mut [7.0, 3.0, 5.0]), (5.0, 3.0));
    assert_eq!(median_and_best(&mut [9.0, 3.0, 7.0, 5.0]), (6.0, 3.0));
}
