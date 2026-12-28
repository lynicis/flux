use super::{
    FLUX,
    oracle::{Oracle, oracle, oracle_defines},
    run as checked,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::Instant,
};

const GARAGE_REVISION: &str = "8bb755f7f1e";
const GARAGE_DASHBOARD: &str = "test/ui/features/dashboard/widgets";
const GARAGE_SINGLE: &str = "test/ui/features/dashboard/widgets/vehicle_header_test.dart";
const PUBLIC_SINGLE: &str = "test/widgets/header_test.dart";
const PUBLIC_LIB: &str = "lib/header.dart";
const CI_VARIABLES: [&str; 4] = ["CI", "GITHUB_ACTIONS", "GITLAB_CI", "TF_BUILD"];

pub(super) fn distribution(samples: &[u64]) -> (f64, u64) {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let n = sorted.len();
    (
        (sorted[(n - 1) / 2] as f64 + sorted[n / 2] as f64) / 2.0,
        sorted[(n * 95).div_ceil(100) - 1],
    )
}

pub(super) fn invocation(proof: &Value, compiler: &str, code: i32) -> Result<()> {
    ensure!(
        proof["version"] == 1,
        "missing or unsupported invocation evidence"
    );
    ensure!(
        proof["route"] == "direct",
        "unexpected Flutter fallback or missing route"
    );
    ensure!(
        proof["compiler"] == compiler,
        "expected {compiler} compiler evidence"
    );
    ensure!(
        proof["recoveries"] == 0 && proof["exit_code"] == code,
        "recovery or wrong evidence exit code"
    );
    for phase in [
        "admission",
        "probe",
        "compiler",
        "bundle",
        "hooks",
        "native",
        "assembly",
        "workers",
        "total",
    ] {
        ensure!(
            proof["phases_us"][phase].is_u64(),
            "missing phase timing: {phase}"
        );
    }
    let decision = if compiler == "disk" { "hit" } else { "miss" };
    ensure!(
        proof["cache"]["kernel"] == json!([decision]),
        "wrong kernel cache decision"
    );
    let storage = &proof["cache"]["kernel_storage"];
    ensure!(
        *storage == json!(["pinned"]) || compiler != "disk" && *storage == json!(["private"]),
        "wrong kernel storage evidence"
    );
    Ok(())
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    serde_json::to_writer_pretty(fs::File::create_new(path)?, value)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    path: PathBuf,
    before: String,
    after: String,
}

impl Edit {
    fn apply(&self, root: &Path, to_second: bool) -> Result<()> {
        ensure!(
            self.path
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
            "edits need a project-relative path"
        );
        let path = root.join(&self.path);
        ensure!(
            path.canonicalize()?.starts_with(root.canonicalize()?),
            "edit resolves outside disposable export"
        );
        ensure!(
            self.before != self.after
                && [&self.before, &self.after]
                    .into_iter()
                    .all(|line| !line.trim().is_empty() && !line.contains(['\r', '\n'])),
            "edit must replace exactly one line"
        );
        let (old, new) = if to_second {
            (&self.before, &self.after)
        } else {
            (&self.after, &self.before)
        };
        let text = fs::read_to_string(&path)?;
        let mut lines = text.split_inclusive('\n');
        let matches = lines
            .by_ref()
            .filter(|line| line.trim_end_matches(['\r', '\n']) == old)
            .count();
        ensure!(
            matches == 1,
            "edit occurrence must be unique in the disposable copy"
        );
        let mut changed = String::with_capacity(text.len());
        for line in text.split_inclusive('\n') {
            if let Some(suffix) = line
                .strip_prefix(old)
                .filter(|suffix| matches!(*suffix, "" | "\n" | "\r\n"))
            {
                changed.push_str(new);
                changed.push_str(suffix);
            } else {
                changed.push_str(line);
            }
        }
        fs::write(path, changed)?;
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edits {
    #[serde(default)]
    prepare: Vec<Edit>,
    suite: Edit,
    library: Edit,
}

impl Edits {
    fn public() -> Self {
        Self {
            prepare: Vec::new(),
            suite: Edit {
                path: PUBLIC_SINGLE.into(),
                before: "const revision = 'a';".into(),
                after: "const revision = 'b';".into(),
            },
            library: Edit {
                path: PUBLIC_LIB.into(),
                before: "const header = 'a';".into(),
                after: "const header = 'b';".into(),
            },
        }
    }
}

struct Fixture {
    source: Option<PathBuf>,
    revision: String,
    edits: Edits,
}

impl Fixture {
    fn export(&self, root: &Path) -> Result<()> {
        fs::create_dir(root)?;
        let Some(source) = &self.source else {
            fs::create_dir(root.join("lib"))?;
            fs::create_dir_all(root.join("test/widgets"))?;
            fs::write(
                root.join("pubspec.yaml"),
                include_str!("benchmark_pubspec.yaml"),
            )?;
            fs::write(root.join(PUBLIC_LIB), "const header = 'a';\n")?;
            fs::write(
                root.join(PUBLIC_SINGLE),
                include_str!("benchmark_header_test.dart"),
            )?;
            fs::write(
                root.join("test/widgets/delay_test.dart"),
                include_str!("benchmark_delay_test.dart"),
            )?;
            fs::write(
                root.join("test/duplicate_test.dart"),
                include_str!("benchmark_duplicate_test.dart"),
            )?;
            return Ok(());
        };
        let mut archive = Command::new("git")
            .current_dir(source)
            .args(["archive", "--format=tar", &self.revision])
            .stdout(Stdio::piped())
            .spawn()?;
        let unpacked = tar::Archive::new(archive.stdout.take().unwrap()).unpack(root);
        let status = archive.wait()?;
        unpacked?;
        ensure!(status.success(), "git archive of pinned workload failed");
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Workload<'a> {
    name: &'static str,
    selection: &'static str,
    suites: usize,
    edit: Option<&'a Edit>,
    cold: bool,
    minimum: Option<f64>,
}

impl Workload<'_> {
    fn expected_compiler(self, developer: bool, warmup: bool) -> &'static str {
        if self.cold || warmup {
            if developer {
                "daemon_full"
            } else {
                "stateless"
            }
        } else if self.edit.is_none() {
            "disk"
        } else if developer {
            "daemon_incremental"
        } else {
            "stateless"
        }
    }
}

struct Harness<'a> {
    fixture: &'a Fixture,
    launcher: PathBuf,
    sdk_root: PathBuf,
    scratch: &'a Path,
    out: &'a Path,
}

fn command(program: impl AsRef<Path>, root: &Path) -> Command {
    let mut command = Command::new(program.as_ref());
    command
        .current_dir(root)
        .env_remove("FLUX_TEST_EVIDENCE")
        .env("FLUTTER_SUPPRESS_ANALYTICS", "true")
        .env("NO_PROXY", "127.0.0.1,localhost");
    command
}

fn flutter_args(command: &mut Command, workload: Workload<'_>, workers: Option<usize>) {
    if let Some(workers) = workers {
        command.args(["-j", &workers.to_string()]);
    }
    command.arg(workload.selection);
}

impl Harness<'_> {
    fn prepare(&self, root: &Path) -> Result<()> {
        self.fixture.export(root)?;
        for edit in &self.fixture.edits.prepare {
            edit.apply(root, true)?;
        }
        let mut pub_get = command(&self.launcher, root);
        pub_get.args(["pub", "get", "--offline"]);
        if self.fixture.source.is_some() && root.join("pubspec.lock").is_file() {
            pub_get.arg("--enforce-lockfile");
        }
        checked(&mut pub_get)?;
        for path in [
            "build",
            ".dart_tool/flutter_build",
            ".dart_tool/hooks_runner",
            ".dart_tool/flux_test",
        ] {
            let path = root.join(path);
            if let Ok(metadata) = fs::symlink_metadata(&path) {
                ensure!(
                    metadata.is_dir() && !metadata.is_symlink(),
                    "not a disposable build directory"
                );
                fs::remove_dir_all(path)?;
            } else {
                ensure!(!path.try_exists()?, "cannot establish cold starting state");
            }
        }
        ensure!(
            root.join(".dart_tool/package_config.json").is_file(),
            "missing offline package config"
        );
        Ok(())
    }

    fn reference(
        &self,
        root: &Path,
        directory: &Path,
        work: Workload<'_>,
        workers: Option<usize>,
        revision: usize,
    ) -> Result<(Oracle, i32)> {
        self.prepare(root)?;
        if revision == 1 {
            work.edit.unwrap().apply(root, true)?;
        }
        let mut flutter = command(&self.launcher, root);
        flutter.args(["test", "--no-pub", "--reporter", "json"]);
        flutter_args(&mut flutter, work, workers);
        let output = flutter.output()?;
        fs::write(
            directory.join(format!("reference-{revision}.jsonl")),
            &output.stdout,
        )?;
        fs::write(
            directory.join(format!("reference-{revision}.stderr")),
            &output.stderr,
        )?;
        let code = output
            .status
            .code()
            .context("Flutter reference exited by signal")?;
        write_json(
            &directory.join(format!("reference-{revision}.exit.json")),
            &code,
        )?;
        let (defines, flavor) = oracle_defines(root, &flutter);
        let expected = oracle(
            root,
            &output.stdout,
            defines.into_iter().chain(flavor.as_deref()),
        );
        ensure!(
            code == 0 && expected.suites.len() == work.suites && !expected.cases.is_empty(),
            "reference incomplete or failing for {}",
            work.name
        );
        if self.fixture.source.is_some() && work.selection == GARAGE_DASHBOARD {
            ensure!(
                expected.longest_case_ms >= 4_100,
                "private dashboard reference omitted the real 4.1 s wait"
            );
        }
        Ok((expected, code))
    }

    fn flux(&self, root: &Path, developer: bool) -> Command {
        let mut flux = command(FLUX, root);
        flux.env("FLUTTER_ROOT", &self.sdk_root);
        for variable in CI_VARIABLES {
            flux.env_remove(variable);
        }
        if !developer {
            flux.env("CI", "true");
        }
        flux
    }

    fn row(
        &self,
        work: Workload<'_>,
        mode: &'static str,
        workers: Option<usize>,
        pairs: usize,
    ) -> Result<Row> {
        let developer = mode == "developer";
        let concurrency = if workers.is_some() {
            "equal"
        } else {
            "default"
        };
        let dir = self.out.join(format!("{}-{mode}-{concurrency}", work.name));
        fs::create_dir(&dir)?;
        let scratch = tempfile::tempdir_in(self.scratch)?;
        let (expected_a, code) =
            self.reference(&scratch.path().join("reference-a"), &dir, work, workers, 0)?;
        let expected_b = if work.edit.is_some() {
            let (reference, b_code) =
                self.reference(&scratch.path().join("reference-b"), &dir, work, workers, 1)?;
            ensure!(
                b_code == code
                    && expected_a.suites == reference.suites
                    && expected_a.cases != reference.cases,
                "one-line edit must produce distinguishable passing case outcomes or names"
            );
            Some(reference)
        } else {
            None
        };
        let mut raw = Vec::with_capacity(pairs + usize::from(!work.cold));
        let rounds = pairs + usize::from(!work.cold);
        for round in 0..rounds {
            let warmup = !work.cold && round == 0;
            let revision = if work.edit.is_some() { round % 2 } else { 0 };
            let reference = if revision == 1 {
                expected_b.as_ref().unwrap()
            } else {
                &expected_a
            };
            let copy = if work.cold { round } else { 0 };
            let roots = [
                scratch.path().join(format!("flutter-{copy}")),
                scratch.path().join(format!("flux-{copy}")),
            ];
            if round == 0 || work.cold {
                for root in &roots {
                    self.prepare(root)?;
                }
            }
            if let Some(edit) = work.edit.filter(|_| !warmup) {
                for root in &roots {
                    edit.apply(root, revision == 1)?;
                }
            }
            let result = (|| -> Result<Pair> {
                let mut elapsed_us = [0; 2];
                let mut flutter = command(&self.launcher, &roots[0]);
                flutter.args(["test", "--no-pub"]);
                let mut flux = self.flux(&roots[1], developer);
                flux.arg("test");
                let expected_compiler = work.expected_compiler(developer, warmup);
                let proof_path = dir.join(format!("{round}-flux.evidence.json"));
                let mut commands = [flutter, flux];
                commands[1].env("FLUX_TEST_EVIDENCE", &proof_path);
                for side in [round % 2, 1 - round % 2] {
                    let runner = ["flutter", "flux"][side];
                    let command = &mut commands[side];
                    flutter_args(command, work, workers);
                    command
                        .stdout(fs::File::create_new(
                            dir.join(format!("{round}-{runner}.stdout")),
                        )?)
                        .stderr(fs::File::create_new(
                            dir.join(format!("{round}-{runner}.stderr")),
                        )?);
                    let started = Instant::now();
                    let status = command.status()?;
                    elapsed_us[side] = started.elapsed().as_micros().try_into()?;
                    let sample = json!({"wall_us": elapsed_us[side], "exit_code": status.code(), "revision": revision, "warmup": warmup});
                    write_json(&dir.join(format!("{round}-{runner}.sample.json")), &sample)?;
                    ensure!(
                        status.code() == Some(code),
                        "{runner} exit differs from Flutter reference for {} sample {round}",
                        work.name
                    );
                }
                let proof: Value = serde_json::from_reader(
                    fs::File::open(&proof_path)
                        .context("Flux invocation did not produce evidence")?,
                )?;
                invocation(&proof, expected_compiler, code)?;
                reference.compare(&proof)?;
                if self.fixture.source.is_some() && work.selection == GARAGE_DASHBOARD {
                    ensure!(
                        elapsed_us.into_iter().all(|duration| duration >= 4_100_000),
                        "timed dashboard omitted the real wait"
                    );
                }
                Ok(Pair {
                    warmup,
                    revision,
                    order: if round % 2 == 0 {
                        "flutter-first"
                    } else {
                        "flux-first"
                    },
                    elapsed_us,
                    compiler: expected_compiler,
                    parity: true,
                    fallbacks: 0,
                })
            })();
            if developer && (work.cold || round + 1 == rounds || result.is_err()) {
                let cleanup = self.flux(&roots[1], developer).arg("clean").output()?;
                fs::write(dir.join(format!("{round}-clean.stderr")), &cleanup.stderr)?;
                if result.is_ok() {
                    ensure!(cleanup.status.success(), "benchmark daemon cleanup failed");
                }
            }
            raw.push(
                result.with_context(|| {
                    format!("{} {mode}/{concurrency}, round {round}", work.name)
                })?,
            );
        }
        let timings = |side| {
            distribution(
                &raw.iter()
                    .filter(|pair| !pair.warmup)
                    .map(|pair| pair.elapsed_us[side])
                    .collect::<Vec<_>>(),
            )
        };
        let flutter = timings(0);
        let flux = timings(1);
        ensure!(
            flux.0 > 0.0 && flutter.0 > 0.0,
            "clock did not measure process elapsed time"
        );
        let speedup = flutter.0 / flux.0;
        let minimum = if workers.is_none()
            && (developer || work.edit.is_none())
            && self.fixture.source.is_some()
        {
            work.minimum
        } else {
            None
        };
        Ok(Row {
            name: work.name,
            mode,
            workers,
            selection: work.selection,
            suites: work.suites,
            rounds: raw,
            median_us: [flutter.0, flux.0],
            p95_us: [flutter.1, flux.1],
            speedup,
            minimum,
            passed: minimum.is_none_or(|minimum| speedup >= minimum),
        })
    }
}

#[derive(Serialize)]
struct Pair {
    warmup: bool,
    revision: usize,
    order: &'static str,
    elapsed_us: [u64; 2],
    compiler: &'static str,
    parity: bool,
    fallbacks: u32,
}

#[derive(Serialize)]
struct Row {
    name: &'static str,
    mode: &'static str,
    workers: Option<usize>,
    selection: &'static str,
    suites: usize,
    rounds: Vec<Pair>,
    median_us: [f64; 2],
    p95_us: [u64; 2],
    speedup: f64,
    minimum: Option<f64>,
    passed: bool,
}

pub(super) fn run(kind: &str) -> Result<()> {
    ensure!(
        option_env!("FLUX_DEV_FLUTTER_RUNNER") == Some("1") && !cfg!(debug_assertions),
        "compile the qualification harness and real CLI with FLUX_DEV_FLUTTER_RUNNER=1 cargo test --release"
    );
    if kind == "garage" {
        ensure!(
            CI_VARIABLES[1..]
                .iter()
                .all(|key| env::var_os(key).is_none()),
            "private qualification must run locally, never in a hosted workflow"
        );
        ensure!(
            env::var("FLUX_QUALIFICATION_CONTROLLED").as_deref() == Ok("1"),
            "run the private benchmark on a controlled reference host"
        );
    }
    let out = env::var_os("FLUX_QUALIFICATION_OUT")
        .context("set FLUX_QUALIFICATION_OUT to an existing local output directory")?;
    let out = Path::new(&out)
        .canonicalize()?
        .join(if kind == "garage" { "private" } else { kind });
    let directory = fs::DirBuilder::new();
    #[cfg(unix)]
    let directory = {
        use std::os::unix::fs::DirBuilderExt;
        let mut directory = directory;
        if kind == "garage" {
            directory.mode(0o700);
        }
        directory
    };
    directory
        .create(&out)
        .context("qualification output must not already exist")?;
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    let revision = |source: &Path, reference: &str| -> Result<String> {
        let info = Command::new("git")
            .current_dir(source)
            .args(["rev-parse", "--verify", reference])
            .output()?;
        ensure!(
            info.status.success(),
            "pinned fixture revision is unavailable"
        );
        Ok(std::str::from_utf8(&info.stdout)?.trim().to_owned())
    };
    let commit = revision(repo, "HEAD")?;
    if kind != "smoke" {
        ensure!(
            Command::new("git")
                .current_dir(repo)
                .args(["diff", "--quiet", "HEAD", "--"])
                .status()?
                .success(),
            "qualify a committed Flux candidate, not a modified worktree"
        );
    }
    let (fixture, single, dashboard, dashboard_count, full_count) = if kind == "garage" {
        let source = PathBuf::from(
            env::var_os("FLUX_QUALIFICATION_GARAGE_REPO")
                .context("set FLUX_QUALIFICATION_GARAGE_REPO")?,
        )
        .canonicalize()?;
        let edit_file = env::var_os("FLUX_QUALIFICATION_GARAGE_EDITS")
            .context("set FLUX_QUALIFICATION_GARAGE_EDITS")?;
        let edits: Edits = serde_json::from_reader(fs::File::open(edit_file)?)?;
        ensure!(
            edits.suite.path == Path::new(GARAGE_SINGLE)
                && edits.library.path.starts_with("lib")
                && edits
                    .library
                    .path
                    .extension()
                    .is_some_and(|extension| extension == "dart"),
            "expected an edit to the selected suite and a transitive lib/ Dart source"
        );
        ensure!(
            edits
                .prepare
                .iter()
                .all(|edit| edit.path == edits.suite.path || edit.path == edits.library.path),
            "fixture instrumentation may only edit the timed suite and its transitive source"
        );
        (
            Fixture {
                revision: revision(&source, GARAGE_REVISION)?,
                source: Some(source),
                edits,
            },
            GARAGE_SINGLE,
            GARAGE_DASHBOARD,
            12,
            145,
        )
    } else {
        (
            Fixture {
                revision: commit.clone(),
                source: None,
                edits: Edits::public(),
            },
            PUBLIC_SINGLE,
            "test/widgets",
            2,
            3,
        )
    };
    let sdk_root = PathBuf::from(
        env::var_os("FLUTTER_ROOT").context("set FLUTTER_ROOT to the selected stable SDK")?,
    )
    .canonicalize()?;
    let launcher = sdk_root.join(if cfg!(windows) {
        "bin/flutter.bat"
    } else {
        "bin/flutter"
    });
    let version = command(&launcher, repo)
        .args(["--version", "--machine"])
        .output()?;
    ensure!(version.status.success(), "could not identify Flutter SDK");
    let sdk: Value = serde_json::from_slice(&version.stdout)?;
    ensure!(
        sdk["channel"] == "stable"
            && sdk["frameworkVersion"].is_string()
            && sdk["dartSdkVersion"].is_string(),
        "expected an identified stable Flutter SDK"
    );
    let scratch = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))?;
    let harness = Harness {
        fixture: &fixture,
        launcher,
        sdk_root,
        scratch: scratch.path(),
        out: &out,
    };
    let cores = std::thread::available_parallelism()?.get();
    let equal_workers = (cores / 2).max(1);
    let single = Workload {
        name: "warm_single",
        selection: single,
        suites: 1,
        edit: None,
        cold: false,
        minimum: Some(2.0),
    };
    let dashboard = Workload {
        name: "dashboard",
        selection: dashboard,
        suites: dashboard_count,
        edit: None,
        cold: false,
        minimum: None,
    };
    let workloads = [
        single,
        Workload {
            name: "suite_edit",
            edit: Some(&fixture.edits.suite),
            ..single
        },
        Workload {
            name: "lib_edit",
            edit: Some(&fixture.edits.library),
            ..single
        },
        dashboard,
        Workload {
            name: "warm_full",
            selection: "test/",
            suites: full_count,
            minimum: Some(1.25),
            ..single
        },
        Workload {
            name: "cold_single",
            cold: true,
            minimum: None,
            ..single
        },
        Workload {
            name: "cold_dashboard",
            cold: true,
            ..dashboard
        },
    ];
    let mut rows = Vec::new();
    let modes = ["developer", "stateless"];
    let concurrency = [None, Some(equal_workers)];
    for mode in &modes[..if kind == "smoke" { 1 } else { 2 }] {
        for workers in &concurrency[..if kind == "smoke" { 1 } else { 2 }] {
            for work in workloads.iter().copied().filter(|work| {
                kind != "smoke"
                    || matches!(
                        work.name,
                        "warm_single" | "suite_edit" | "lib_edit" | "cold_single"
                    )
            }) {
                let count = if kind == "smoke" {
                    1
                } else if work.cold {
                    3
                } else {
                    10
                };
                let row = harness.row(work, mode, *workers, count)?;
                let worker_label = if workers.is_some() {
                    "equal"
                } else {
                    "default"
                };
                write_json(
                    &out.join(format!("{}-{mode}-{worker_label}.json", work.name)),
                    &row,
                )?;
                rows.push(row);
            }
        }
    }
    let hardware = super::qualification_host::identity()?;
    write_json(
        &out.join("benchmark.json"),
        &json!({"version": 1, "kind": kind, "commit": commit,
        "fixture_revision": fixture.revision, "flutter": sdk["frameworkVersion"], "dart": sdk["dartSdkVersion"],
        "framework_revision": sdk["frameworkRevision"], "engine_revision": sdk["engineRevision"],
        "host": hardware, "profile": if kind == "garage" { "controlled-reference" } else { kind },
        "default_flux_workers": cores.min(16), "equal_workers": equal_workers, "rows": rows}),
    )?;
    if rows.iter().any(|row| !row.passed) {
        bail!("mandatory default-concurrency performance gate missed; see benchmark.json");
    }
    Ok(())
}
