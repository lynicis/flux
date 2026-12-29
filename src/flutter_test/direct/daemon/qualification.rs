use super::*;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    sync::atomic::AtomicBool,
    thread,
};

#[path = "../../../../tests/fixtures/flutter_runner/qualification_host.rs"]
mod host;
#[path = "../../../../tests/fixtures/flutter_runner/qualification_process.rs"]
mod processes;

const HEADER: &str = "test/widgets/header_test.dart";
const LIBRARY: &str = "lib/header.dart";
const SAMPLING: Duration = Duration::from_millis(25);

#[derive(Serialize)]
struct Observation {
    operation: &'static str,
    elapsed_us: u64,
    ok: bool,
    timeout: bool,
    error: Option<String>,
}

fn observe<T>(
    rows: &mut Vec<Observation>,
    operation: &'static str,
    work: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let start = Instant::now();
    let result = work();
    let error = result.as_ref().err().map(|error| format!("{error:#}"));
    rows.push(Observation {
        operation,
        elapsed_us: us(start.elapsed()),
        ok: result.is_ok(),
        timeout: error
            .as_ref()
            .is_some_and(|error| error.contains("timed out")),
        error,
    });
    result
}

fn us(elapsed: Duration) -> u64 {
    elapsed.as_micros().try_into().unwrap()
}

#[test]
fn daemon_qualification_keeps_timed_out_observations() {
    let mut rows = Vec::new();
    let result: Result<()> = observe(&mut rows, "connect", || bail!("operation timed out"));
    assert!(result.is_err());
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].ok);
    assert!(rows[0].timeout);
}

struct Config {
    bin: PathBuf,
    build: String,
    sdk: PathBuf,
    launcher: PathBuf,
    out: PathBuf,
    identity: Value,
}

impl Config {
    fn new() -> Result<Self> {
        ensure!(
            option_env!("FLUX_DEV_FLUTTER_RUNNER") == Some("1") && !cfg!(debug_assertions),
            "build the release daemon and test harness with FLUX_DEV_FLUTTER_RUNNER=1"
        );
        let path = |key| -> Result<PathBuf> {
            Ok(
                PathBuf::from(env::var_os(key).with_context(|| format!("set {key}"))?)
                    .canonicalize()?,
            )
        };
        let bin = path("FLUX_QUALIFICATION_BIN")?;
        let sdk = path("FLUTTER_ROOT")?;
        let out = path("FLUX_QUALIFICATION_OUT")?;
        let launcher = sdk.join(if cfg!(windows) {
            "bin/flutter.bat"
        } else {
            "bin/flutter"
        });
        let version = Command::new(&launcher)
            .args(["--version", "--machine"])
            .output()?;
        ensure!(version.status.success(), "could not identify Flutter SDK");
        let version: Value = serde_json::from_slice(&version.stdout)?;
        ensure!(
            version["channel"] == "stable"
                && version["frameworkVersion"].is_string()
                && version["dartSdkVersion"].is_string(),
            "unidentified stable SDK"
        );
        let commit = Command::new("git")
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["rev-parse", "HEAD"])
            .output()?;
        ensure!(commit.status.success(), "could not identify Flux commit");
        let build = build_identity(&bin)?;
        let identity = json!({"version": 1, "commit": std::str::from_utf8(&commit.stdout)?.trim(),
            "flutter": version["frameworkVersion"], "dart": version["dartSdkVersion"],
            "framework_revision": version["frameworkRevision"], "engine_revision": version["engineRevision"],
            "flux_binary_sha256": build, "host": host::identity()?});
        Ok(Self {
            bin,
            build,
            sdk,
            launcher,
            out,
            identity,
        })
    }

    fn project(&self, parent: &Path) -> Result<TempDir> {
        let project = tempfile::tempdir_in(parent)?;
        let root = project.path();
        fs::create_dir_all(root.join("test/widgets"))?;
        fs::create_dir(root.join("lib"))?;
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/flutter_runner");
        for (source, target) in [
            ("benchmark_pubspec.yaml", "pubspec.yaml"),
            ("benchmark_header_test.dart", HEADER),
            ("benchmark_delay_test.dart", "test/widgets/delay_test.dart"),
        ] {
            fs::copy(fixtures.join(source), root.join(target))?;
        }
        fs::write(root.join(LIBRARY), "const header = 'a';\n")?;
        let output = Command::new(&self.launcher)
            .current_dir(root)
            .args(["pub", "get", "--offline"])
            .output()?;
        ensure!(
            output.status.success(),
            "offline fixture setup failed: {output:?}"
        );
        fs::create_dir_all(state_dir(root))?;
        Ok(project)
    }

    fn client(&self, root: &Path) -> Result<(Identity, Endpoint)> {
        let identity = Identity {
            project: project_id(&root.canonicalize()?),
            build: self.build.clone(),
            protocol: PROTOCOL,
        };
        let endpoint = Endpoint::new(&identity.project)?;
        Ok((identity, endpoint))
    }

    fn test(
        &self,
        root: &Path,
        label: &str,
        selection: &str,
        refresh: bool,
        mode: &str,
        header: &str,
    ) -> Result<()> {
        let evidence_path = self.out.join(format!("{label}.evidence.json"));
        let mut command = Command::new(&self.bin);
        command
            .current_dir(root)
            .env("FLUTTER_ROOT", &self.sdk)
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("FLUX_TEST_EVIDENCE", &evidence_path)
            .arg("test");
        for variable in ["CI", "GITHUB_ACTIONS", "GITLAB_CI", "TF_BUILD"] {
            command.env_remove(variable);
        }
        if refresh {
            command.arg("--no-cache");
        }
        let output = command.arg(selection).output()?;
        fs::write(self.out.join(format!("{label}.stdout")), &output.stdout)?;
        fs::write(self.out.join(format!("{label}.stderr")), &output.stderr)?;
        ensure!(
            output.status.code() == Some(0),
            "controlled fixture failed: {label}"
        );
        let proof: Value = serde_json::from_reader(File::open(evidence_path)?)?;
        ensure!(
            proof["version"] == 1
                && proof["route"] == "direct"
                && proof["compiler"] == mode
                && proof["recoveries"] == 0
                && proof["exit_code"] == 0,
            "wrong execution mode: {label}"
        );
        let cases = proof["cases"]
            .as_array()
            .context("missing controlled fixture cases")?;
        ensure!(
            cases.iter().any(|case| case["suite"] == HEADER
                && case["outcome"] == "passed"
                && case["name"] == format!("header suite=a library={header}")),
            "controlled fixture reused stale code: {label}"
        );
        Ok(())
    }

    fn report(&self, name: &str, report: Value) -> Result<()> {
        serde_json::to_writer_pretty(File::create_new(self.out.join(name))?, &report)?;
        Ok(())
    }
}

struct Running(DaemonChild);

impl Running {
    fn settle(&mut self, deadline: Instant) -> Result<()> {
        loop {
            if let Some(status) = self.0.try_wait()? {
                ensure!(status.success(), "daemon exited with {status}");
                return Ok(());
            }
            ensure!(Instant::now() < deadline, "daemon process exit timed out");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn existing(endpoint: &Endpoint, identity: &Identity, id: u64) -> Result<Channel> {
    let (peer, accepts) = connect(endpoint, identity, id, Instant::now() + CONNECT)?;
    ensure!(accepts, "running daemon refused a compatible connection");
    Ok(peer)
}

fn operations(
    config: &Config,
    parent: &Path,
    count: usize,
) -> Result<(Vec<Observation>, Vec<String>)> {
    let mut rows = Vec::with_capacity(count * 3);
    let mut failures = Vec::new();
    for iteration in 0..count {
        let project = config.project(parent)?;
        let root = project.path();
        let (identity, endpoint) = config.client(root)?;
        let result = (|| -> Result<()> {
            let mut daemon = observe(&mut rows, "ready", || {
                let mut daemon = Running(spawn_daemon(&config.bin, root)?);
                drop(wait_for_daemon(&mut daemon.0, &endpoint, &identity, 1)?);
                Ok(daemon)
            })?;
            // Readiness never includes compilation, but shutdown must reap a real idle frontend.
            config.test(
                root,
                &format!("operation-{iteration}"),
                HEADER,
                false,
                "daemon_full",
                "a",
            )?;
            let resident =
                rss(daemon.0.id(), Instant::now())?.context("daemon missing after readiness")?;
            ensure!(
                resident.frontends.len() == 1,
                "no resident frontend for idle shutdown observation"
            );
            let frontend = resident.frontends[0].0;
            let peer = observe(&mut rows, "connect", || existing(&endpoint, &identity, 2))?;
            let stopped = Instant::now();
            observe(&mut rows, "shutdown", || {
                shutdown(peer, 2, &state_dir(root))?;
                daemon.settle(stopped + SHUTDOWN)
            })?;
            let after = processes::snapshot()?;
            ensure!(
                !after.contains_key(&daemon.0.id()) && !after.contains_key(&frontend),
                "graceful shutdown left a daemon or frontend alive"
            );
            Ok(())
        })();
        if let Err(error) = result {
            failures.push(format!("iteration {iteration}: {error:#}"));
        }
    }
    Ok((rows, failures))
}

#[derive(Serialize)]
struct Rss {
    at_us: u64,
    daemon_bytes: u64,
    frontends: Vec<(u32, u64)>,
}

impl Rss {
    fn total(&self) -> u64 {
        self.daemon_bytes + self.frontends.iter().map(|&(_, bytes)| bytes).sum::<u64>()
    }
}

fn rss(pid: u32, started: Instant) -> Result<Option<Rss>> {
    let snapshot = processes::snapshot()?;
    let Some(daemon) = snapshot.get(&pid) else {
        return Ok(None);
    };
    let mut frontends = Vec::new();
    for (&child, process) in snapshot.iter().filter(|(_, process)| process.parent == pid) {
        match processes::rss(child, process) {
            Ok(bytes) => frontends.push((child, bytes)),
            Err(_) if !processes::snapshot()?.contains_key(&child) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(Some(Rss {
        at_us: us(started.elapsed()),
        daemon_bytes: processes::rss(pid, daemon)?,
        frontends,
    }))
}

fn memory(config: &Config, parent: &Path, edits: usize, selections: usize) -> Result<Value> {
    let project = config.project(parent)?;
    let root = project.path();
    let (identity, endpoint) = config.client(root)?;
    let mut daemon = Running(spawn_daemon(&config.bin, root)?);
    drop(wait_for_daemon(&mut daemon.0, &endpoint, &identity, 1)?);
    let pid = daemon.0.id();
    let started = Instant::now();
    let stop_sample = AtomicBool::new(false);
    let mut checkpoints = Vec::with_capacity(edits + selections + 1);
    let (work, timeline) = thread::scope(|scope| {
        let sampler = scope.spawn(|| -> Result<Vec<Rss>> {
            let mut timeline = Vec::new();
            while !stop_sample.load(Ordering::Acquire) {
                timeline.push(rss(pid, started)?.context("daemon exited during RSS sampling")?);
                thread::sleep(SAMPLING);
            }
            Ok(timeline)
        });
        let result = (|| -> Result<()> {
            let mut run = |stage, index, selection, refresh, mode, header| -> Result<()> {
                config.test(
                    root,
                    &format!("rss-{stage}-{index}"),
                    selection,
                    refresh,
                    mode,
                    header,
                )?;
                let sample =
                    rss(pid, started)?.context("daemon exited before idle RSS checkpoint")?;
                ensure!(
                    sample.daemon_bytes > 0
                        && sample.frontends.len() == 1
                        && sample.frontends[0].1 > 0,
                    "expected one resident frontend at the idle checkpoint"
                );
                checkpoints.push(json!({"stage": stage, "index": index, "total_bytes": sample.total(), "sample": sample}));
                Ok(())
            };
            run("initial", 0, HEADER, false, "daemon_full", "a")?;
            for turn in 1..=edits {
                let header = if turn % 2 == 0 { "a" } else { "b" };
                fs::write(root.join(LIBRARY), format!("const header = '{header}';\n"))?;
                run("edit", turn, HEADER, false, "daemon_incremental", header)?;
            }
            let header = if edits.is_multiple_of(2) { "a" } else { "b" };
            for turn in 1..=selections {
                let target = if turn.is_multiple_of(2) {
                    HEADER
                } else {
                    "test/widgets"
                };
                run("selection", turn, target, true, "daemon_full", header)?;
            }
            Ok(())
        })();
        stop_sample.store(true, Ordering::Release);
        (result, sampler.join().unwrap())
    });
    let stopped = Instant::now();
    let retirement = existing(&endpoint, &identity, 2)
        .and_then(|peer| shutdown(peer, 2, &state_dir(root)))
        .and_then(|()| daemon.settle(stopped + SHUTDOWN));
    let timeline = timeline?;
    let seen = timeline
        .iter()
        .flat_map(|sample| sample.frontends.iter().map(|&(pid, _)| pid))
        .chain(checkpoints.iter().filter_map(|row| {
            row["sample"]["frontends"][0][0]
                .as_u64()
                .map(|pid| pid as u32)
        }))
        .chain([pid])
        .collect::<BTreeSet<_>>();
    let after = processes::snapshot()?;
    let surviving = seen
        .into_iter()
        .filter(|pid| after.contains_key(pid))
        .collect::<Vec<_>>();
    let peak = timeline
        .iter()
        .map(Rss::total)
        .chain(
            checkpoints
                .iter()
                .map(|row| row["total_bytes"].as_u64().unwrap()),
        )
        .max();
    let healthy = work.is_ok()
        && retirement.is_ok()
        && surviving.is_empty()
        && timeline.iter().all(|sample| sample.frontends.len() <= 1);
    Ok(
        json!({"passed": healthy, "edit_count": edits, "selection_count": selections,
        "target_sample_period_ms": SAMPLING.as_millis(), "checkpoints": checkpoints,
        "sampled_peak_bytes": peak, "samples": timeline, "surviving_pids": surviving,
        "error": work.and(retirement).err().map(|error| format!("{error:#}"))}),
    )
}

#[test]
#[ignore = "controlled host; build and point FLUX_QUALIFICATION_BIN at the release CLI"]
fn daemon_qualification_controlled_operations_and_memory() -> Result<()> {
    let config = Config::new()?;
    let scratch = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let scale = env::var("FLUX_QUALIFICATION_LIFECYCLE_SMOKE").as_deref() == Ok("1");
    if !scale {
        require_controlled()?;
    }
    let (count, edits, selections) = if scale { (2, 2, 2) } else { (100, 100, 20) };
    let (observations, errors) = operations(&config, scratch.path(), count)?;
    let limits = [
        ("connect", CONNECT),
        ("ready", READY),
        ("shutdown", SHUTDOWN),
    ];
    let stats = limits.map(|(operation, limit)| {
        let list = observations.iter().filter(|sample| sample.operation == operation).collect::<Vec<_>>();
        let mut times = list.iter().map(|sample| sample.elapsed_us).collect::<Vec<_>>();
        times.sort_unstable();
        let p95 = times.len().checked_sub(1).map(|_| times[(times.len() * 95).div_ceil(100) - 1]);
        let failed = list.iter().filter(|sample| !sample.ok).count();
        let timeouts = list.iter().filter(|sample| sample.timeout).count();
        let passed = list.len() == count && failed == 0 && p95.is_some_and(|p95| p95 <= us(limit));
        (operation, json!({"samples": list.len(), "p95_us": p95, "limit_us": us(limit), "failures": failed, "timeouts": timeouts, "passed": passed}))
    }).into_iter().collect::<BTreeMap<_, _>>();
    let memory = memory(&config, scratch.path(), edits, selections);
    config.report("lifecycle.json", json!({"identity": config.identity, "profile": if scale { "smoke" } else { "controlled" },
        "observations": observations, "operations": stats, "errors": errors, "memory": memory.as_ref().ok(),
        "memory_error": memory.as_ref().err().map(|error| format!("{error:#}"))}))?;
    ensure!(
        errors.is_empty()
            && stats.values().all(|stats| stats["passed"] == true)
            && memory?["passed"] == true,
        "daemon operation or resource qualification failed; see lifecycle.json"
    );
    Ok(())
}

fn require_controlled() -> Result<()> {
    ensure!(
        env::var("FLUX_QUALIFICATION_CONTROLLED").as_deref() == Ok("1"),
        "run on a controlled release host"
    );
    ensure!(
        Command::new("git")
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["diff", "--quiet", "HEAD", "--"])
            .status()?
            .success(),
        "qualify a committed Flux candidate, not a modified worktree"
    );
    Ok(())
}

#[test]
#[ignore = "controlled host: takes 10 real minutes and does not shorten the production timer"]
fn daemon_qualification_real_idle_expiry() -> Result<()> {
    require_controlled()?;
    let config = Config::new()?;
    let parent = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let project = config.project(parent.path())?;
    let root = project.path();
    let (identity, endpoint) = config.client(root)?;
    let mut daemon = Running(spawn_daemon(&config.bin, root)?);
    drop(wait_for_daemon(&mut daemon.0, &endpoint, &identity, 1)?);
    let began = Instant::now();
    config.test(root, "idle-seed", HEADER, false, "daemon_full", "a")?;
    let finished = Instant::now();
    let pid = daemon.0.id();
    let sample = rss(pid, began)?.context("daemon absent before idle expiry")?;
    ensure!(
        sample.frontends.len() == 1,
        "no resident compiler before idle expiry"
    );
    let compiler_pid = sample.frontends[0].0;
    let result = (|| -> Result<Duration> {
        thread::sleep(
            (began + IDLE - Duration::from_secs(30)).saturating_duration_since(Instant::now()),
        );
        let mut control = existing(&endpoint, &identity, 2)?;
        let deadline = Instant::now() + CONNECT;
        control.send(2, Request::Health, deadline, || Ok(()))?;
        ensure!(
            matches!(
                control.client_receive(2, Some(deadline), || Ok(()))?,
                Reply::Healthy { draining: false }
            ),
            "daemon did not stay healthy until its idle deadline"
        );
        drop(control);
        config.test(root, "idle-disk-hit", HEADER, false, "disk", "a")?;
        daemon.settle(finished + IDLE + SHUTDOWN)?;
        let elapsed = began.elapsed();
        ensure!(elapsed >= IDLE, "daemon expired before ten minutes idle");
        ensure!(
            !processes::snapshot()?.contains_key(&compiler_pid),
            "orphaned frontend_server after idle expiry"
        );
        ensure!(
            try_lock(&state_dir(root).join(OWNER))?.is_some(),
            "daemon kept its ownership lock after idle expiry"
        );
        remove_stale(&endpoint)?;
        Ok(elapsed)
    })();
    config.report("idle.json", json!({"identity": config.identity, "production_idle_us": us(IDLE), "compile_window_us": us(finished.duration_since(began)),
        "expired_us": result.as_ref().ok().map(|elapsed| us(*elapsed)), "passed": result.is_ok(),
        "error": result.as_ref().err().map(|error| format!("{error:#}"))}))?;
    result.map(|_| ())
}
