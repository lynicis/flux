use super::{
    Bundle, SdkArtifacts,
    process::{self, Process},
    websocket::Socket,
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(super) struct Worker<'a> {
    pub sdk: &'a SdkArtifacts,
    pub cwd: &'a Path,
    pub bundle: &'a Bundle,
    pub kernel: &'a Path,
    pub packages: &'a Path,
    pub suite: &'a Path,
    pub app: &'a str,
}

impl Worker<'_> {
    pub(super) fn run(&self, probe_deadline: Option<Instant>) -> Result<Results> {
        let report = probe_deadline.is_none();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let mut nonce = [0; 16];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| anyhow::anyhow!("generating worker connection token"))?;
        let token = URL_SAFE_NO_PAD.encode(nonce);
        let mut command = Command::new(&self.sdk.tester);
        command
            .current_dir(self.cwd)
            .args([
                "--disable-vm-service",
                "--enable-checked-mode",
                "--verify-entry-points",
                "--enable-software-rendering",
                "--skia-deterministic-rendering",
                "--non-interactive",
                "--use-test-fonts",
                "--disable-asset-fonts",
            ])
            .arg(path_option("--icu-data-file-path=", &self.sdk.icu))
            .arg(path_option("--packages=", self.packages))
            .arg(path_option("--flutter-assets-dir=", &self.bundle.assets))
            .arg(self.kernel)
            .env("SERVER_PORT", listener.local_addr()?.port().to_string())
            .env("FLUX_TEST_TOKEN", &token)
            .env("FLUX_TEST_SUITE", self.suite)
            .env("FLUTTER_TEST", "true")
            .env("FONTCONFIG_FILE", &self.bundle.font_config)
            .env("UNIT_TEST_ASSETS", &self.bundle.assets)
            .env("APP_NAME", self.app)
            .env_remove("FLUTTER_TEST_IMPELLER")
            .stdin(Stdio::null());
        if !report {
            command.stdout(Stdio::null()).stderr(Stdio::null());
        }
        let startup = probe_deadline.unwrap_or_else(|| Instant::now() + Duration::from_secs(15));
        let mut child = Process::spawn(&mut command)?;
        let stream = loop {
            process::check(Some(startup))?;
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if let Some(status) = child.child.try_wait()? {
                        bail!("flutter_tester exited before connecting ({status})");
                    }
                    std::thread::sleep(process::POLL);
                }
                Err(error) => return Err(error.into()),
            }
        };
        let mut socket = Socket::upgrade(stream, &token, startup)
            .context("upgrading flutter_tester connection")?;
        socket.deadline(probe_deadline);
        let display = self.suite.strip_prefix(self.cwd).unwrap_or(self.suite);
        let results = listen(socket, self.suite, display, probe_deadline)
            .context("receiving RemoteListener results")?;
        // The engine may keep event sources alive after RemoteListener closes.
        // A completed protocol run, not spontaneous engine exit, ends a Test Suite.
        if let Some(status) = child.child.try_wait()? {
            ensure!(status.success(), "flutter_tester exited with {status}");
        }
        Ok(results)
    }
}

fn shutdown_deadline(probe: Option<Instant>) -> Instant {
    let grace = Instant::now() + Duration::from_secs(2);
    probe.map_or(grace, |deadline| grace.min(deadline))
}

fn path_option(option: &str, path: &Path) -> std::ffi::OsString {
    let mut arg = std::ffi::OsString::from(option);
    arg.push(path);
    arg
}

#[derive(Debug, Default)]
pub(super) struct Results {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
}

fn listen(
    mut socket: Socket,
    suite: &Path,
    display: &Path,
    deadline: Option<Instant>,
) -> Result<Results> {
    let path = suite.to_str().context("non-UTF-8 suite path")?;
    let os = if cfg!(target_os = "macos") {
        "mac-os"
    } else {
        std::env::consts::OS
    };
    socket.send(json!([0, {
        "type": "initial",
        "platform": {"runtime": "vm", "compiler": "kernel", "os": os, "inGoogle": false},
        "metadata": {"timeout": {"scaleFactor": 1}, "tags": [], "onPlatform": [], "forTag": {}},
        "path": path,
        "asciiGlyphs": false,
        "platformVariables": ["vm"],
        "collectTraces": false,
        "noRetry": true,
        "allowDuplicateTestNames": true,
        "foldTraceExcept": [],
        "foldTraceOnly": [],
        "ignoreTimeouts": false
    }]))?;
    let report = deadline.is_none();
    let discovery = loop {
        let (id, body) = socket
            .receive()?
            .context("flutter_tester closed before suite discovery")?;
        ensure!(id == 0, "unexpected channel before suite discovery");
        let body = body.context("suite channel closed before discovery")?;
        if text(&body, "type")? == "success" {
            break body;
        }
        suite_event(&body, report.then_some(display))?;
    };
    let root = &discovery["root"];
    ensure!(text(root, "type")? == "group", "expected suite root group");
    let mut runner = Runner {
        socket,
        live: Vec::new(),
        declared: HashSet::new(),
        skipped: 0,
        report: report.then_some(display),
    };
    runner.execute(root, false)?;
    runner.socket.deadline(Some(shutdown_deadline(deadline)));
    runner.socket.send(json!([0, {"type": "close"}]))?;
    while let Some((id, body)) = runner.socket.receive()? {
        runner.event(id, body.as_ref())?;
    }
    let mut results = Results {
        skipped: runner.skipped,
        ..Results::default()
    };
    for live in runner.live {
        match live.outcome.context("missing case outcome")? {
            Outcome::Passed if !live.hook => results.passed += 1,
            Outcome::Failed => results.failed += 1,
            Outcome::Skipped if !live.hook => results.skipped += 1,
            _ => (),
        }
    }
    Ok(results)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Passed,
    Failed,
    Skipped,
}

struct Live<'a> {
    name: &'a str,
    hook: bool,
    outcome: Option<Outcome>,
    done: bool,
    closed: bool,
}

struct Runner<'a> {
    socket: Socket,
    live: Vec<Live<'a>>,
    declared: HashSet<usize>,
    skipped: usize,
    report: Option<&'a Path>,
}

impl<'a> Runner<'a> {
    fn execute(&mut self, value: &'a Value, skip: bool) -> Result<()> {
        let skip = skip || skip_entry(value)?;
        match text(value, "type")? {
            "test" if skip => self.skipped += 1,
            "test" => {
                self.run_case(value, false)?;
            }
            "group" => {
                let passed_setup = skip || self.hook(value, "setUpAll")?;
                if passed_setup {
                    for child in value["entries"]
                        .as_array()
                        .context("invalid group entries")?
                    {
                        self.execute(child, skip)?;
                    }
                }
                if !skip {
                    self.hook(value, "tearDownAll")?;
                }
            }
            kind => bail!("unexpected suite entry {kind}"),
        }
        Ok(())
    }

    fn hook(&mut self, value: &'a Value, field: &str) -> Result<bool> {
        let hook = value
            .get(field)
            .with_context(|| format!("missing group {field}"))?;
        Ok(hook.is_null() || self.run_case(hook, true)? == Outcome::Passed)
    }

    fn run_case(&mut self, value: &'a Value, hook: bool) -> Result<Outcome> {
        let name = text(value, "name")?;
        let channel = usize::try_from(
            value["channel"]
                .as_u64()
                .context("invalid declared case channel")?,
        )?;
        ensure!(
            channel % 2 == 1 && channel < usize::MAX && self.declared.insert(channel),
            "invalid or duplicate case channel {channel}"
        );
        let index = self.live.len();
        self.live.push(Live {
            name,
            hook,
            outcome: None,
            done: false,
            closed: false,
        });
        self.socket
            .send(json!([channel + 1, {"command": "run", "channel": 2 * index + 1}]))?;
        while !self.live[index].done {
            let (id, body) = self
                .socket
                .receive()?
                .with_context(|| format!("flutter_tester closed while running {name}"))?;
            self.event(id, body.as_ref())?;
        }
        self.live[index]
            .outcome
            .context("case completed without an outcome")
    }

    fn event(&mut self, id: usize, body: Option<&Value>) -> Result<()> {
        if id == 0 {
            return body.map_or(Ok(()), |body| suite_event(body, self.report));
        }
        ensure!(
            id.is_multiple_of(2),
            "unexpected worker-originated channel {id}"
        );
        let live = self
            .live
            .get_mut(id / 2 - 1)
            .with_context(|| format!("unknown case channel {id}"))?;
        let name = live.name;
        ensure!(!live.closed, "event after case channel closed: {name}");
        let Some(body) = body else {
            ensure!(live.done, "case channel closed before completion: {name}");
            live.closed = true;
            return Ok(());
        };
        match text(body, "type")? {
            "state-change" => {
                let outcome = match text(body, "result")? {
                    "success" => Outcome::Passed,
                    "error" | "failure" => Outcome::Failed,
                    "skipped" => Outcome::Skipped,
                    other => bail!("unexpected result {other} for {name}"),
                };
                match text(body, "status")? {
                    "running"
                        if !live.done && outcome == Outcome::Passed && live.outcome.is_none() => {}
                    "complete"
                        if live.outcome != Some(Outcome::Failed) || outcome == Outcome::Failed =>
                    {
                        live.outcome = Some(outcome)
                    }
                    other => bail!("unexpected case state {other} for {name}"),
                }
            }
            "error" => {
                live.outcome = Some(Outcome::Failed);
                report_error(name, &body["error"], self.report)?;
            }
            "message" => {
                let message = text(body, "text")?;
                match text(body, "message-type")? {
                    "print" if self.report.is_some() => eprintln!("{message}"),
                    "print" | "skip" => (),
                    kind => bail!("unexpected case message {kind}"),
                }
            }
            "complete" => {
                ensure!(
                    !live.done && live.outcome.is_some(),
                    "unexpected completion for {name}"
                );
                live.done = true;
            }
            kind => bail!("unexpected case event {kind}"),
        }
        Ok(())
    }
}

fn skip_entry(value: &Value) -> Result<bool> {
    let metadata = value["metadata"]
        .as_object()
        .context("invalid suite entry metadata")?;
    ensure!(
        metadata.get("testOn").is_none_or(Value::is_null)
            && metadata
                .get("onPlatform")
                .is_none_or(|field| field.as_array().is_some_and(Vec::is_empty)),
        "platform-specific suite metadata is not supported"
    );
    match metadata.get("skip") {
        Some(Value::Bool(skip)) => Ok(*skip),
        Some(Value::Null) | None => Ok(false),
        _ => bail!("invalid skip metadata"),
    }
}

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field]
        .as_str()
        .with_context(|| format!("missing string field {field}"))
}

fn suite_event(body: &Value, report: Option<&Path>) -> Result<()> {
    match text(body, "type")? {
        "print" => {
            if report.is_some() {
                eprintln!("{}", text(body, "line")?);
            }
        }
        "loadException" => bail!("could not load suite: {}", text(body, "message")?),
        "error" => {
            report_error("Test Suite", &body["error"], report)?;
            bail!("suite error: {}", text(&body["error"], "toString")?);
        }
        kind => bail!("unexpected suite event {kind}"),
    }
    Ok(())
}

fn report_error(name: &str, error: &Value, report: Option<&Path>) -> Result<()> {
    let description = text(error, "toString")?;
    let trace = text(error, "stackChain")?;
    if let Some(suite) = report {
        eprintln!("{}: {name}: {description}\n{trace}", suite.display());
    }
    Ok(())
}
