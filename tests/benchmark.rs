use anyhow::{Context, Result, bail};
use std::path::Path;
use std::process::Command;
use std::time::Instant;

const FLUTTER: &str = "flutter pub get";
const FLUX: &str = "flux get";
const FLUTTER_CLEAN: &str = "flutter pub get (no .dart_tool)";
const FLUX_CLEAN: &str = "flux get (no .dart_tool)";
const FLUX_OFFLINE: &str = "flux get --offline";

#[derive(Clone, Copy, Debug)]
enum BenchmarkCommand {
    Flutter,
    Flux,
    FluxOffline,
}

struct Measurement {
    label: &'static str,
    median_ms: f64,
    best_ms: f64,
}

fn run(work: &Path, flux: &Path, command: BenchmarkCommand, clean: bool) -> Result<()> {
    if clean {
        let config = work.join(".dart_tool");
        if config.exists() {
            std::fs::remove_dir_all(config).context("removing .dart_tool")?;
        }
    }
    let mut process = match command {
        BenchmarkCommand::Flutter => {
            let mut process = Command::new("flutter");
            process.args(["pub", "get"]);
            process
        }
        BenchmarkCommand::Flux => {
            let mut process = Command::new(flux);
            process.arg("get");
            process
        }
        BenchmarkCommand::FluxOffline => {
            let mut process = Command::new(flux);
            process.args(["get", "--offline"]);
            process
        }
    };
    let output = process
        .current_dir(work)
        .output()
        .with_context(|| format!("running {command:?}"))?;
    if !output.status.success() {
        bail!(
            "{command:?} failed with {}:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

fn measure(
    work: &Path,
    flux: &Path,
    label: &'static str,
    command: BenchmarkCommand,
    clean: bool,
    runs: usize,
) -> Result<Measurement> {
    let mut samples = Vec::with_capacity(runs);
    for _ in 0..runs {
        let start = Instant::now();
        run(work, flux, command, clean)?;
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    samples.sort_by(f64::total_cmp);
    let middle = samples.len() / 2;
    let median_ms = if samples.len() % 2 == 0 {
        (samples[middle - 1] + samples[middle]) / 2.0
    } else {
        samples[middle]
    };
    Ok(Measurement {
        label,
        median_ms,
        best_ms: samples[0],
    })
}

fn baseline_ms(label: &str, results: &[Measurement]) -> f64 {
    let baseline = if label == FLUX_CLEAN {
        FLUTTER_CLEAN
    } else {
        FLUTTER
    };
    results
        .iter()
        .find(|result| result.label == baseline)
        .unwrap()
        .median_ms
}

fn version(program: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("running {}", program.display()))?;
    if !output.status.success() {
        bail!("{} --version failed", program.display());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .map(str::to_string)
        .with_context(|| format!("parsing version from {}", program.display()))
}

#[test]
#[ignore = "requires the Flutter SDK and pub.dev access"]
fn flutter_pub_get_vs_flux_get() -> Result<()> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixture = manifest.join("tests/fixtures/benchmark");
    let work = tempfile::tempdir().context("creating benchmark directory")?;
    std::fs::copy(
        fixture.join("pubspec.yaml"),
        work.path().join("pubspec.yaml"),
    )?;
    std::fs::copy(
        fixture.join("pubspec.lock"),
        work.path().join("pubspec.lock"),
    )?;

    let flux = Path::new(env!("CARGO_BIN_EXE_flux"));
    let flutter_version = version(Path::new("flutter"), &["--version"])?;
    let flux_version = version(flux, &["--version"])?;
    let runs = std::env::var("FLUX_BENCHMARK_RUNS")
        .ok()
        .map(|value| value.parse::<usize>())
        .transpose()
        .context("parsing FLUX_BENCHMARK_RUNS")?
        .unwrap_or(5);
    if runs == 0 {
        bail!("FLUX_BENCHMARK_RUNS must be positive");
    }

    run(work.path(), flux, BenchmarkCommand::Flutter, false)?;
    run(work.path(), flux, BenchmarkCommand::Flux, false)?;

    let rows = [
        (FLUTTER, BenchmarkCommand::Flutter, false),
        (FLUX, BenchmarkCommand::Flux, false),
        (FLUTTER_CLEAN, BenchmarkCommand::Flutter, true),
        (FLUX_CLEAN, BenchmarkCommand::Flux, true),
        (FLUX_OFFLINE, BenchmarkCommand::FluxOffline, false),
    ];
    let mut results = Vec::with_capacity(rows.len());
    for (label, command, clean) in rows {
        results.push(measure(work.path(), flux, label, command, clean, runs)?);
    }

    println!("\nFlutter {flutter_version}, flux {flux_version}");
    println!("Runs per command: {runs} (median shown)\n");
    println!("| Command | Median | Best | vs flutter pub get |");
    println!("| --- | ---: | ---: | ---: |");
    for result in &results {
        let relative = if result.label.starts_with("flutter") {
            "baseline".to_string()
        } else {
            format!(
                "{:.0}x faster",
                baseline_ms(result.label, &results) / result.median_ms
            )
        };
        println!(
            "| {} | {:.2} ms | {:.2} ms | {} |",
            result.label, result.median_ms, result.best_ms, relative
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_flux_row_uses_the_clean_flutter_baseline() {
        let results = [
            Measurement {
                label: FLUTTER,
                median_ms: 750.0,
                best_ms: 700.0,
            },
            Measurement {
                label: FLUTTER_CLEAN,
                median_ms: 800.0,
                best_ms: 760.0,
            },
        ];
        assert_eq!(baseline_ms(FLUX, &results), 750.0);
        assert_eq!(baseline_ms(FLUX_CLEAN, &results), 800.0);
        assert_eq!(baseline_ms(FLUX_OFFLINE, &results), 750.0);
    }
}
