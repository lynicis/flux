use super::{DirectSdk, clean, resident, wait_runner_condition};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env, fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[path = "qualification_process.rs"]
mod processes;

const SCENARIOS: [&str; 6] = [
    "identical_startup",
    "distinct_startup",
    "eviction",
    "client_cancellation",
    "version_replacement",
    "idle_shutdown_cleanup",
];

struct Seed(u64);
impl Seed {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
        value ^ (value >> 31)
    }

    fn jitter(&mut self) {
        thread::sleep(Duration::from_millis(self.next() % 35));
    }
}

struct Run {
    child: Child,
    log: PathBuf,
    proof: PathBuf,
}

impl Run {
    fn spawn(
        mut command: Command,
        artifact: &Path,
        label: &str,
        process_log: &Path,
    ) -> Result<Self> {
        let log = artifact.join(format!("{label}.stderr"));
        let proof = artifact.join(format!("{label}.json"));
        let child = command
            .env("FAKE_SDK_PROCESS_LOG", process_log)
            .env("FLUX_TEST_EVIDENCE", &proof)
            .stdout(fs::File::create_new(
                artifact.join(format!("{label}.stdout")),
            )?)
            .stderr(fs::File::create_new(&log)?)
            .spawn()?;
        Ok(Self { child, log, proof })
    }

    fn wait(&mut self) -> Result<ExitStatus> {
        let mut status = None;
        ensure!(
            wait_runner_condition(|| {
                status = self.child.try_wait().unwrap();
                status.is_some()
            }),
            "Flux child did not finish before the race deadline: {}",
            self.log.display()
        );
        Ok(status.unwrap())
    }

    fn expect(&mut self, compiler: &[&str], storage: Option<&str>) -> Result<Value> {
        ensure!(
            self.wait()?.success(),
            "Flux child failed: {}",
            self.log.display()
        );
        let value: Value = serde_json::from_reader(fs::File::open(&self.proof)?)?;
        ensure!(
            value["route"] == "direct"
                && value["recoveries"] == 0
                && value["exit_code"] == 0
                && value["worker_launches"] == json!(["test/widget_test.dart"])
                && compiler.contains(&value["compiler"].as_str().unwrap_or_default()),
            "lost, rebuilt or replayed work: {value}"
        );
        if let Some(storage) = storage {
            ensure!(
                value["cache"]["kernel_storage"] == json!([storage]),
                "wrong cache admission: {value}"
            );
        }
        Ok(value)
    }

    fn reached(&mut self, message: &str) -> Result<()> {
        ensure!(
            wait_runner_condition(|| fs::read_to_string(&self.log)
                .is_ok_and(|text| text.contains(message))
                || self.child.try_wait().unwrap().is_some())
                && fs::read_to_string(&self.log)?.contains(message),
            "peer did not reach {message}"
        );
        Ok(())
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

struct Race<'a> {
    sdk: &'a DirectSdk,
    artifact: &'a Path,
    process_log: PathBuf,
    daemons: BTreeSet<u32>,
}

fn barrier() -> Result<TcpListener> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

fn reached(listener: &TcpListener, marker: u8) -> Result<TcpStream> {
    let mut accepted = None;
    ensure!(
        wait_runner_condition(|| match listener.accept() {
            Ok((stream, _)) => {
                accepted = Some(stream);
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => false,
            Err(error) => panic!("accepting race barrier: {error}"),
        }),
        "missing fake SDK barrier {marker}"
    );
    let mut stream = accepted.unwrap();
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(4)))?;
    let mut actual = [0];
    stream.read_exact(&mut actual)?;
    ensure!(actual == [marker], "wrong fake SDK barrier: {actual:?}");
    Ok(stream)
}

impl Race<'_> {
    fn launch(&self, command: Command, label: &str) -> Result<Run> {
        Run::spawn(command, self.artifact, label, &self.process_log)
    }

    fn processes(&self) -> Result<Vec<(String, u32)>> {
        fs::read_to_string(&self.process_log)?
            .lines()
            .map(|line| {
                let (phase, pid) = line.split_once(' ').context("malformed process marker")?;
                Ok((phase.to_owned(), pid.parse()?))
            })
            .collect()
    }

    fn owner(&mut self) -> Result<u32> {
        let snapshot = processes::snapshot()?;
        let owners = self
            .processes()?
            .iter()
            .filter_map(|(phase, pid)| {
                (phase == "suite-compiler")
                    .then(|| snapshot.get(pid).map(|process| process.parent))
                    .flatten()
            })
            .collect::<BTreeSet<_>>();
        ensure!(
            owners.len() == 1,
            "expected exactly one daemon owning an active frontend: {owners:?}"
        );
        let pid = *owners.first().unwrap();
        ensure!(
            processes::rss(pid, &snapshot[&pid])? > 0,
            "could not observe daemon owner"
        );
        self.daemons.insert(pid);
        Ok(pid)
    }

    fn publications(&self) -> Result<BTreeSet<PathBuf>> {
        let state = self.sdk.root.join(".dart_tool/flux_test");
        let index: Value = serde_json::from_reader(fs::File::open(state.join("index.json"))?)?;
        let mut kernels = BTreeSet::new();
        for (key, item) in index.as_object().context("partial cache index")? {
            let generation = item["generation"]
                .as_str()
                .context("partial generation index")?;
            let dir = state.join("kernels").join(key).join(generation);
            let _: Value = serde_json::from_reader(fs::File::open(dir.join("manifest.json"))?)?;
            let mut magic = [0; 4];
            let kernel = dir.join("test.dill");
            fs::File::open(&kernel)?.read_exact(&mut magic)?;
            ensure!(magic == *b"\x90\xab\xcd\xef", "partial published dill");
            kernels.insert(kernel);
        }
        Ok(kernels)
    }

    fn active_clean(&self) -> Result<()> {
        let graph = self.sdk.root.join(".dart_tool/package_graph.json");
        let before = fs::read(&graph)?;
        let cleanup = clean(&self.sdk.root);
        ensure!(
            !cleanup.status.success() && fs::read(graph)? == before,
            "cleanup deleted an active project: {cleanup:?}"
        );
        Ok(())
    }

    fn finish(&self) -> Result<()> {
        let result = clean(&self.sdk.root);
        fs::write(self.artifact.join("cleanup.stderr"), &result.stderr)?;
        ensure!(
            result.status.success()
                && self.sdk.root.join(".flux-test.lock").is_file()
                && !self.sdk.root.join(".dart_tool").exists(),
            "cleanup did not retire the idle owner"
        );
        let pids = self
            .processes()?
            .into_iter()
            .map(|(_, pid)| pid)
            .chain(self.daemons.iter().copied())
            .collect::<BTreeSet<_>>();
        ensure!(
            wait_runner_condition(|| processes::snapshot()
                .is_ok_and(|snapshot| pids.iter().all(|pid| !snapshot.contains_key(pid)))),
            "orphaned daemon, compiler or worker remains"
        );
        ensure!(self.sdk.delegations() == 0, "race delegated to Flutter");
        Ok(())
    }

    fn startup(&mut self, seed: &mut Seed, distinct: bool) -> Result<()> {
        let compiler = barrier()?;
        let worker = barrier()?;
        let mut runs = Vec::with_capacity(2);
        let first = seed.next() % 2;
        for side in [first, 1 - first] {
            let mut command = resident(self.sdk);
            command
                .env(
                    "FAKE_SDK_COMPILER_BARRIER",
                    compiler.local_addr()?.to_string(),
                )
                .env("FAKE_SDK_BARRIER_ONCE", "1")
                .env("FAKE_SDK_WORKER_ADDRESS", worker.local_addr()?.to_string());
            if distinct {
                command.arg(format!("--dart-define=SELECTION={side}"));
            }
            runs.push(self.launch(command, &format!("peer-{side}"))?);
            seed.jitter();
        }
        let compilation = reached(&compiler, b'C')?;
        self.owner()?;
        self.active_clean()?;
        seed.jitter();
        drop(compilation);
        let first = reached(&worker, b'W')?;
        let second = reached(&worker, b'W')?;
        self.active_clean()?;
        ensure!(
            self.publications()?.len() == if distinct { 2 } else { 1 },
            "wrong publication count during worker overlap"
        );
        seed.jitter();
        drop((first, second));
        let mut misses = 0;
        for run in &mut runs {
            misses += usize::from(
                run.expect(&["disk", "daemon_full"], Some("pinned"))?["compiler"] != "disk",
            );
        }
        ensure!(
            misses == if distinct { 2 } else { 1 },
            "lost or redundant compilation in startup race"
        );
        Ok(())
    }

    fn eviction(&mut self, seed: &mut Seed) -> Result<()> {
        let worker = barrier()?;
        let mut readers = Vec::with_capacity(5);
        let start = seed.next() % 5;
        let direction = if seed.next().is_multiple_of(2) { 1 } else { 4 };
        for index in (0..5).map(|index| (start + index * direction) % 5) {
            let mut command = resident(self.sdk);
            command
                .env("FAKE_SDK_WORKER_ADDRESS", worker.local_addr()?.to_string())
                .arg(format!("--dart-define=PIN={index}"));
            readers.push((
                self.launch(command, &format!("pinned-{index}"))?,
                reached(&worker, b'W')?,
            ));
            seed.jitter();
        }
        self.owner()?;
        let pinned = self.publications()?;
        ensure!(pinned.len() == 5, "not all five readers are pinned");
        let sixth = || {
            let mut command = resident(self.sdk);
            command.arg("--dart-define=PIN=6");
            command
        };
        let mut missed = self.launch(sixth(), "private")?;
        self.active_clean()?;
        missed.expect(&["daemon_full"], Some("private"))?;
        ensure!(
            self.publications()? == pinned && pinned.iter().all(|file| file.is_file()),
            "eviction removed an active generation"
        );
        let released = seed.next() as usize % readers.len();
        let (mut reader, socket) = readers.swap_remove(released);
        drop(socket);
        reader.expect(&["daemon_full"], Some("pinned"))?;
        self.launch(sixth(), "cached")?
            .expect(&["daemon_full"], Some("pinned"))?;
        let after = self.publications()?;
        ensure!(
            after.len() == 5 && pinned.intersection(&after).count() == 4,
            "eviction did not publish after a reader released its pin"
        );
        for (mut run, socket) in readers {
            drop(socket);
            run.expect(&["daemon_full"], Some("pinned"))?;
        }
        Ok(())
    }

    fn cancel(&mut self, seed: &mut Seed) -> Result<()> {
        let compiler = barrier()?;
        let mut command = resident(self.sdk);
        command
            .env(
                "FAKE_SDK_COMPILER_BARRIER",
                compiler.local_addr()?.to_string(),
            )
            .env("FAKE_SDK_BARRIER_ONCE", "1");
        let mut first = self.launch(command, "active")?;
        let active = reached(&compiler, b'C')?;
        self.owner()?;
        seed.jitter();
        let mut peer = resident(self.sdk);
        peer.arg("--dart-define=PEER=1");
        let mut peer = self.launch(peer, "queued")?;
        peer.reached("queued Flutter compilation")?;
        let kill_active = seed.next().is_multiple_of(2);
        let (cancelled, remaining) = if kill_active {
            (&mut first, &mut peer)
        } else {
            (&mut peer, &mut first)
        };
        cancelled.child.kill()?;
        ensure!(
            !cancelled.wait()?.success(),
            "cancelled caller did not stop"
        );
        seed.jitter();
        drop(active);
        remaining.expect(&["daemon_full"], Some("pinned"))?;
        ensure!(
            self.publications()?.len() == 1
                && self.sdk.launches().matches("suite-worker\n").count() == 1,
            "cancelled CLI published or launched a worker"
        );
        Ok(())
    }

    fn replace(&mut self, seed: &mut Seed) -> Result<()> {
        let compiler = barrier()?;
        let mut command = resident(self.sdk);
        command.env(
            "FAKE_SDK_COMPILER_BARRIER",
            compiler.local_addr()?.to_string(),
        );
        let mut first = self.launch(command, "old")?;
        let socket = reached(&compiler, b'C')?;
        let prior = self.owner()?;
        let replacement = self
            .sdk
            .record
            .with_file_name(format!("replacement{}", env::consts::EXE_SUFFIX));
        fs::copy(env!("CARGO_BIN_EXE_flux"), &replacement)?;
        fs::File::options()
            .append(true)
            .open(&replacement)?
            .write_all(b"distinct release qualification identity")?;
        let mut command = Command::new(replacement);
        command
            .current_dir(&self.sdk.root)
            .env("FLUTTER_ROOT", &self.sdk.sdk)
            .env("FAKE_SDK_MODE", "resident")
            .env("FAKE_SDK_RECORD", &self.sdk.record)
            .arg("-v")
            .args(["test", "--dart-define=REPLACEMENT=1"]);
        for flag in ["CI", "GITHUB_ACTIONS", "GITLAB_CI", "TF_BUILD"] {
            command.env_remove(flag);
        }
        seed.jitter();
        let mut next = self.launch(command, "new")?;
        next.reached("replacing Compiler Daemon")?;
        ensure!(
            first.child.try_wait()?.is_none(),
            "replacement interrupted an admitted peer"
        );
        seed.jitter();
        drop(socket);
        first.expect(&["daemon_full"], Some("pinned"))?;
        next.expect(&["daemon_full"], Some("pinned"))?;
        let current = self.owner()?;
        ensure!(
            current != prior
                && !processes::snapshot()?.contains_key(&prior)
                && self.publications()?.len() == 2,
            "replacement overlapped daemon ownership or lost a publication"
        );
        Ok(())
    }

    fn shutdown(&mut self, seed: &mut Seed) -> Result<()> {
        self.launch(resident(self.sdk), "seed")?
            .expect(&["daemon_full"], Some("pinned"))?;
        self.owner()?;
        let graph = self.sdk.root.join(".dart_tool/package_graph.json");
        let before = fs::read(&graph)?;
        let mut flux = resident(self.sdk);
        flux.arg("--dart-define=RACING=1");
        let mut clean = Command::new(env!("CARGO_BIN_EXE_flux"));
        clean.current_dir(&self.sdk.root).arg("clean");
        let (mut cli, mut cleanup) = if seed.next().is_multiple_of(2) {
            let cli = self.launch(flux, "racing-test")?;
            seed.jitter();
            (cli, self.launch(clean, "racing-clean")?)
        } else {
            let cleanup = self.launch(clean, "racing-clean")?;
            seed.jitter();
            (self.launch(flux, "racing-test")?, cleanup)
        };
        let test_status = cli.wait()?;
        let clean_status = cleanup.wait()?;
        if clean_status.success() {
            ensure!(
                !graph.exists() && self.sdk.root.join(".flux-test.lock").is_file(),
                "successful idle cleanup did not retire state"
            );
            if !test_status.success() {
                let message = fs::read_to_string(&cli.log)?;
                ensure!(
                    message.contains("Package graph is outdated") || message.contains("cleanup"),
                    "race lost a test for an unexpected reason: {message}"
                );
                ensure!(
                    self.sdk.launches().matches("suite-worker\n").count() == 1,
                    "rejected race launched a worker"
                );
            }
        } else {
            ensure!(
                test_status.success() && fs::read(&graph)? == before,
                "cleanup disrupted an admitted caller"
            );
            ensure!(
                self.publications()?.len() == 2,
                "racing test did not publish its generation"
            );
        }
        if test_status.success() {
            cli.expect(&["daemon_full"], Some("pinned"))?;
        }
        Ok(())
    }
}

#[test]
#[ignore = "release-only randomized races; set FLUX_QUALIFICATION_OUT and compile with FLUX_DEV_FLUTTER_RUNNER=1 cargo test --release"]
fn daemon_release_randomized() -> Result<()> {
    ensure!(
        option_env!("FLUX_DEV_FLUTTER_RUNNER") == Some("1") && !cfg!(debug_assertions),
        "compile the race harness with FLUX_DEV_FLUTTER_RUNNER=1 cargo test --release"
    );
    let out =
        PathBuf::from(env::var_os("FLUX_QUALIFICATION_OUT").context("set FLUX_QUALIFICATION_OUT")?)
            .canonicalize()?;
    let smoke = env::var("FLUX_QUALIFICATION_RACE_SMOKE").as_deref() == Ok("1");
    let head = Command::new("git")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["rev-parse", "HEAD"])
        .output()?;
    ensure!(head.status.success(), "could not identify Flux commit");
    let commit = std::str::from_utf8(&head.stdout)?.trim().to_owned();
    if !smoke {
        ensure!(
            Command::new("git")
                .current_dir(env!("CARGO_MANIFEST_DIR"))
                .args(["diff", "--quiet", "HEAD", "--"])
                .status()?
                .success(),
            "qualify a committed Flux candidate, not a modified worktree"
        );
    }
    let output = out.join("races-raw");
    fs::create_dir(&output)?;
    let count = if smoke { SCENARIOS.len() } else { 100 };
    let base = match env::var("FLUX_QUALIFICATION_SEED") {
        Ok(seed) => seed.parse::<u64>()?,
        Err(env::VarError::NotPresent) => {
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos() as u64
        }
        Err(error) => return Err(error.into()),
    };
    let mut stream = Seed(base);
    let offset = stream.next() as usize % SCENARIOS.len();
    let mut ledger = fs::File::create_new(out.join("seeds.jsonl"))?;
    let mut results = Vec::with_capacity(count);
    for index in 0..count {
        let scenario = SCENARIOS[(index + offset) % SCENARIOS.len()];
        let seed = stream.next();
        let mut rng = Seed(seed);
        let artifact = output.join(index.to_string());
        fs::create_dir(&artifact)?;
        writeln!(
            ledger,
            "{}",
            json!({"iteration": index, "seed": seed, "scenario": scenario})
        )?;
        ledger.flush()?;
        let sdk = DirectSdk::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
        let process_log = artifact.join("pids.log");
        let mut race = Race {
            sdk: &sdk,
            artifact: &artifact,
            process_log,
            daemons: BTreeSet::new(),
        };
        let result = match scenario {
            "identical_startup" => race.startup(&mut rng, false),
            "distinct_startup" => race.startup(&mut rng, true),
            "eviction" => race.eviction(&mut rng),
            "client_cancellation" => race.cancel(&mut rng),
            "version_replacement" => race.replace(&mut rng),
            "idle_shutdown_cleanup" => race.shutdown(&mut rng),
            _ => unreachable!(),
        };
        let cleanup = race.finish();
        fs::write(artifact.join("launches.log"), sdk.launches())?;
        let row = json!({"iteration": index, "seed": seed, "scenario": scenario, "passed": result.is_ok() && cleanup.is_ok(),
            "race_error": result.err().map(|error| format!("{error:#}")), "cleanup_error": cleanup.err().map(|error| format!("{error:#}")), "owner_pids": race.daemons});
        serde_json::to_writer_pretty(fs::File::create_new(artifact.join("result.json"))?, &row)?;
        results.push(row);
    }
    serde_json::to_writer_pretty(
        fs::File::create_new(out.join("races.json"))?,
        &json!({"version": 1,
        "profile": if smoke { "smoke" } else { "release" }, "commit": commit,
        "os": env::consts::OS, "arch": env::consts::ARCH, "base_seed": base, "iterations": results}),
    )?;
    ensure!(
        results.iter().all(|result| result["passed"] == true),
        "randomized lifetime race failed; see races.json and seeds.jsonl"
    );
    Ok(())
}
