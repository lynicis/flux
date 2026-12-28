#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
#[cfg(unix)]
use unix as transport;
#[cfg(windows)]
use windows as transport;

use super::{
    compiler,
    evidence::{Compiler, Evidence},
    kernel_cache, process,
};
use crate::flutter_test::lifecycle::{project_guard, state_dir};
use anyhow::{Context, Result, bail, ensure};
use kernel_cache::{CompilationLock, Kernel, Selection};
use ring::digest::{Context as Sha256, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::cell::RefCell;
use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Child as DaemonChild;
#[cfg(any(unix, test))]
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, TryLockError as TryMutexError};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use transport::{Endpoint, Stream};
#[cfg(windows)]
use windows::DaemonChild;

const CONNECT: Duration = Duration::from_millis(500);
const READY: Duration = Duration::from_secs(3);
const SHUTDOWN: Duration = Duration::from_secs(3);
const IDLE: Duration = Duration::from_secs(600);
const MAX_FRAME: usize = 16 * 1024 * 1024;
const MAX_WORK: usize = 64;
const MAX_CONNECTIONS: usize = MAX_WORK + 8;
const PROTOCOL: u32 = 1;
const START: &str = "daemon-startup.lock";
const OWNER: &str = "daemon-owner.lock";
const COMMAND: &str = "__flux_compiler_daemon_v1";

pub(super) struct Driver<'a> {
    pub(super) used: bool,
    enabled: bool,
    evidence: &'a Evidence,
}

impl<'a> Driver<'a> {
    pub(super) fn new(no_daemon: bool, evidence: &'a Evidence) -> Self {
        let ci = std::env::var_os("CI").is_some_and(|value| {
            let value = value.to_string_lossy();
            !value.is_empty()
                && !["false", "0", "no", "off"]
                    .iter()
                    .any(|falsey| value.eq_ignore_ascii_case(falsey))
        });
        let provider = ["GITHUB_ACTIONS", "GITLAB_CI", "TF_BUILD"]
            .iter()
            .any(|key| std::env::var_os(key).is_some());
        Self {
            used: false,
            enabled: !no_daemon && !ci && !provider,
            evidence,
        }
    }

    pub(super) fn compile(
        &mut self,
        root: &Path,
        workspace: &Path,
        mut selection: Selection<'_>,
    ) -> Result<Kernel> {
        if let Some(kernel) = kernel_cache::lookup(root, &selection)? {
            self.evidence.cache("kernel", "hit");
            return Ok(kernel);
        }
        if self.enabled {
            let result = (|| {
                if selection.refresh {
                    let mut id = [0; 16];
                    SystemRandom::new()
                        .fill(&mut id)
                        .map_err(|_| anyhow::anyhow!("could not identify compiler refresh"))?;
                    selection.refresh_id = Some(id);
                }
                request(root, workspace, &selection)
            })();
            let result = if result.as_ref().is_err_and(|error| error.is::<Draining>()) {
                request(root, workspace, &selection)
            } else {
                result
            };
            match result {
                Ok((result, used)) => {
                    self.used |= used;
                    if used {
                        self.evidence.cache_miss("kernel", selection.refresh);
                    } else {
                        self.evidence.cache("kernel", "hit");
                    }
                    return result;
                }
                Err(error) => {
                    process::check(None)?;
                    self.enabled = false;
                    self.evidence.record(|report| report.recoveries += 1);
                    if selection.verbose {
                        eprintln!(
                            "flux: Compiler Daemon unavailable; recovering statelessly ({error:#})"
                        );
                    }
                }
            }
        }
        let lock = CompilationLock::open(root)?;
        let _compilation = lock.acquire()?;
        let packages = kernel_cache::packages(root);
        let prepared =
            kernel_cache::prepare(root, &selection, workspace, None, false, |bootstrap, _| {
                self.evidence.cache_miss("kernel", selection.refresh);
                compiler::compile(
                    &selection.sdk,
                    root,
                    compiler::Job {
                        bootstrap,
                        workspace,
                        packages: &packages,
                        defines: &selection.defines,
                        deadline: None,
                        probe: false,
                    },
                )
            })?;
        if matches!(prepared.kernel.source, Compiler::Disk) {
            self.evidence.cache("kernel", "hit");
        }
        Ok(prepared.kernel)
    }
}

// The control handshake remains readable across changes to the compile payload.
#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
struct Identity {
    project: String,
    build: String,
    protocol: u32,
}

impl Identity {
    fn new(root: &Path) -> Result<Self> {
        static BUILD: OnceLock<String> = OnceLock::new();
        let build = if let Some(build) = BUILD.get() {
            build.clone()
        } else {
            // Digest the running image, not just the package version or its filesystem name.
            #[cfg(target_os = "linux")]
            let image = PathBuf::from("/proc/self/exe");
            #[cfg(not(target_os = "linux"))]
            let image = std::env::current_exe()?;
            let build = build_identity(&image)?;
            let _ = BUILD.set(build.clone());
            build
        };
        Ok(Self {
            project: project_id(root),
            build,
            protocol: PROTOCOL,
        })
    }
}

fn build_identity(image: &Path) -> Result<String> {
    let mut file = File::open(image)?;
    let mut sha = Sha256::new(&SHA256);
    let mut bytes = [0; 65536];
    loop {
        process::check(None)?;
        let count = file.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        sha.update(&bytes[..count]);
    }
    Ok(sha
        .finish()
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn project_id(root: &Path) -> String {
    crate::cache::sha256_hex(root.as_os_str().as_encoded_bytes())
}

#[derive(Deserialize, Serialize)]
struct Frame<T> {
    id: u64,
    message: T,
}

#[derive(Deserialize, Serialize)]
enum Request<'a> {
    Hello(Identity),
    Health,
    Shutdown,
    Compile(Box<Selection<'a>>),
    Accept,
    Cancel,
}

#[derive(Deserialize, Serialize)]
enum Reply {
    Hello {
        identity: Identity,
        draining: bool,
    },
    Healthy {
        draining: bool,
    },
    Stopping,
    Refused,
    Queued,
    Retired,
    Infrastructure,
    Failure(String),
    Diagnostic(compiler::Diagnostics),
    Built {
        path: PathBuf,
        cached: bool,
        mode: CompileMode,
    },
}

#[derive(Clone, Copy, Deserialize, Serialize)]
enum CompileMode {
    Disk,
    Full,
    Incremental,
}

struct Channel {
    stream: Stream,
    header: [u8; 4],
    offset: usize,
    body: Vec<u8>,
    interrupted: bool,
}

impl Channel {
    fn new(stream: Stream) -> Self {
        Self {
            stream,
            header: [0; 4],
            offset: 0,
            body: Vec::new(),
            interrupted: false,
        }
    }

    fn poll<T: DeserializeOwned>(&mut self) -> Result<Option<Frame<T>>> {
        loop {
            let bytes = if self.offset < 4 {
                &mut self.header[self.offset..]
            } else {
                &mut self.body[self.offset - 4..]
            };
            match self.stream.read(bytes) {
                Ok(0) => bail!("Compiler Daemon connection closed"),
                Ok(count) => self.offset += count,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
            if self.offset == 4 {
                let count = u32::from_be_bytes(self.header) as usize;
                ensure!(
                    (1..=MAX_FRAME).contains(&count),
                    "invalid Compiler Daemon frame length"
                );
                self.body.resize(count, 0);
            } else if self.offset > 4 && self.offset - 4 == self.body.len() {
                let decoded = serde_json::from_slice(&self.body)
                    .ok()
                    .context("malformed Compiler Daemon message")?;
                self.offset = 0;
                return Ok(Some(decoded));
            }
        }
    }

    fn check_request(&mut self, id: u64) -> Result<()> {
        if !self.interrupted {
            match self.poll::<Request<'static>>() {
                Ok(None) => return Ok(()),
                Ok(Some(Frame {
                    id: cancel_id,
                    message: Request::Cancel,
                })) if cancel_id == id => {}
                Ok(Some(_)) => {
                    self.interrupted = true;
                    bail!("unexpected message during Flutter compilation");
                }
                Err(_) => {}
            }
            self.interrupted = true;
        }
        Err(Interrupted.into())
    }

    fn receive<T: DeserializeOwned>(
        &mut self,
        deadline: Option<Instant>,
        check: impl Fn() -> Result<()>,
    ) -> Result<Frame<T>> {
        loop {
            check()?;
            // A fragmented frame retains its read cursor.
            if let Some(frame) = self.poll()? {
                return Ok(frame);
            }
            ensure!(
                deadline.is_none_or(|deadline| Instant::now() < deadline),
                "Compiler Daemon response timed out"
            );
            std::thread::sleep(process::POLL);
        }
    }

    fn send<T: Serialize>(
        &mut self,
        id: u64,
        message: T,
        deadline: Instant,
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        let body = serde_json::to_vec(&Frame { id, message })
            .map_err(|_| anyhow::anyhow!("encoding Compiler Daemon message"))?;
        ensure!(
            body.len() <= MAX_FRAME,
            "Compiler Daemon message is too large"
        );
        for mut bytes in [(body.len() as u32).to_be_bytes().as_slice(), &body] {
            while !bytes.is_empty() {
                check()?;
                ensure!(
                    Instant::now() < deadline,
                    "writing Compiler Daemon message timed out"
                );
                match self.stream.write(bytes) {
                    Ok(0) => bail!("Compiler Daemon connection closed"),
                    Ok(count) => bytes = &bytes[count..],
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(process::POLL)
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(())
    }

    fn reply(&mut self, id: u64, message: Reply) -> Result<()> {
        self.send(id, message, Instant::now() + SHUTDOWN, || Ok(()))
    }

    fn client_receive(
        &mut self,
        id: u64,
        deadline: Option<Instant>,
        check: impl Fn() -> Result<()>,
    ) -> Result<Reply> {
        let frame = self.receive(deadline, check)?;
        ensure!(frame.id == id, "unexpected Compiler Daemon reply ID");
        Ok(frame.message)
    }
}

fn request(
    root: &Path,
    workspace: &Path,
    selection: &Selection<'_>,
) -> Result<(Result<Kernel>, bool)> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let check = || process::check(None);
    let mut peer = connect_or_spawn(root, id, selection.verbose)?;
    let selection = Selection {
        sdk: std::borrow::Cow::Borrowed(&selection.sdk),
        suites: std::borrow::Cow::Borrowed(&selection.suites),
        defines: std::borrow::Cow::Borrowed(&selection.defines),
        source: std::borrow::Cow::Borrowed(&selection.source),
        call_sites: std::borrow::Cow::Borrowed(&selection.call_sites),
        refresh: selection.refresh,
        refresh_id: selection.refresh_id,
        verbose: selection.verbose,
    };
    let verbose = selection.verbose;
    peer.send(
        id,
        Request::Compile(Box::new(selection)),
        Instant::now() + READY,
        check,
    )?;
    let result = (|| {
        let admitted = peer.client_receive(id, Some(Instant::now() + CONNECT), check)?;
        match admitted {
            Reply::Queued => {
                if verbose {
                    eprintln!("flux: queued Flutter compilation in Compiler Daemon");
                }
            }
            Reply::Refused => return Err(Draining.into()),
            _ => bail!("invalid Compiler Daemon admission reply"),
        }
        let reply = peer.client_receive(id, None, check)?;
        match reply {
            Reply::Built { path, cached, mode } => {
                let source = match mode {
                    CompileMode::Disk => Compiler::Disk,
                    CompileMode::Full => Compiler::DaemonFull,
                    CompileMode::Incremental => Compiler::DaemonIncremental,
                };
                let kernel = Kernel::take(root, workspace, path, cached, source)?;
                peer.send(id, Request::Accept, Instant::now() + SHUTDOWN, check)?;
                ensure!(
                    matches!(
                        peer.client_receive(id, Some(Instant::now() + SHUTDOWN), check)?,
                        Reply::Retired
                    ),
                    "Compiler Daemon did not complete the handoff"
                );
                if verbose {
                    match mode {
                        CompileMode::Disk => eprintln!("flux: Flutter kernel cache hit"),
                        CompileMode::Full => {
                            eprintln!("flux: Compiler Daemon built a Flutter kernel")
                        }
                        CompileMode::Incremental => eprintln!(
                            "flux: Compiler Daemon incrementally rebuilt a Flutter kernel"
                        ),
                    }
                }
                Ok((Ok(kernel), !matches!(mode, CompileMode::Disk)))
            }
            Reply::Diagnostic(diagnostics) => Ok((Err(diagnostics.into()), true)),
            Reply::Failure(message) => Ok((Err(anyhow::anyhow!(message)), true)),
            Reply::Infrastructure => bail!("resident frontend_server failed"),
            _ => bail!("unexpected Compiler Daemon reply"),
        }
    })();
    if let Err(cancelled) = check() {
        // The daemon responds only after retiring this request and the interrupted compiler.
        let deadline = Instant::now() + SHUTDOWN;
        if peer.send(id, Request::Cancel, deadline, || Ok(())).is_ok() {
            while let Ok(reply) = peer.client_receive(id, Some(deadline), || Ok(())) {
                if matches!(reply, Reply::Retired | Reply::Refused) {
                    break;
                }
            }
        }
        return Err(cancelled);
    }
    result
}

fn connect(
    endpoint: &Endpoint,
    identity: &Identity,
    id: u64,
    deadline: Instant,
) -> Result<(Channel, bool)> {
    let check = || process::check(None);
    let stream = loop {
        check()?;
        match endpoint.connect() {
            Ok(stream) => break stream,
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                std::thread::sleep(process::POLL);
            }
            Err(error) => return Err(error).context("connecting to Compiler Daemon"),
        }
    };
    let mut peer = Channel::new(stream);
    peer.send(id, Request::Hello(identity.clone()), deadline, check)?;
    let Reply::Hello {
        identity: remote,
        draining,
    } = peer.client_receive(id, Some(deadline), check)?
    else {
        bail!("invalid Compiler Daemon handshake");
    };
    ensure!(
        remote.project == identity.project,
        "Compiler Daemon is for a different project"
    );
    Ok((peer, !draining && remote == *identity))
}

fn connect_or_spawn(root: &Path, id: u64, verbose: bool) -> Result<Channel> {
    let state = state_dir(root);
    let identity = Identity::new(root)?;
    let endpoint = Endpoint::new(&identity.project)?;
    if let Ok((peer, true)) = connect(&endpoint, &identity, id, Instant::now() + CONNECT) {
        return Ok(peer);
    }
    let _startup = wait_lock(&state.join(START), Instant::now() + READY)?;
    match connect(&endpoint, &identity, id, Instant::now() + CONNECT) {
        Ok((peer, true)) => return Ok(peer),
        Ok((peer, false)) => {
            if verbose {
                eprintln!("flux: replacing Compiler Daemon before compiling");
            }
            shutdown(peer, id, &state)?;
        }
        Err(error) => {
            if try_lock(&state.join(OWNER))?.is_none() {
                // A starter may have exited after spawning a daemon but before it became ready.
                let ready = Instant::now() + CONNECT;
                while Instant::now() < ready {
                    process::check(None)?;
                    if let Ok((peer, true)) = connect(&endpoint, &identity, id, ready) {
                        return Ok(peer);
                    }
                    std::thread::sleep(process::POLL);
                }
                ensure!(
                    try_lock(&state.join(OWNER))?.is_some(),
                    "Compiler Daemon ownership cannot be confirmed: {error:#}"
                );
            }
        }
    }
    let mut child = spawn_daemon(&std::env::current_exe()?, root)?;
    // Once spawned, the daemon can admit other clients before this handshake finishes.
    wait_for_daemon(&mut child, &endpoint, &identity, id)
}

fn spawn_daemon(binary: &Path, root: &Path) -> Result<DaemonChild> {
    process::check(None)?;
    #[cfg(unix)]
    let child = {
        use std::os::unix::process::CommandExt;
        let mut command = Command::new(binary);
        command
            .arg(COMMAND)
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: setsid is async-signal-safe and detaches the daemon from the invoking terminal.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        command.spawn()
    };
    #[cfg(windows)]
    let child = windows::spawn(binary, root);
    child.context("starting Compiler Daemon")
}

fn wait_for_daemon(
    child: &mut DaemonChild,
    endpoint: &Endpoint,
    identity: &Identity,
    id: u64,
) -> Result<Channel> {
    let deadline = Instant::now() + READY;
    loop {
        process::check(Some(deadline))?;
        if let Ok((peer, true)) = connect(
            endpoint,
            identity,
            id,
            deadline.min(Instant::now() + CONNECT),
        ) {
            return Ok(peer);
        }
        ensure!(
            child.try_wait()?.is_none(),
            "Compiler Daemon exited before readiness"
        );
        std::thread::sleep(process::POLL);
    }
}

pub(in crate::flutter_test) fn stop(root: &Path) -> Result<()> {
    let root = root.canonicalize()?;
    let state = state_dir(&root);
    match fs::metadata(&state) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => {
            result?;
        }
    }
    let _startup = try_lock(&state.join(START))?.context("Compiler Daemon startup is active")?;
    let endpoint = Endpoint::new(&project_id(&root))?;
    let owner = state.join(OWNER);
    if let Some(_owned) = try_lock(&owner)? {
        return remove_stale(&endpoint);
    }
    let identity = Identity::new(&root)?;
    let stopped = connect(&endpoint, &identity, 0, Instant::now() + CONNECT)
        .and_then(|(peer, _)| shutdown(peer, 0, &state));
    match stopped {
        Ok(()) => Ok(()),
        Err(error) => {
            let _owner = try_lock(&owner)?.ok_or(error)?;
            remove_stale(&endpoint)
        }
    }
}

fn remove_stale(endpoint: &Endpoint) -> Result<()> {
    match endpoint.connect() {
        Ok(_) => bail!("Compiler Daemon endpoint has unconfirmed ownership"),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(endpoint.remove()?)
        }
        Err(error) => Err(error).context("confirming stale Compiler Daemon endpoint"),
    }
}

fn shutdown(mut peer: Channel, id: u64, state: &Path) -> Result<()> {
    let deadline = Instant::now() + SHUTDOWN;
    let check = || process::check(None);
    // Probe control independently of the compile queue, including on version mismatch.
    peer.send(id, Request::Health, deadline, check)?;
    ensure!(
        matches!(
            peer.client_receive(id, Some(deadline), check)?,
            Reply::Healthy { .. }
        ),
        "Compiler Daemon health check failed"
    );
    peer.send(id, Request::Shutdown, deadline, check)?;
    ensure!(
        matches!(
            peer.client_receive(id, Some(deadline), check)?,
            Reply::Stopping
        ),
        "Compiler Daemon refused shutdown"
    );
    let _owner = wait_lock(&state.join(OWNER), deadline)
        .context("Compiler Daemon shutdown could not be confirmed")?;
    Ok(())
}

fn try_lock(path: &Path) -> Result<Option<File>> {
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("locking {}", path.display()))
        }
    }
}

fn wait_lock(path: &Path, deadline: Instant) -> Result<File> {
    loop {
        process::check(Some(deadline))?;
        if let Some(lock) = try_lock(path)? {
            return Ok(lock);
        }
        std::thread::sleep(process::POLL);
    }
}

pub(in crate::flutter_test) fn entry() -> Result<()> {
    ensure!(
        option_env!("FLUX_DEV_FLUTTER_RUNNER") == Some("1"),
        "Compiler Daemon is not enabled in this build"
    );
    let root = std::env::current_dir()?.canonicalize()?;
    let guard = project_guard(&root, false)?;
    let owner = try_lock(&state_dir(&root).join(OWNER))?
        .context("another Compiler Daemon owns this project")?;
    let compilation_lock = CompilationLock::open(&root)?;
    let identity = Identity::new(&root)?;
    let endpoint = Endpoint::new(&identity.project)?;
    remove_stale(&endpoint)?;
    #[cfg(target_os = "linux")]
    let _subreaper = crate::flutter_test::cancellation::Subreaper::install()?;
    let mut listener = endpoint.listen()?;
    drop(guard);
    let state = Server {
        identity,
        root,
        owner: &owner,
        compilation_lock,
        activity: Mutex::new(Activity::new(Instant::now())),
        resident: Mutex::new(Resident::default()),
    };
    let served = std::thread::scope(|scope| -> Result<()> {
        let mut clients: Vec<std::thread::ScopedJoinHandle<'_, ()>> = Vec::new();
        while !state
            .activity
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .drain_if_idle(Instant::now())
        {
            if let Some(stream) = listener.accept()? {
                let state = &state;
                clients.retain(|client| !client.is_finished());
                if clients.len() < MAX_CONNECTIONS
                    && let Ok(client) = std::thread::Builder::new()
                        .name("flux-compiler-client".into())
                        .spawn_scoped(scope, move || {
                            let _ = state.client(Channel::new(stream));
                        })
                {
                    clients.push(client);
                }
            } else {
                std::thread::sleep(process::POLL);
            }
        }
        Ok(())
    });
    if let Some((frontend, _workspace)) = state
        .resident
        .into_inner()
        .unwrap_or_else(|poison| poison.into_inner())
        .frontend
    {
        let _ = frontend.finish(Some(Instant::now() + CONNECT));
    }
    drop(listener);
    let removed = endpoint.remove();
    served?;
    Ok(removed?)
}

struct Activity {
    active: usize,
    idle_since: Instant,
    draining: bool,
}

impl Activity {
    fn new(now: Instant) -> Self {
        Self {
            active: 0,
            idle_since: now,
            draining: false,
        }
    }

    fn drain_if_idle(&mut self, now: Instant) -> bool {
        self.draining |= self.active == 0 && now.duration_since(self.idle_since) >= IDLE;
        self.draining
    }

    fn retire(&mut self, now: Instant, compiled: bool) {
        self.active -= 1;
        if compiled {
            self.idle_since = now;
        }
    }
}

struct Work<'a> {
    activity: &'a Mutex<Activity>,
    guard: Option<File>,
    compiled: bool,
}

impl Drop for Work<'_> {
    fn drop(&mut self) {
        drop(self.guard.take());
        self.activity
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .retire(Instant::now(), self.compiled);
    }
}

#[derive(Default)]
struct Resident {
    base: Option<kernel_cache::Base>,
    frontend: Option<(compiler::Frontend, TempDir)>,
}

struct Server<'a> {
    identity: Identity,
    root: PathBuf,
    owner: &'a File,
    compilation_lock: CompilationLock,
    activity: Mutex<Activity>,
    resident: Mutex<Resident>,
}

#[derive(Debug)]
struct Interrupted;

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Compiler Daemon request cancelled")
    }
}

impl std::error::Error for Interrupted {}

#[derive(Debug)]
struct Infrastructure;

impl std::fmt::Display for Infrastructure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("resident frontend_server failed")
    }
}

impl std::error::Error for Infrastructure {}

#[derive(Debug)]
struct Draining;

impl std::fmt::Display for Draining {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Compiler Daemon stopped accepting work")
    }
}

impl std::error::Error for Draining {}

impl Server<'_> {
    fn client(&self, mut peer: Channel) -> Result<()> {
        let Frame {
            id,
            message: Request::Hello(hello),
        } = peer.receive::<Request<'static>>(Some(Instant::now() + CONNECT), || Ok(()))?
        else {
            bail!("Compiler Daemon handshake required");
        };
        ensure!(
            hello.project == self.identity.project,
            "incorrect Compiler Daemon project"
        );
        let draining = self
            .activity
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .draining;
        peer.send(
            id,
            Reply::Hello {
                identity: self.identity.clone(),
                draining,
            },
            Instant::now() + CONNECT,
            || Ok(()),
        )?;
        loop {
            let frame =
                peer.receive::<Request<'static>>(Some(Instant::now() + CONNECT), || Ok(()))?;
            ensure!(frame.id == id, "unexpected Compiler Daemon request ID");
            match frame.message {
                Request::Health => {
                    let draining = self
                        .activity
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .draining;
                    peer.reply(id, Reply::Healthy { draining })?;
                }
                Request::Shutdown => {
                    self.activity
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .draining = true;
                    return peer.reply(id, Reply::Stopping);
                }
                Request::Compile(selection) if hello == self.identity => {
                    let Some(mut work) = self.admit() else {
                        return peer.reply(id, Reply::Refused);
                    };
                    peer.reply(id, Reply::Queued)?;
                    let peer = Rc::new(RefCell::new(peer));
                    let reply = match self.compile(id, &peer, &selection, &mut work.compiled) {
                        Ok(()) => Reply::Retired,
                        Err(error) if error.is::<Interrupted>() => Reply::Retired,
                        Err(error) if error.is::<Infrastructure>() => Reply::Infrastructure,
                        Err(error) => match error.downcast::<compiler::Diagnostics>() {
                            Ok(diagnostics) => Reply::Diagnostic(diagnostics),
                            Err(error) => Reply::Failure(format!("{error:#}")),
                        },
                    };
                    drop(work);
                    return peer.borrow_mut().reply(id, reply);
                }
                _ => return peer.reply(id, Reply::Refused),
            }
        }
    }

    fn admit(&self) -> Option<Work<'_>> {
        let mut activity = self
            .activity
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if activity.draining || activity.active >= MAX_WORK {
            return None;
        }
        let guard = project_guard(&self.root, false).ok()?;
        activity.active += 1;
        Some(Work {
            activity: &self.activity,
            guard: Some(guard),
            compiled: false,
        })
    }

    fn compile(
        &self,
        id: u64,
        peer: &Rc<RefCell<Channel>>,
        selection: &Selection<'_>,
        compiled: &mut bool,
    ) -> Result<()> {
        // Check the same stream while queued, compiling and validating. A disconnect
        // is treated like cancellation, and cannot invalidate a different request.
        let check = {
            let peer = Rc::clone(peer);
            move || peer.borrow_mut().check_request(id)
        };
        let mut resident = loop {
            check()?;
            match self.resident.try_lock() {
                Ok(resident) => break resident,
                Err(TryMutexError::WouldBlock) => std::thread::sleep(process::POLL),
                Err(TryMutexError::Poisoned(_)) => return Err(Infrastructure.into()),
            }
        };
        let compilation =
            process::with_remote_check(check.clone(), || self.compilation_lock.acquire())?;
        let tmp = state_dir(&self.root).join("tmp");
        let work = tempfile::Builder::new()
            .prefix("daemon-result-")
            .tempdir_in(&tmp)?;
        let packages = kernel_cache::packages(&self.root);
        let Resident { base, frontend } = &mut *resident;
        let mut candidate = None;
        let mut mode = CompileMode::Disk;
        let mut attempted = false;
        let prepared = process::with_remote_check(check, || {
            kernel_cache::prepare(
                &self.root,
                selection,
                work.path(),
                base.as_ref().filter(|_| frontend.is_some()),
                true,
                |bootstrap, delta| {
                    attempted = true;
                    *compiled = true;
                    let mut current = frontend.take();
                    if delta.is_none() {
                        drop(current.take());
                    }
                    let (mut compiler, workspace) = match current {
                        Some(current) => current,
                        None => {
                            let workspace = tempfile::Builder::new()
                                .prefix("frontend-")
                                .tempdir_in(&tmp)?;
                            let compiler = compiler::Frontend::start(
                                &selection.sdk,
                                &self.root,
                                workspace.path(),
                                &packages,
                                &selection.defines,
                                Some([self.owner, compilation.0]),
                            )
                            .context(Infrastructure)?;
                            (compiler, workspace)
                        }
                    };
                    mode = if delta.is_some() {
                        CompileMode::Incremental
                    } else {
                        CompileMode::Full
                    };
                    let entry = compiler::entry_uri(bootstrap)?;
                    let mut compiled = compiler
                        .build(
                            &entry,
                            delta.map(|delta| (delta.changed, delta.dependencies)),
                            None,
                        )
                        .map_err(|error| {
                            if error.is::<compiler::Diagnostics>() || error.is::<Interrupted>() {
                                error
                            } else {
                                error.context(Infrastructure)
                            }
                        })?;
                    let output = work.path().join("test.dill");
                    fs::rename(&compiled.kernel, &output)?;
                    compiled.kernel = output;
                    candidate = Some((compiler, workspace));
                    Ok(compiled)
                },
            )
        });
        if attempted {
            *base = None;
        }
        let prepared = prepared?;
        peer.borrow_mut().reply(
            id,
            Reply::Built {
                path: prepared.kernel.path().to_path_buf(),
                cached: prepared.kernel.cached(),
                mode,
            },
        )?;
        let frame = peer
            .borrow_mut()
            .receive::<Request<'static>>(Some(Instant::now() + SHUTDOWN), || Ok(()))?;
        ensure!(frame.id == id, "unexpected kernel handoff ID");
        match frame.message {
            Request::Cancel => return Err(Interrupted.into()),
            Request::Accept => {}
            _ => bail!("kernel handoff was not acknowledged"),
        }
        if let Some((mut compiler, workspace)) = candidate.take()
            && let Some(new_base) = prepared.base
        {
            compiler.accept().context(Infrastructure)?;
            if kernel_cache::remember(&self.root, &new_base).is_ok() {
                *base = Some(new_base);
                *frontend = Some((compiler, workspace));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "daemon/qualification.rs"]
mod qualification;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_starter_leaves_an_admitted_peer_connected() {
        if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
            return;
        }
        const CHILD: &str = "FLUX_TEST_DAEMON_STARTER_REGRESSION_CHILD";
        if std::env::var_os(CHILD).is_some() {
            entry().unwrap();
            return;
        }
        use super::super::SdkArtifacts;
        use std::borrow::Cow;

        let project = tempfile::tempdir().unwrap();
        let root = project.path().canonicalize().unwrap();
        let state = state_dir(&root);
        fs::create_dir_all(&state).unwrap();
        let lock = CompilationLock::open(&root).unwrap();
        let _held = lock.acquire().unwrap();
        let identity = Identity::new(&root).unwrap();
        let endpoint = Endpoint::new(&identity.project).unwrap();
        let daemon = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::cancelled_starter_leaves_an_admitted_peer_connected"
                )
                .split_once("::")
                .unwrap()
                .1,
            ])
            .env(CHILD, "1")
            .current_dir(&root)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        #[cfg(windows)]
        let daemon = DaemonChild::from(daemon);
        let mut daemon = daemon;
        let result = (|| -> Result<()> {
            let id = 1;
            let mut peer = wait_for_daemon(&mut daemon, &endpoint, &identity, id)?;
            let sdk = SdkArtifacts {
                root: root.clone(),
                dart: PathBuf::new(),
                runtime: PathBuf::new(),
                snapshot: PathBuf::new(),
                patched: PathBuf::new(),
                tester: PathBuf::new(),
                icu: PathBuf::new(),
                versions: Default::default(),
                defines: Vec::new(),
            };
            let deadline = || Instant::now() + CONNECT;
            peer.send(
                id,
                Request::Compile(Box::new(Selection {
                    sdk: Cow::Borrowed(&sdk),
                    suites: Cow::Borrowed(&[]),
                    defines: Cow::Borrowed(&[]),
                    source: Cow::Borrowed(""),
                    call_sites: Cow::Borrowed(&[]),
                    refresh: false,
                    refresh_id: None,
                    verbose: false,
                })),
                deadline(),
                || Ok(()),
            )?;
            // Queued is the barrier: the peer was admitted while compilation is blocked.
            ensure!(
                matches!(
                    peer.client_receive(id, Some(deadline()), || Ok(()))?,
                    Reply::Queued
                ),
                "peer compilation was not admitted"
            );
            let health_id = 3;
            let (mut control, _) = connect(&endpoint, &identity, health_id, deadline())?;
            control.send(health_id, Request::Health, deadline(), || Ok(()))?;
            ensure!(
                matches!(
                    control.client_receive(health_id, Some(deadline()), || Ok(()))?,
                    Reply::Healthy { draining: false }
                ),
                "control did not respond while compilation was queued"
            );
            drop(control);
            let wait = process::with_remote_check(
                || bail!("starter cancelled"),
                || wait_for_daemon(&mut daemon, &endpoint, &identity, 2),
            );
            ensure!(
                wait.err()
                    .is_some_and(|error| error.to_string() == "starter cancelled"),
                "starter did not stop waiting"
            );
            peer.send(id, Request::Cancel, deadline(), || Ok(()))
                .context("starter cancellation disconnected its admitted peer")?;
            ensure!(
                matches!(
                    peer.client_receive(id, Some(deadline()), || Ok(()))?,
                    Reply::Retired
                ),
                "admitted peer could not retire normally"
            );
            let (control, _) = connect(&endpoint, &identity, health_id, deadline())?;
            shutdown(control, health_id, &state)
        })();
        if result.is_err() {
            let _ = daemon.kill();
        }
        daemon.wait().unwrap();
        result.unwrap();
    }

    #[test]
    fn idle_expiry_starts_at_readiness_or_after_the_last_queued_request_retires() {
        let start = Instant::now();
        let mut unused = Activity::new(start);
        assert!(!unused.drain_if_idle(start + Duration::from_secs(599)));
        assert!(unused.drain_if_idle(start + Duration::from_secs(600)));

        let mut queued = Activity::new(start);
        queued.active = 2;
        let delayed = start + Duration::from_secs(1200);
        queued.retire(delayed, true);
        assert!(!queued.drain_if_idle(delayed + Duration::from_secs(600)));
        let last = delayed + Duration::from_secs(700);
        queued.retire(last, true);
        assert!(!queued.drain_if_idle(last + Duration::from_secs(599)));
        assert!(queued.drain_if_idle(last + Duration::from_secs(600)));
    }

    #[test]
    fn a_queued_disk_hit_does_not_extend_idle_lifetime() {
        let ready = Instant::now();
        let mut activity = Activity::new(ready);
        activity.active = 1;
        activity.retire(ready + Duration::from_secs(590), false);
        assert!(activity.drain_if_idle(ready + Duration::from_secs(600)));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_oversized_frames_without_waiting_for_the_payload() {
        let (mut client, server) = std::os::unix::net::UnixStream::pair().unwrap();
        server.set_nonblocking(true).unwrap();
        client.write_all(&u32::MAX.to_be_bytes()).unwrap();
        let error = Channel::new(server)
            .poll::<Request<'static>>()
            .err()
            .expect("an oversized frame must be rejected without reading its body");
        assert!(
            error
                .to_string()
                .contains("invalid Compiler Daemon frame length")
        );
    }
}
