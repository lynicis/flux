use super::{DirectSdk, accept_sdk_connection, wait_runner_condition};
use std::fs::{self, File};
use std::io::Read;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

#[path = "release_races.rs"]
mod release_races;

fn clean(root: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_flux"))
        .arg("-C")
        .arg(root)
        .args(["clean", "--all"])
        .output()
        .unwrap()
}

fn resident(sdk: &DirectSdk) -> Command {
    let mut command = sdk.command();
    command.env_remove("CI").env("FAKE_SDK_MODE", "resident");
    command
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[cfg(windows)]
#[test]
fn daemon_does_not_keep_the_clients_stdout_pipe_open() {
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::ERROR_BROKEN_PIPE;
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;

    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let fixture = super::KERNEL_DEPENDENCY_FIXTURES.lock().unwrap();
    let sdk = DirectSdk::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let evidence = sdk.record.with_extension("evidence.json");
    let log = sdk.record.with_extension("stderr");
    let mut child = resident(&sdk)
        .env("FLUX_TEST_EVIDENCE", &evidence)
        .stdout(Stdio::piped())
        .stderr(File::create(&log).unwrap())
        .spawn()
        .unwrap();
    // Waiting for the client process must not depend on reaching EOF.
    let status = child.wait();
    let mut stdout = child.stdout.take().unwrap();
    let mut pipe_error = None;
    wait_runner_condition(|| {
        let mut available = 0;
        // SAFETY: the pipe handle is live, and only the available-byte output is requested.
        let open = unsafe {
            PeekNamedPipe(
                stdout.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        };
        pipe_error = if open == 0 {
            Some(io::Error::last_os_error())
        } else if available != 0 {
            io::copy(
                &mut stdout.by_ref().take(u64::from(available)),
                &mut io::sink(),
            )
            .err()
        } else {
            None
        };
        pipe_error.is_some()
    });
    let cleanup = clean(&sdk.root);
    let proof = File::open(evidence).map(serde_json::from_reader::<_, serde_json::Value>);
    let error_log =
        (!status.as_ref().is_ok_and(|status| status.success())).then(|| fs::read_to_string(log));
    drop(sdk);
    drop(fixture);
    assert!(cleanup.status.success(), "{cleanup:?}");
    assert!(
        status.as_ref().is_ok_and(|status| status.success()),
        "{status:?}: {error_log:?}"
    );
    let proof = proof.unwrap().unwrap();
    assert_eq!(proof["route"], "direct");
    assert_eq!(proof["compiler"], "daemon_full");
    assert_eq!(
        pipe_error.as_ref().and_then(io::Error::raw_os_error),
        Some(ERROR_BROKEN_PIPE as i32),
        "client stdout did not reach EOF before cleaning: {pipe_error:?}"
    );
}

#[test]
fn daemon_concurrent_startup_serializes_compilation_without_serializing_workers() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let _fixture = super::KERNEL_DEPENDENCY_FIXTURES.lock().unwrap();
    let sdk = DirectSdk::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let compiler = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let worker = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let barrier = compiler.local_addr().unwrap().to_string();
    let mut first = resident(&sdk)
        .env("FAKE_SDK_COMPILER_BARRIER", &barrier)
        .env(
            "FAKE_SDK_WORKER_ADDRESS",
            worker.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let peer_log = sdk.record.with_extension("peer-stderr");
    let second = resident(&sdk)
        .env("FAKE_SDK_COMPILER_BARRIER", &barrier)
        .stdout(Stdio::piped())
        .stderr(File::create(&peer_log).unwrap())
        .spawn()
        .unwrap();
    let (mut compiling, _) = accept_sdk_connection(&compiler, &mut first);
    compiling
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut entered = [0];
    compiling.read_exact(&mut entered).unwrap();
    assert_eq!(entered, *b"C");
    let clean_while_active = clean(&sdk.root);
    let intact = sdk.root.join(".dart_tool/package_config.json").is_file();
    let queued = wait_runner_condition(|| {
        fs::read_to_string(&peer_log).is_ok_and(|log| log.contains("Test Bundle"))
    });
    drop(compiling);
    let (mut running, _) = accept_sdk_connection(&worker, &mut first);
    running
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    running.read_exact(&mut entered).unwrap();
    assert_eq!(entered, *b"W");
    let mut second = second;
    let independent = wait_runner_condition(|| second.try_wait().unwrap().is_some());
    drop(running);
    drop(compiler);
    let first = first.wait_with_output().unwrap();
    let second = second.wait_with_output().unwrap();
    let idle_cleanup = clean(&sdk.root);
    assert!(
        queued && independent,
        "{}",
        fs::read_to_string(peer_log).unwrap()
    );
    assert!(
        first.status.success() && second.status.success(),
        "{first:?} {second:?}"
    );
    assert!(
        !clean_while_active.status.success() && intact,
        "{clean_while_active:?}"
    );
    assert!(idle_cleanup.status.success(), "{idle_cleanup:?}");
    assert!(sdk.root.join(".flux-test.lock").is_file());
    assert!(!sdk.root.join(".dart_tool").exists());
    let launches = sdk.launches();
    assert_eq!(
        launches.matches("suite-compiler\n").count(),
        1,
        "{launches}"
    );
    assert_eq!(launches.matches("suite-worker\n").count(), 2, "{launches}");
}

#[test]
fn daemon_stateless_refresh_retires_the_pre_refresh_resident_base() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let _fixture = super::KERNEL_DEPENDENCY_FIXTURES.lock().unwrap();
    let sdk = DirectSdk::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let dependency = sdk.root.join("test/helper.dart");
    let uri = url::Url::from_file_path(&dependency).unwrap();
    let run = |args: &[&str]| {
        resident(&sdk)
            .env("FAKE_SDK_DEPENDENCY", uri.as_str())
            .args(args)
            .output()
            .unwrap()
    };
    fs::write(&dependency, "first").unwrap();
    let seeded = run(&[]);
    let compilation = File::options()
        .read(true)
        .write(true)
        .open(sdk.root.join(".dart_tool/flux_test/compilation.lock"))
        .unwrap();
    let idle = compilation.try_lock();
    drop(compilation);
    if idle.is_err() {
        let _ = clean(&sdk.root);
    }
    assert!(
        idle.is_ok(),
        "idle daemon kept compilation locked: {idle:?}"
    );
    let bypass_hit = run(&["--no-daemon"]);
    fs::write(&dependency, "second").unwrap();
    let refresh = run(&["--no-cache", "--no-daemon"]);
    fs::write(&dependency, "third").unwrap();
    let after = run(&[]);
    let idle_cleanup = clean(&sdk.root);
    for output in [&seeded, &bypass_hit, &refresh, &after, &idle_cleanup] {
        assert!(output.status.success(), "{output:?}");
    }
    assert!(stderr(&seeded).contains("Compiler Daemon built"));
    assert!(stderr(&bypass_hit).contains("Flutter kernel cache hit"));
    assert!(stderr(&refresh).contains("(stateless)"));
    assert!(stderr(&after).contains("Compiler Daemon built"));
    let launches = sdk.launches();
    assert_eq!(
        launches.matches("suite-compiler\n").count(),
        3,
        "{launches}"
    );
    assert!(!launches.contains("suite-recompile"), "{launches}");
}

#[test]
fn daemon_version_replacement_drains_an_accepted_compilation() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let _fixture = super::KERNEL_DEPENDENCY_FIXTURES.lock().unwrap();
    let sdk = DirectSdk::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let next = sdk
        .record
        .with_file_name(format!("replacement-flux{}", std::env::consts::EXE_SUFFIX));
    fs::copy(env!("CARGO_BIN_EXE_flux"), &next).unwrap();
    use std::io::Write as _;
    File::options()
        .append(true)
        .open(&next)
        .unwrap()
        .write_all(b"distinct build identity")
        .unwrap();

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut first = resident(&sdk)
        .env(
            "FAKE_SDK_COMPILER_BARRIER",
            listener.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut compiling, _) = accept_sdk_connection(&listener, &mut first);
    compiling
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    compiling.read_exact(&mut [0]).unwrap();

    let peer_log = sdk.record.with_extension("replacement-stderr");
    let mut next = Command::new(next)
        .env("FLUTTER_ROOT", &sdk.sdk)
        .env("FAKE_SDK_RECORD", &sdk.record)
        .env_remove("CI")
        .env_remove("GITHUB_ACTIONS")
        .env_remove("GITLAB_CI")
        .env_remove("TF_BUILD")
        .arg("-C")
        .arg(&sdk.root)
        .args(["-v", "test", "--dart-define=REPLACEMENT=1"])
        .stdout(Stdio::piped())
        .stderr(File::create(&peer_log).unwrap())
        .spawn()
        .unwrap();
    let replacing = wait_runner_condition(|| {
        fs::read_to_string(&peer_log).is_ok_and(|log| log.contains("replacing Compiler Daemon"))
            || next.try_wait().unwrap().is_some()
    });
    let untouched = first.try_wait().unwrap().is_none()
        && sdk.launches().matches("suite-compiler\n").count() == 1;
    drop(compiling);
    let first = first.wait_with_output().unwrap();
    let next = next.wait_with_output().unwrap();
    let idle_cleanup = clean(&sdk.root);
    let log = fs::read_to_string(peer_log).unwrap();
    assert!(replacing && untouched, "{first:?} {next:?}\n{log}");
    assert!(
        first.status.success() && next.status.success(),
        "{first:?} {next:?}\n{log}"
    );
    assert!(
        log.contains("Compiler Daemon built") && !log.contains("recovering statelessly"),
        "{log}"
    );
    assert!(idle_cleanup.status.success(), "{idle_cleanup:?}");
    let launches = sdk.launches();
    assert_eq!(
        launches.matches("suite-compiler\n").count(),
        2,
        "{launches}"
    );
    assert_eq!(launches.matches("suite-worker\n").count(), 2, "{launches}");
}

#[cfg(unix)]
#[test]
fn daemon_cancels_only_the_active_request_and_keeps_queued_peer_running() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut first = resident(&sdk)
        .env(
            "FAKE_SDK_COMPILER_BARRIER",
            listener.local_addr().unwrap().to_string(),
        )
        .env("FAKE_SDK_BARRIER_ONCE", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut compiling, _) = accept_sdk_connection(&listener, &mut first);
    compiling
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    compiling.read_exact(&mut [0]).unwrap();
    let peer_log = sdk.record.with_extension("peer-stderr");
    let second = resident(&sdk)
        .stdout(Stdio::piped())
        .stderr(File::create(&peer_log).unwrap())
        .spawn()
        .unwrap();
    let queued = wait_runner_condition(|| {
        fs::read_to_string(&peer_log).is_ok_and(|log| log.contains("queued Flutter compilation"))
    });
    // SAFETY: this is the live Flux child that this test spawned.
    assert_eq!(
        unsafe { libc::kill(first.id() as libc::pid_t, libc::SIGINT) },
        0
    );
    let retired = compiling.read(&mut [0]);
    drop(compiling);
    let first = first.wait_with_output().unwrap();
    let second = second.wait_with_output().unwrap();
    let idle_cleanup = clean(&sdk.root);
    assert!(
        queued && matches!(retired, Ok(0)),
        "queued={queued}, retired={retired:?}, {first:?} {second:?}"
    );
    assert_eq!(first.status.code(), Some(130), "{first:?}");
    assert!(second.status.success(), "{second:?}");
    assert!(
        !stderr(&first).contains("recovering statelessly"),
        "{first:?}"
    );
    assert!(idle_cleanup.status.success(), "{idle_cleanup:?}");
    let launches = sdk.launches();
    assert_eq!(
        launches.matches("suite-compiler\n").count(),
        2,
        "{launches}"
    );
    assert_eq!(launches.matches("suite-worker\n").count(), 1, "{launches}");
}

#[test]
fn daemon_disconnected_queue_entry_does_not_compile_or_interrupt_its_peer() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut first = resident(&sdk)
        .env(
            "FAKE_SDK_COMPILER_BARRIER",
            listener.local_addr().unwrap().to_string(),
        )
        .env("FAKE_SDK_BARRIER_ONCE", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut compiling, _) = accept_sdk_connection(&listener, &mut first);
    compiling
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    compiling.read_exact(&mut [0]).unwrap();
    let peer_log = sdk.record.with_extension("peer-stderr");
    let mut queued = resident(&sdk)
        .arg("--dart-define=DISCONNECT=1")
        .stdout(Stdio::piped())
        .stderr(File::create(&peer_log).unwrap())
        .spawn()
        .unwrap();
    let admitted = wait_runner_condition(|| {
        fs::read_to_string(&peer_log).is_ok_and(|log| log.contains("queued Flutter compilation"))
    });
    queued.kill().unwrap();
    queued.wait().unwrap();
    drop(compiling);
    let first = first.wait_with_output().unwrap();
    let next = resident(&sdk)
        .arg("--dart-define=AFTER_DISCONNECT=1")
        .output()
        .unwrap();
    let idle_cleanup = clean(&sdk.root);
    assert!(
        admitted && first.status.success() && next.status.success(),
        "{first:?} {next:?}"
    );
    assert!(idle_cleanup.status.success(), "{idle_cleanup:?}");
    let launches = sdk.launches();
    assert_eq!(
        launches.matches("suite-compiler\n").count(),
        2,
        "{launches}"
    );
    assert_eq!(launches.matches("suite-worker\n").count(), 2, "{launches}");
}

#[test]
fn daemon_retires_a_failed_frontend_before_isolating_test_diagnostics() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    fs::write(sdk.root.join("test/a_broken_test.dart"), "void main() {}\n").unwrap();
    fs::write(sdk.root.join("test/helper.dart"), "void main() {}\n").unwrap();
    let result = resident(&sdk)
        .env("FAKE_SDK_MODE", "shared-helper-error")
        .arg("test")
        .output()
        .unwrap();
    let idle_cleanup = clean(&sdk.root);
    assert!(idle_cleanup.status.success(), "{idle_cleanup:?}");
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(
        stderr(&result).contains("fixture shared helper diagnostic"),
        "{result:?}"
    );
    assert!(
        !stderr(&result).contains("recovering statelessly"),
        "{result:?}"
    );
    assert!(
        String::from_utf8_lossy(&result.stdout)
            .contains("1 passed, 0 failed, 0 skipped; 1 suite error"),
        "{result:?}"
    );
}

#[test]
fn daemon_unconfirmed_owner_recovers_statelessly_but_clean_deletes_nothing() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let state = sdk.root.join(".dart_tool/flux_test");
    fs::create_dir_all(&state).unwrap();
    let owner = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(state.join("daemon-owner.lock"))
        .unwrap();
    owner.lock().unwrap();
    fs::create_dir(sdk.root.join("build")).unwrap();
    let result = resident(&sdk).output().unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(
        stderr(&result).contains("recovering statelessly"),
        "{result:?}"
    );
    fs::write(sdk.root.join("pubspec.lock"), "user lockfile").unwrap();
    let output = clean(&sdk.root);
    assert!(!output.status.success(), "{output:?}");
    assert!(stderr(&output).contains("nothing cleaned"), "{output:?}");
    for path in ["build", "pubspec.lock", ".dart_tool/package_config.json"] {
        assert!(sdk.root.join(path).exists(), "clean removed {path}");
    }
    drop(owner);
    let idle_cleanup = clean(&sdk.root);
    assert!(idle_cleanup.status.success(), "{idle_cleanup:?}");
}

#[test]
fn daemon_hands_off_private_output_when_dependencies_cannot_be_published() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let result = resident(&sdk)
        .env("FAKE_SDK_DEPENDENCY", "package:untracked/source.dart")
        .output()
        .unwrap();
    let published = sdk.root.join(".dart_tool/flux_test/index.json").exists();
    let cleanup = clean(&sdk.root);
    assert!(
        cleanup.status.success() && result.status.success(),
        "{cleanup:?} {result:?}"
    );
    assert!(
        stderr(&result).contains("Compiler Daemon built"),
        "{result:?}"
    );
    assert!(!published, "unvalidated kernel was published");
    assert_eq!(sdk.launches().matches("suite-worker\n").count(), 1);
}

#[test]
fn daemon_crash_gets_only_one_stateless_attempt_before_workers() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    for (mode, succeeds) in [("crash-once", true), ("crash-always", false)] {
        let sdk = DirectSdk::new();
        fs::write(sdk.root.join("crash-compiler"), "").unwrap();
        let (output, proof) = super::parity::evidence(
            resident(&sdk).env("FAKE_SDK_MODE", mode),
            &sdk.record.with_extension("recovery.json"),
        );
        assert_eq!(proof["route"], "direct");
        assert_eq!(proof["recoveries"], 1);
        if succeeds {
            assert_eq!(proof["compiler"], "stateless");
        } else {
            assert_eq!(proof["compiler"], serde_json::Value::Null);
        }
        assert_eq!(sdk.delegations(), 0);
        let idle_cleanup = clean(&sdk.root);
        assert!(idle_cleanup.status.success(), "{idle_cleanup:?}");
        assert_eq!(output.status.success(), succeeds, "{output:?}");
        assert_eq!(
            stderr(&output).matches("recovering statelessly").count(),
            1,
            "{output:?}"
        );
        let launches = sdk.launches();
        assert_eq!(
            launches.matches("suite-compiler\n").count(),
            2,
            "{launches}"
        );
        assert_eq!(
            launches.matches("suite-worker\n").count(),
            usize::from(succeeds),
            "{launches}"
        );
    }
}

#[cfg(unix)]
#[test]
fn daemon_lost_ipc_rechecks_a_refresh_published_for_this_request() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let _fixture = super::KERNEL_DEPENDENCY_FIXTURES.lock().unwrap();
    let sdk = DirectSdk::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let state = sdk.root.join(".dart_tool/flux_test");
    fs::create_dir_all(state.join("tmp")).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_flux"))
        .current_dir(&sdk.root)
        .arg("__flux_compiler_daemon_v1")
        .env("FAKE_SDK_MODE", "resident")
        .env("FAKE_SDK_RECORD", &sdk.record)
        .env(
            "FAKE_SDK_COMPILER_BARRIER",
            listener.local_addr().unwrap().to_string(),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut client = resident(&sdk)
        .arg("--no-cache")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut compiler, _) = accept_sdk_connection(&listener, &mut client);
    compiler
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    compiler.read_exact(&mut [0]).unwrap();
    // SAFETY: this is the waiting client process spawned by this test.
    assert_eq!(
        unsafe { libc::kill(client.id() as libc::pid_t, libc::SIGSTOP) },
        0
    );
    drop(compiler);
    let published = wait_runner_condition(|| state.join("index.json").is_file());
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    // SAFETY: resume the same owned process, after the compiler's publication.
    assert_eq!(
        unsafe { libc::kill(client.id() as libc::pid_t, libc::SIGCONT) },
        0
    );
    let result = client.wait_with_output().unwrap();
    let idle_cleanup = clean(&sdk.root);
    assert!(idle_cleanup.status.success(), "{idle_cleanup:?}");
    assert!(published && result.status.success(), "{result:?}");
    assert!(
        stderr(&result).contains("recovering statelessly"),
        "{result:?}"
    );
    let launches = sdk.launches();
    assert_eq!(
        launches.matches("suite-compiler\n").count(),
        1,
        "{launches}"
    );
    assert_eq!(launches.matches("suite-worker\n").count(), 1, "{launches}");
}

#[test]
fn daemon_lost_ipc_retires_the_request_and_recovers_once_statelessly() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let state = sdk.root.join(".dart_tool/flux_test");
    fs::create_dir_all(state.join("tmp")).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_flux"))
        .current_dir(&sdk.root)
        .arg("__flux_compiler_daemon_v1")
        .env("FAKE_SDK_MODE", "resident")
        .env("FAKE_SDK_RECORD", &sdk.record)
        .env(
            "FAKE_SDK_COMPILER_BARRIER",
            listener.local_addr().unwrap().to_string(),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut client = resident(&sdk)
        .env(
            "FAKE_SDK_COMPILER_BARRIER",
            listener.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut compiler, _) = accept_sdk_connection(&listener, &mut client);
    compiler
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    compiler.read_exact(&mut [0]).unwrap();
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    #[cfg(unix)]
    let orphan_excludes_recovery = {
        // The frontend is still at the barrier, after the daemon has died.
        let compilation = File::options()
            .read(true)
            .write(true)
            .open(state.join("compilation.lock"))
            .unwrap();
        matches!(compilation.try_lock(), Err(fs::TryLockError::WouldBlock))
    };
    drop(compiler);
    let (mut recovery, _) = accept_sdk_connection(&listener, &mut client);
    recovery
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut entered = [0];
    recovery.read_exact(&mut entered).unwrap();
    assert_eq!(entered, *b"C");
    drop(recovery);
    let result = client.wait_with_output().unwrap();
    let idle_cleanup = clean(&sdk.root);
    assert!(idle_cleanup.status.success(), "{idle_cleanup:?}");
    #[cfg(unix)]
    assert!(
        orphan_excludes_recovery,
        "the orphan released compilation ownership while still running"
    );
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        stderr(&result).matches("recovering statelessly").count(),
        1,
        "{result:?}"
    );
    let launches = sdk.launches();
    assert_eq!(
        launches.matches("suite-compiler\n").count(),
        2,
        "{launches}"
    );
    assert_eq!(launches.matches("suite-worker\n").count(), 1, "{launches}");
}
