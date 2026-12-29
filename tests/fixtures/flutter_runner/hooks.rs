#[cfg(unix)]
use super::wait_runner_condition;
use super::{
    DirectSdk, Execution, KERNEL_DEPENDENCY_FIXTURES, accept_runner_barrier, accept_sdk_connection,
    direct_live_command, direct_live_project,
};
use serde_json::json;
use std::{
    fs,
    io::Read,
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::MutexGuard,
    time::Duration,
};

fn hermetic_project() -> (MutexGuard<'static, ()>, DirectSdk) {
    // Unrelated edits in a shared ancestor would make compiler inputs uncertain.
    let fixture = KERNEL_DEPENDENCY_FIXTURES.lock().unwrap();
    let sdk = DirectSdk::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let dart = sdk.sdk.join("bin/cache/dart-sdk/bin");
    let suffix = std::env::consts::EXE_SUFFIX;
    fs::copy(
        dart.join(format!("dartaotruntime{suffix}")),
        dart.join(format!("dart{suffix}")),
    )
    .unwrap();
    fs::create_dir(sdk.root.join("hook")).unwrap();
    fs::write(sdk.root.join("hook/build.dart"), "void main() {}").unwrap();
    fs::write(sdk.root.join("hook/link.dart"), "void main() {}").unwrap();
    fs::create_dir(sdk.root.join("src")).unwrap();
    let workspace = sdk.root.parent().unwrap();
    fs::write(workspace.join("imported path.dart"), "import1").unwrap();
    fs::write(workspace.join("external input"), "first").unwrap();
    // The fixture hook emits data assets; expose the experimental feature.
    let version = sdk.sdk.join("bin/cache/flutter.version.json");
    let mut identity: serde_json::Value =
        serde_json::from_slice(&fs::read(&version).unwrap()).unwrap();
    identity["channel"] = json!("master");
    fs::write(&version, identity.to_string()).unwrap();
    let pubspec = sdk.root.join("pubspec.yaml");
    fs::write(
        &pubspec,
        fs::read_to_string(&pubspec).unwrap().replace(
            "flutter: {}",
            "flutter:\n  config:\n    enable-dart-data-assets: true",
        ),
    )
    .unwrap();
    (fixture, sdk)
}

#[test]
fn direct_hooks_validate_inputs_and_outputs_independently_of_assembly() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let capture = sdk.root.join(".dart_tool/capture");
    let key = "packages/example/generated.txt";
    let invoke = |args: &[&str]| {
        sdk.command()
            .args(args)
            .env("FAKE_SDK_BUNDLE_CAPTURE", &capture)
            .output()
            .unwrap()
    };
    let run = |args: &[&str], expected: &str| {
        let output = invoke(args);
        assert!(output.status.success(), "{output:?}");
        let bundle = PathBuf::from(fs::read_to_string(&capture).unwrap());
        assert_eq!(fs::read_to_string(bundle.join(key)).unwrap(), expected);
        (bundle, output)
    };
    let entries = || {
        fs::read_to_string(sdk.root.join(".dart_tool/hook-entries"))
            .unwrap()
            .lines()
            .count()
    };

    let (bundle, first) = run(&[], "first:import1:base");
    assert_eq!(entries(), 1);
    fs::remove_file(bundle.join(key)).unwrap();
    let (_, repaired) = run(&[], "first:import1:base");
    assert_eq!(
        entries(),
        1,
        "asset assembly repair replayed a valid hook: {first:?}\n{repaired:?}"
    );

    let imported = sdk.root.parent().unwrap().join("imported path.dart");
    let stamp = fs::metadata(&imported).unwrap().modified().unwrap();
    fs::write(&imported, "import2").unwrap();
    fs::File::options()
        .write(true)
        .open(&imported)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    run(&[], "first:import2:base");
    assert_eq!(
        entries(),
        2,
        "transitive Dart source digest did not invalidate the hook"
    );

    fs::write(sdk.root.join("src/new.c"), "// new native source").unwrap();
    run(&[], "first:import2:new C");
    assert_eq!(entries(), 3, "new hook package sources were not discovered");

    fs::write(sdk.root.parent().unwrap().join("external input"), "second").unwrap();
    run(&[], "second:import2:new C");
    assert_eq!(entries(), 4, "declared external input was ignored");

    // Delete the hook-produced bytes, leaving both manifests and the assembled bundle intact.
    let output = find_generated_data(&sdk.root.join(".dart_tool/flux_test/bundles/hooks")).unwrap();
    fs::remove_file(output).unwrap();
    run(&[], "second:import2:new C");
    assert_eq!(entries(), 5, "missing hook data was not repaired");
    run(&["--no-cache"], "second:import2:new C");
    assert_eq!(entries(), 6, "--no-cache reused a hook result");

    let mode = sdk.root.join(".dart_tool/hook-mode");
    fs::write(&mode, "fail").unwrap();
    let failed = invoke(&["--no-cache"]);
    assert!(!failed.status.success(), "{failed:?}");
    assert!(String::from_utf8_lossy(&failed.stderr).contains("fixture hook failed"));
    assert_eq!(entries(), 7, "failed hooks are not retried");
    fs::remove_file(mode).unwrap();
    run(&[], "second:import2:new C");
    assert_eq!(
        entries(),
        7,
        "a failed refresh displaced the previous hook generation"
    );
}

#[test]
fn direct_hooks_request_only_asset_types_enabled_for_the_sdk() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let version = sdk.sdk.join("bin/cache/flutter.version.json");
    let mut identity: serde_json::Value =
        serde_json::from_slice(&fs::read(&version).unwrap()).unwrap();
    identity["channel"] = json!("stable");
    fs::write(&version, identity.to_string()).unwrap();
    let controls = sdk.root.join(".dart_tool");
    let wire = controls.join("hook-wire");
    // The default fixture hook emits a data asset, which stable channels do not request.
    fs::write(
        controls.join("hook-output"),
        r#"{"timestamp":"2026-01-01 00:00:00.000","status":"success","assets":[]}"#,
    )
    .unwrap();
    let run = |setting| {
        hook_command(&sdk, &controls.join("capture"))
            .env("FLUTTER_NATIVE_ASSETS", setting)
            .env("FLUTTER_DART_DATA_ASSETS", "true")
            .output()
            .unwrap()
    };
    let code_only = run("true");
    assert!(code_only.status.success(), "{code_only:?}");
    let config: serde_json::Value = serde_json::from_slice(&fs::read(&wire).unwrap()).unwrap();
    assert_eq!(
        config["config"]["build_asset_types"],
        json!(["code_assets/code"])
    );
    fs::remove_file(&wire).unwrap();
    let disabled = run("false");
    assert!(!disabled.status.success(), "{disabled:?}");
    assert!(
        String::from_utf8_lossy(&disabled.stderr).contains("no build hook asset types are enabled"),
        "{disabled:?}"
    );
    assert!(!wire.exists(), "disabled hooks were launched");
}

#[test]
fn direct_hooks_reject_outputs_of_disabled_asset_types() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    // Stable channels do not request data assets even when the feature flag is on.
    let version = sdk.sdk.join("bin/cache/flutter.version.json");
    let mut identity: serde_json::Value =
        serde_json::from_slice(&fs::read(&version).unwrap()).unwrap();
    identity["channel"] = json!("stable");
    fs::write(&version, identity.to_string()).unwrap();
    let entries = sdk.root.join(".dart_tool/hook-entries");
    let rejected = hook_command(&sdk, &sdk.root.join(".dart_tool/capture"))
        .env("FLUTTER_DART_DATA_ASSETS", "true")
        .output()
        .unwrap();
    assert!(!rejected.status.success(), "{rejected:?}");
    assert!(
        String::from_utf8_lossy(&rejected.stderr).contains("dart data assets"),
        "{rejected:?}"
    );
    assert_eq!(fs::read(&entries).unwrap(), b"build\n");
}

#[test]
fn direct_hooks_do_not_publish_new_external_inputs_changed_after_reading() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let capture = sdk.root.join(".dart_tool/bundle-capture");
    let external = sdk.root.parent().unwrap().join("external input");
    let modified = fs::metadata(&external).unwrap().modified().unwrap();
    let listener = barrier();
    let mode = sdk.root.join(".dart_tool/hook-mode");
    fs::write(&mode, "pause-after-read").unwrap();
    fs::write(
        sdk.root.join(".dart_tool/hook-barrier"),
        listener.local_addr().unwrap().to_string(),
    )
    .unwrap();
    let child = hook_command(&sdk, &capture)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let socket = accept_runner_barrier(&listener).expect("hook did not read its input");
    read_barrier(&socket, b'H');
    fs::write(&external, "fresh").unwrap();
    fs::File::options()
        .write(true)
        .open(&external)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    fs::remove_file(mode).unwrap();
    drop(socket);
    let first = child.wait_with_output().unwrap();
    assert!(first.status.success(), "{first:?}");
    assert_eq!(captured_hook_data(&capture), "first:import1:base");
    let next = hook_command(&sdk, &capture).output().unwrap();
    assert!(next.status.success(), "{next:?}");
    assert_eq!(captured_hook_data(&capture), "fresh:import1:base");
}

#[test]
fn direct_hooks_do_not_cache_a_deleted_compiler_input() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let imported = sdk.root.parent().unwrap().join("imported path.dart");
    let capture = sdk.root.join(".dart_tool/bundle-capture");
    change_compiler_input(&sdk, &capture, || fs::remove_file(imported).unwrap());

    let next = hook_command(&sdk, &capture).output().unwrap();
    assert_eq!(next.status.code(), Some(1), "{next:?}");
    assert!(
        String::from_utf8_lossy(&next.stderr).contains("fixture Dart import could not be read")
    );
}

#[test]
fn direct_hooks_do_not_cache_a_replaced_compiler_input_with_old_mtime() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let imported = sdk.root.parent().unwrap().join("imported path.dart");
    let replacement = imported.with_extension("replacement");
    fs::write(&replacement, "import2").unwrap();
    fs::File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_modified(fs::metadata(&imported).unwrap().modified().unwrap())
        .unwrap();

    let capture = sdk.root.join(".dart_tool/bundle-capture");
    change_compiler_input(&sdk, &capture, || {
        fs::rename(replacement, imported).unwrap();
    });

    let next = hook_command(&sdk, &capture).output().unwrap();
    assert!(next.status.success(), "{next:?}");
    assert_eq!(
        captured_hook_data(&capture),
        "first:import2:base",
        "{next:?}"
    );
}

fn change_compiler_input(sdk: &DirectSdk, capture: &Path, change: impl FnOnce()) {
    let listener = barrier();
    let control = sdk.root.join(".dart_tool/hook-compile-barrier");
    fs::write(&control, listener.local_addr().unwrap().to_string()).unwrap();
    let child = hook_command(sdk, capture)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let socket = accept_runner_barrier(&listener).expect("hook compiler did not start");
    read_barrier(&socket, b'K');
    change();
    fs::remove_file(control).unwrap();
    drop(socket);
    let initial = child.wait_with_output().unwrap();
    assert!(initial.status.success(), "{initial:?}");
    assert_eq!(captured_hook_data(capture), "first:import1:base");
}

#[cfg(unix)]
#[test]
fn direct_hooks_rebuild_when_an_unreadable_dependency_is_no_longer_used() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    for args in [&[][..], &["--no-cache"][..]] {
        let (_fixture, sdk) = hermetic_project();
        let capture = sdk.root.join(".dart_tool/bundle-capture");
        let prior = hook_command(&sdk, &capture).output().unwrap();
        assert!(prior.status.success(), "{prior:?}");
        assert_eq!(captured_hook_data(&capture), "first:import1:base");

        let external = sdk.root.parent().unwrap().join("external input");
        fs::remove_file(&external).unwrap();
        std::os::unix::fs::symlink(external.file_name().unwrap(), &external).unwrap();
        fs::write(sdk.root.join(".dart_tool/hook-mode"), "ignore-external").unwrap();
        let rebuild = hook_command(&sdk, &capture).args(args).output().unwrap();
        assert!(rebuild.status.success(), "{rebuild:?}");
        assert_eq!(captured_hook_data(&capture), "not used:import1:base");

        let cached = hook_command(&sdk, &capture).output().unwrap();
        assert!(cached.status.success(), "{cached:?}");
        assert_eq!(
            fs::read(sdk.root.join(".dart_tool/hook-entries")).unwrap(),
            b"build\nbuild\n",
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn direct_hooks_cache_defines_from_the_same_pubspec_snapshot() {
    use std::os::unix::fs::PermissionsExt as _;
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let tool = sdk.root.join(".dart_tool");
    let xcrun_dir = sdk.root.parent().unwrap().join("toolchain");
    fs::create_dir(&xcrun_dir).unwrap();
    let xcrun = xcrun_dir.join("xcrun");
    fs::write(&xcrun, "#!/bin/sh\nif [ -f .dart_tool/next-pubspec ]; then /bin/mv .dart_tool/next-pubspec pubspec.yaml; fi\n").unwrap();
    fs::set_permissions(&xcrun, fs::Permissions::from_mode(0o755)).unwrap();
    let capture = tool.join("bundle-capture");
    let command = || {
        let mut command = hook_command(&sdk, &capture);
        command.env("PATH", &xcrun_dir);
        command
    };

    let pubspec = sdk.root.join("pubspec.yaml");
    let original = fs::read_to_string(&pubspec).unwrap();
    let spec = |value| {
        format!("{original}\nhooks:\n  user_defines:\n    example:\n      marker: {value}\n")
    };
    fs::write(&pubspec, spec("old-define")).unwrap();
    let warm = command().output().unwrap();
    assert!(warm.status.success(), "{warm:?}");
    assert_eq!(
        captured_hook_data(&capture),
        "first:import1:base:old-define"
    );

    fs::write(tool.join("next-pubspec"), spec("new-define")).unwrap();
    let raced = command().output().unwrap();
    assert!(raced.status.success(), "{raced:?}");
    assert_eq!(fs::read_to_string(&pubspec).unwrap(), spec("new-define"));

    let next = command().output().unwrap();
    assert!(next.status.success(), "{next:?}");
    assert_eq!(
        captured_hook_data(&capture),
        "first:import1:base:new-define"
    );
}

fn captured_hook_data(capture: &Path) -> String {
    let bundle = PathBuf::from(fs::read_to_string(capture).unwrap());
    fs::read_to_string(bundle.join("packages/example/generated.txt")).unwrap()
}

fn hook_command(sdk: &DirectSdk, capture: &Path) -> Command {
    let mut command = sdk.command();
    command.env("FAKE_SDK_BUNDLE_CAPTURE", capture);
    command
}

#[test]
fn direct_hooks_and_shaders_share_the_bundle_only_after_shader_admission() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    sdk.shader_compiler();
    let pubspec = sdk.root.join("pubspec.yaml");
    let manifest = fs::read_to_string(&pubspec)
        .unwrap()
        .replace("flutter:\n", "flutter:\n  shaders: [color.frag]\n");
    fs::write(pubspec, manifest).unwrap();
    fs::write(sdk.root.join("color.frag"), "valid project shader").unwrap();
    let capture = sdk.root.join(".dart_tool/bundle-capture");
    let entries = sdk.root.join(".dart_tool/hook-entries");

    let rejected = hook_command(&sdk, &capture)
        .env("FAKE_SHADER_MODE", "reject-iplr")
        .output()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(7), "{rejected:?}");
    assert!(!entries.exists());
    let launches = sdk.launches();
    assert!(launches.contains("shader-probe") && !launches.contains("suite-worker"));

    for _ in 0..2 {
        let success = hook_command(&sdk, &capture).output().unwrap();
        assert!(success.status.success(), "{success:?}");
        let bundle = PathBuf::from(fs::read_to_string(&capture).unwrap());
        assert_eq!(
            fs::read(bundle.join("color.frag")).unwrap(),
            b"\x08\0\0\0IPLRsksl valid project shader"
        );
        assert_eq!(captured_hook_data(&capture), "first:import1:base");
    }
    assert_eq!(fs::read(&entries).unwrap(), b"build\n");
    assert_eq!(sdk.launches().matches("shader-sksl\n").count(), 1);
}

#[test]
fn direct_native_rejects_incompatible_tester_abi_before_hooks() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let arch = if cfg!(target_arch = "x86_64") {
        "arm64"
    } else {
        "x64"
    };
    let abi = format!("{}_{arch}", std::env::consts::OS);
    let toolchain = fixture_native_library(&sdk);
    let controls = sdk.root.join(".dart_tool");
    let output = hook_command(&sdk, &controls.join("bundle-capture"))
        .env("PATH", toolchain)
        .env("FAKE_SDK_PROBE_ABI", &abi)
        .output()
        .unwrap();

    assert!(
        !controls.join("hook-entries").exists(),
        "an incompatible tester must not start a project hook: {output:?}"
    );
    assert_eq!(output.status.code(), Some(7), "{output:?}");
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(
        diagnostic.contains("using flutter test") && diagnostic.contains(&abi),
        "{diagnostic}"
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .collect::<Vec<_>>(),
        ["test", "--no-pub", "test/widget_test.dart"]
    );
    assert_eq!(sdk.launches(), "probe-compiler\nprobe-worker\n");
}

#[test]
fn direct_native_manifest_preserves_loader_modes() {
    use serde_json::json;
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let controls = sdk.root.join(".dart_tool");
    let system = if cfg!(windows) {
        "sqlite3.dll"
    } else {
        "libsqlite3.so"
    };
    let assets = [
        (
            "system",
            json!({"type":"dynamic_loading_system", "uri":system}),
        ),
        ("process", json!({"type":"dynamic_loading_process"})),
        ("executable", json!({"type":"dynamic_loading_executable"})),
    ]
    .map(|(id, link_mode)| {
        json!({
            "type": "code_assets/code",
            "encoding": {"id":format!("package:example/{id}"), "link_mode":link_mode},
        })
    });
    fs::write(
        controls.join("hook-output"),
        json!({"timestamp":"2026-01-01 00:00:00.000","status":"success","assets":assets})
            .to_string(),
    )
    .unwrap();

    let capture = controls.join("bundle-capture");
    let output = hook_command(&sdk, &capture).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let bundle = PathBuf::from(fs::read_to_string(capture).unwrap());
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(bundle.join("NativeAssetsManifest.json")).unwrap())
            .unwrap();
    let abi = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    let target = format!("{}_{abi}", std::env::consts::OS);
    assert_eq!(
        manifest,
        json!({"format-version":[1,0,0],"native-assets":{(target):{
            "package:example/system": ["system", system],
            "package:example/process": ["process"],
            "package:example/executable": ["executable"],
        }}})
    );
}

#[test]
fn direct_native_repairs_installed_library_without_replaying_hooks() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let toolchain = fixture_native_library(&sdk);
    let controls = sdk.root.join(".dart_tool");
    let capture = controls.join("bundle-capture");
    let worker_path = controls.join("worker-path");
    let run = || {
        let output = hook_command(&sdk, &capture)
            .env("PATH", &toolchain)
            .env("FAKE_SDK_PATH_CAPTURE", &worker_path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let manifest =
            PathBuf::from(fs::read_to_string(&capture).unwrap()).join("NativeAssetsManifest.json");
        let installed = installed_library(&manifest);
        assert!(installed.is_absolute());
        assert_eq!(fs::read(&installed).unwrap(), b"fixture library bytes");
        if cfg!(windows) {
            let path = fs::read_to_string(&worker_path).unwrap();
            assert_eq!(
                std::env::split_paths(&path).collect::<Vec<_>>(),
                [installed.parent().unwrap().to_owned(), toolchain.clone()],
            );
        } else {
            assert_eq!(
                fs::read_to_string(&worker_path).unwrap(),
                toolchain.to_str().unwrap()
            );
        }
        (manifest, installed)
    };
    let (manifest, first) = run();
    fs::remove_file(manifest).unwrap();
    let (_, repaired_bundle) = run();
    assert_eq!(
        first, repaired_bundle,
        "assembly repair replaced a valid installation"
    );

    let installed_manifest = first
        .ancestors()
        .nth(2)
        .unwrap()
        .join("NativeAssetsManifest.json");
    fs::write(installed_manifest, "{}").unwrap();
    let (manifest, repaired_manifest) = run();
    assert_ne!(
        first, repaired_manifest,
        "installer accepted its corrupt manifest"
    );

    fs::remove_file(&repaired_manifest).unwrap();
    assert!(manifest.is_file());
    let (_, repaired_installation) = run();
    assert_ne!(
        repaired_manifest, repaired_installation,
        "installation repair overwrote an old generation"
    );
    assert_eq!(fs::read(controls.join("hook-entries")).unwrap(), b"build\n");
}

#[test]
fn direct_native_keeps_old_library_until_worker_exit() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let toolchain = fixture_native_library(&sdk);
    let controls = sdk.root.join(".dart_tool");
    let capture = controls.join("bundle-capture");
    let command = || {
        let mut command = hook_command(&sdk, &capture);
        command.env("PATH", &toolchain);
        command
    };
    let listener = barrier();
    let reader = command()
        .env(
            "FAKE_SDK_BUNDLE_READER",
            listener.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let Some(socket) = accept_runner_barrier(&listener) else {
        panic!(
            "worker did not receive a native bundle: {:?}",
            reader.wait_with_output().unwrap()
        );
    };
    read_barrier(&socket, b'R');
    let manifest =
        || PathBuf::from(fs::read_to_string(&capture).unwrap()).join("NativeAssetsManifest.json");
    let prior_bundle = manifest();
    let prior = installed_library(&prior_bundle);

    super::assert_clean_refuses(&sdk.root);
    let refresh = command().arg("--no-cache").output().unwrap();
    assert!(refresh.status.success(), "{refresh:?}");
    let next = installed_library(&manifest());
    assert_ne!(next, prior);
    assert_eq!(fs::read(&prior).unwrap(), b"fixture library bytes");
    assert_eq!(installed_library(&prior_bundle), prior);

    drop(socket);
    let output = reader.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(!prior.exists());
    assert!(!prior_bundle.exists());
    assert_eq!(fs::read(&next).unwrap(), b"fixture library bytes");
}

#[cfg(target_os = "macos")]
#[test]
fn direct_native_installs_with_command_line_tools_without_a_platform_bundle() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let toolchain = fixture_native_library(&sdk);
    let controls = sdk.root.join(".dart_tool");
    let capture = controls.join("bundle-capture");
    fs::write(controls.join("clt-only"), "").unwrap();
    let run = || {
        let output = hook_command(&sdk, &capture)
            .env("PATH", &toolchain)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let bundle = PathBuf::from(fs::read_to_string(&capture).unwrap());
        installed_library(&bundle.join("NativeAssetsManifest.json"))
    };

    let first = run();
    assert_eq!(fs::read(&first).unwrap(), b"fixture library bytes");
    assert_eq!(run(), first, "a CLT-only installation should be reusable");
    assert_eq!(fs::read(controls.join("hook-entries")).unwrap(), b"build\n");
}

#[cfg(target_os = "macos")]
#[test]
fn direct_native_tracks_signing_tools_without_replaying_hooks() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let toolchain = fixture_native_library(&sdk);
    let controls = sdk.root.join(".dart_tool");
    let capture = controls.join("bundle-capture");
    let command = || {
        let mut command = hook_command(&sdk, &capture);
        command.env("PATH", &toolchain);
        command
    };
    let manifest =
        || PathBuf::from(fs::read_to_string(&capture).unwrap()).join("NativeAssetsManifest.json");
    let initial = command().output().unwrap();
    assert!(initial.status.success(), "{initial:?}");
    let prior = installed_library(&manifest());
    let signing_tool = toolchain.join("codesign");
    fs::write(&signing_tool, "new sign").unwrap(); // Same length, selected path unchanged.

    fs::write(controls.join("reject-codesign"), "").unwrap();
    let failed = command().output().unwrap();
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    let diagnostic = String::from_utf8_lossy(&failed.stderr);
    assert!(diagnostic.contains("fixture signing failure"), "{failed:?}");
    assert!(!diagnostic.contains("using flutter test"), "{failed:?}");
    assert_eq!(installed_library(&manifest()), prior);
    assert_eq!(fs::read(&prior).unwrap(), b"fixture library bytes");

    fs::remove_file(controls.join("reject-codesign")).unwrap();
    let success = command().output().unwrap();
    assert!(success.status.success(), "{success:?}");
    let next = installed_library(&manifest());
    assert_ne!(next, prior);
    assert_eq!(fs::read(controls.join("hook-entries")).unwrap(), b"build\n");
}

fn fixture_native_library(sdk: &DirectSdk) -> PathBuf {
    let workspace = sdk.root.parent().unwrap();
    let source = workspace.join(if cfg!(windows) {
        "test.dll"
    } else {
        "libtest.so"
    });
    fs::write(&source, b"fixture library bytes").unwrap();
    let controls = sdk.root.join(".dart_tool");
    fs::write(
        controls.join("hook-output"),
        serde_json::json!({
            "timestamp":"2026-01-01 00:00:00.000",
            "status":"success",
            "assets":[{"type":"code_assets/code","encoding":{
                "id":"package:example/library",
                "link_mode":{"type":"dynamic_loading_bundle"},
                "file":source,
            }}],
            "dependencies":[source],
        })
        .to_string(),
    )
    .unwrap();
    let toolchain = workspace.join("installer-tools");
    fs::create_dir(&toolchain).unwrap();
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let xcrun = toolchain.join("xcrun");
        fs::write(
            &xcrun,
            r#"#!/bin/sh
case "$1" in
  --find) test -f "${0%/*}/$2" && printf '%s/%s\n' "${0%/*}" "$2" ;;
  --show-sdk-path) printf '%s/sdk\n' "${0%/*}" ;;
  --show-sdk-platform-path)
    if test -f .dart_tool/clt-only; then
      printf "xcrun: error: unable to lookup item 'PlatformPath' from command line tools installation\n" >&2
      exit 1
    fi
    printf '%s/sdk\n' "${0%/*}" ;;
  lipo) test "$2" = -create && test "$3" = -output && /bin/cp "$5" "$4" ;;
  otool) test "$2" = -D && printf '%s:\n@rpath/libtest.so\n' "$3" ;;
  install_name_tool) test "$2" = -id && test "$4" = -change && test "$6" = "$3" ;;
  codesign)
    if test -f .dart_tool/reject-codesign; then printf 'fixture signing failure\n' >&2; exit 1; fi
    test "$2 $3 $4 $5" = '--force --sign - --timestamp=none' ;;
  *) exit 1 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(xcrun, fs::Permissions::from_mode(0o755)).unwrap();
        for name in ["lipo", "otool", "install_name_tool", "codesign"] {
            fs::write(toolchain.join(name), name).unwrap();
        }
        fs::create_dir(toolchain.join("sdk")).unwrap();
    }
    toolchain
}

fn installed_library(manifest: &Path) -> PathBuf {
    let json: serde_json::Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    let targets = json["native-assets"].as_object().unwrap();
    assert_eq!(targets.len(), 1);
    let record = &targets.values().next().unwrap()["package:example/library"];
    assert_eq!(record[0], "absolute");
    PathBuf::from(record[1].as_str().unwrap())
}

#[cfg(target_os = "macos")]
#[test]
fn direct_hooks_close_fallback_only_on_launch() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let entries = sdk.root.join(".dart_tool/hook-entries");
    fs::write(
        sdk.root.join(".dart_tool/hook-output"),
        r#"{"timestamp":"2026-01-01 00:00:00.000","status":"success","assets":[{"type":"code_assets/code","encoding":{"id":"package:example/library","link_mode":{"type":"dynamic_loading_bundle"},"file":"$DATA"}}]}"#,
    )
    .unwrap();

    let late = sdk.command().output().unwrap();
    assert_eq!(late.status.code(), Some(1), "{late:?}");
    let diagnostic = String::from_utf8_lossy(&late.stderr);
    assert!(diagnostic.contains("explicit"), "{late:?}");
    assert!(diagnostic.contains("flux test --flutter"), "{late:?}");
    assert!(!diagnostic.contains("using flutter test"), "{late:?}");
    assert_eq!(fs::read(&entries).unwrap(), b"build\n");

    // Raw code can be validated and cached even when installation is unsupported.
    let early = sdk.command().output().unwrap();
    assert_eq!(early.status.code(), Some(7), "{early:?}");
    assert!(String::from_utf8_lossy(&early.stderr).contains("using flutter test"));
    assert_eq!(
        String::from_utf8_lossy(&early.stdout)
            .lines()
            .collect::<Vec<_>>(),
        ["test", "--no-pub", "test/widget_test.dart"]
    );
    assert_eq!(
        fs::read(&entries).unwrap(),
        b"build\n",
        "cache hit relaunched a build hook"
    );
    assert!(!sdk.launches().contains("suite-worker"));
}

#[test]
fn direct_hooks_close_fallback_before_cancelling_daemon_compile() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let hook = barrier();
    let compiler = barrier();
    let tool = sdk.root.join(".dart_tool");
    fs::write(tool.join("hook-mode"), "hold").unwrap();
    fs::write(
        tool.join("hook-output"),
        r#"{"timestamp":"2026-01-01 00:00:00.000","status":"success","assets":[{"type":"code_assets/code","encoding":{"id":"package:example/library","link_mode":{"type":"static"},"file":"$DATA"}}]}"#,
    )
    .unwrap();
    fs::write(
        tool.join("hook-barrier"),
        hook.local_addr().unwrap().to_string(),
    )
    .unwrap();
    let proof_path = sdk.record.with_extension("late.json");
    let child = sdk
        .command()
        .env("FLUX_TEST_EVIDENCE", &proof_path)
        .env_remove("CI")
        .env(
            "FAKE_SDK_COMPILER_BARRIER",
            compiler.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let running_hook = accept_runner_barrier(&hook).expect("build hook did not start");
    read_barrier(&running_hook, b'H');
    let compiling = accept_runner_barrier(&compiler).expect("daemon compile did not start");
    read_barrier(&compiling, b'C');
    // The client may be cancelled before it reads the daemon's queued reply.
    let daemon_owner = fs::File::options()
        .read(true)
        .write(true)
        .open(tool.join("flux_test/daemon-owner.lock"))
        .map(|owner| owner.try_lock());
    // Static app assets are discovered only after this hook has launched.
    drop(running_hook);
    let drained = reaped(&compiling);
    drop(compiling);
    let result = child.wait_with_output().unwrap();
    let entries = fs::read(tool.join("hook-entries")).unwrap();
    let launches = sdk.launches();
    let cleanup = Command::new(env!("CARGO_BIN_EXE_flux"))
        .arg("-C")
        .arg(&sdk.root)
        .arg("clean")
        .output()
        .unwrap();
    let diagnostic = String::from_utf8_lossy(&result.stderr);
    assert!(
        drained && cleanup.status.success(),
        "{result:?} {cleanup:?}"
    );
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(
        matches!(daemon_owner, Ok(Err(fs::TryLockError::WouldBlock))),
        "Compiler Daemon did not own the held compilation: {daemon_owner:?} {result:?}"
    );
    assert!(
        diagnostic.contains("flux test --flutter") && diagnostic.contains("explicit"),
        "{result:?}"
    );
    assert_eq!(entries, b"build\n");
    assert!(!launches.contains("suite-worker"));
    assert_eq!(sdk.delegations(), 0);
    let proof: serde_json::Value = serde_json::from_slice(&fs::read(proof_path).unwrap()).unwrap();
    assert_eq!(proof["route"], "direct");
    assert_eq!(proof["hook_launches"], json!(["example"]));
    assert_eq!(proof["worker_launches"], json!([]));
    assert_eq!(proof["recoveries"], 0);
}

#[test]
fn direct_hooks_reject_invalid_outputs_before_publishing() {
    use serde_json::json;
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let controls = sdk.root.join(".dart_tool");
    let data = |name, file| {
        json!({
            "type": "data_assets/data",
            "encoding": {"package": "example", "name": name, "file": file}
        })
    };
    let mut cases = [
        (
            json!({"assets": [data("x", "$DATA.missing")]}),
            "missing or invalid hook asset file",
        ),
        (
            json!({"assets": [data("x", "$DATA"), data("%78", "$DATA")]}),
            "duplicate hook data asset",
        ),
        (
            json!({"assets": [data("x", "$DATA"), data("x/child", "$DATA")]}),
            "conflicting hook data destinations",
        ),
        (
            json!({"assets": [data("%2e%2e/out", "$DATA")]}),
            "invalid hook data asset name",
        ),
        (
            json!({"assets_for_linking": {"example": [data("x", "$DATA")]}}),
            "linking disabled",
        ),
        (
            json!({"status": "failure", "failure_details": {"type": "infra"}}),
            "hook did not report success",
        ),
    ];
    for (output, diagnostic) in &mut cases {
        output["timestamp"] = json!("2026-01-01 00:00:00.000");
        fs::write(controls.join("hook-output"), output.to_string()).unwrap();
        let result = sdk.command().output().unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        assert!(stderr.contains(*diagnostic), "{result:?}");
        assert!(
            !stderr.contains("prepared Flutter build hooks"),
            "{result:?}"
        );
        assert!(!stderr.contains("using flutter test"), "{result:?}");
    }
    assert!(!sdk.launches().contains("suite-worker"));
    assert_eq!(
        fs::read_to_string(controls.join("hook-entries"))
            .unwrap()
            .lines()
            .count(),
        cases.len(),
        "an invalid hook was retried or cached"
    );
}

#[test]
fn direct_hooks_delegate_if_sdk_cannot_compile_a_disposable_hook() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let output = sdk
        .command()
        .env("FAKE_SDK_HOOK_TOOLS_UNSUPPORTED", "1")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(7), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("using flutter test") && stderr.contains("hook"),
        "{output:?}"
    );
    assert!(!sdk.root.join(".dart_tool/hook-entries").exists());
    assert!(!sdk.launches().contains("suite-worker"));
    assert_eq!(sdk.delegations(), 1);
}

#[test]
fn direct_hooks_fatal_compilation_cancels_before_or_after_hook_launch() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    for after_launch in [false, true] {
        let (_fixture, sdk) = hermetic_project();
        let hook = barrier();
        let path = if after_launch {
            fs::write(sdk.root.join(".dart_tool/hook-mode"), "hold").unwrap();
            "hook-barrier"
        } else {
            "hook-compile-barrier"
        };
        fs::write(
            sdk.root.join(".dart_tool").join(path),
            hook.local_addr().unwrap().to_string(),
        )
        .unwrap();
        let compiler = barrier();
        let child = sdk
            .command()
            .env(
                "FAKE_SDK_COMPILER_BARRIER",
                compiler.local_addr().unwrap().to_string(),
            )
            .env("FAKE_SDK_MODE", "application-compile-error")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let hook_socket = accept_runner_barrier(&hook);
        let compiler_socket = accept_runner_barrier(&compiler);
        if let Some(socket) = &compiler_socket {
            socket.shutdown(std::net::Shutdown::Both).unwrap();
        }
        let drained = hook_socket.as_ref().is_some_and(|socket| {
            read_barrier(socket, if after_launch { b'H' } else { b'K' });
            reaped(socket)
        });
        drop(hook_socket);
        let output = child.wait_with_output().unwrap();
        assert!(compiler_socket.is_some() && drained, "{output:?}");
        assert!(!output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("fixture application diagnostic"),
            "{output:?}"
        );
        assert!(
            !String::from_utf8_lossy(&output.stderr).contains("using flutter test"),
            "{output:?}"
        );
        assert!(!sdk.launches().contains("suite-worker"));
        assert_eq!(
            fs::read(sdk.root.join(".dart_tool/hook-entries")).unwrap_or_default(),
            if after_launch {
                b"build\n".as_slice()
            } else {
                &[]
            },
            "a build hook launched after compilation had failed"
        );
    }
}

#[test]
fn direct_kernel_publication_ignores_unrelated_shared_ancestor_churn() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    // The stock fake worker asserts an empty asset manifest; run without the
    // fixture hook so the suite kernel publication is the only variable.
    let build = sdk.root.join("hook/build.dart");
    let parked = sdk.root.join("hook/build.dart.parked");
    fs::rename(&build, &parked).unwrap();
    let proof = sdk.record.with_extension("ancestor-churn");
    let barrier = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut child = sdk
        .command()
        .env("FLUX_TEST_EVIDENCE", &proof)
        .env(
            "FAKE_SDK_COMPILER_BARRIER",
            barrier.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut compiling, _) = accept_sdk_connection(&barrier, &mut child);
    compiling
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    // The suite compile already started, so flux captured its input timestamps.
    compiling.read_exact(&mut [0]).unwrap();
    let churn = sdk.root.parent().unwrap().join("unrelated ancestor churn");
    fs::write(&churn, b"unrelated").unwrap();
    fs::remove_file(&churn).unwrap();
    drop(compiling);
    let output = child.wait_with_output().unwrap();
    fs::rename(&parked, &build).unwrap();
    assert!(output.status.success(), "{output:?}");
    let evidence: serde_json::Value = serde_json::from_slice(&fs::read(&proof).unwrap()).unwrap();
    assert_eq!(
        evidence["cache"]["kernel_storage"],
        json!(["pinned"]),
        "shared ancestor churn retired kernel publication: {output:?}"
    );
}

#[test]
fn direct_hooks_do_not_launch_if_admitted_metadata_changes_during_compilation() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    // The suite kernel compiles on a sibling thread and its own mtime guard watches
    // this file; warm its cache without the hook so the barrier run has only the
    // hook compilation in flight when the metadata changes.
    let build = sdk.root.join("hook/build.dart");
    let parked = sdk.root.join("hook/build.dart.parked");
    fs::rename(&build, &parked).unwrap();
    let warm = sdk.command().output().unwrap();
    assert!(warm.status.success(), "{warm:?}");
    fs::rename(&parked, &build).unwrap();
    let recorded = sdk.launches().len();
    let listener = barrier();
    let tool = sdk.root.join(".dart_tool");
    fs::write(
        tool.join("hook-compile-barrier"),
        listener.local_addr().unwrap().to_string(),
    )
    .unwrap();
    let child = sdk
        .command()
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let socket = accept_runner_barrier(&listener).expect("hook compiler did not start");
    read_barrier(&socket, b'K');
    let config = tool.join("package_config.json");
    let mut packages: serde_json::Value =
        serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    packages["packages"][1]["rootUri"] = serde_json::json!("../wrong-while-compiling/");
    fs::write(config, packages.to_string()).unwrap();
    drop(socket);

    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("package metadata changed"),
        "{output:?}"
    );
    assert!(!tool.join("hook-entries").exists());
    let launches = sdk.launches();
    let during = &launches[recorded..];
    assert!(!during.contains("suite-worker"), "{during}");
    // A suite compilation alongside the hook would race the metadata check.
    assert!(!during.contains("suite-compiler"), "{during}");
}

#[test]
fn direct_hooks_fatal_hook_cancels_and_drains_compiler() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let hook = barrier();
    let compiler = barrier();
    fs::write(sdk.root.join(".dart_tool/hook-mode"), "hold-fail").unwrap();
    fs::write(
        sdk.root.join(".dart_tool/hook-barrier"),
        hook.local_addr().unwrap().to_string(),
    )
    .unwrap();
    let child = sdk
        .command()
        .env(
            "FAKE_SDK_COMPILER_BARRIER",
            compiler.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let hook_socket = accept_runner_barrier(&hook);
    let compiler_socket = accept_runner_barrier(&compiler);
    drop(hook_socket);
    let drained = compiler_socket.as_ref().is_some_and(|socket| {
        read_barrier(socket, b'C');
        reaped(socket)
    });
    drop(compiler_socket);
    let output = child.wait_with_output().unwrap();
    assert!(drained, "{output:?}");
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("fixture hook failed"),
        "{output:?}"
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("using flutter test"),
        "{output:?}"
    );
    assert_eq!(
        fs::read(sdk.root.join(".dart_tool/hook-entries")).unwrap(),
        b"build\n"
    );
    assert!(!sdk.launches().contains("suite-worker"));
}

#[cfg(unix)]
#[test]
fn direct_hooks_interrupt_drains_without_replay() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let listener = barrier();
    fs::write(sdk.root.join(".dart_tool/hook-mode"), "hold").unwrap();
    fs::write(
        sdk.root.join(".dart_tool/hook-barrier"),
        listener.local_addr().unwrap().to_string(),
    )
    .unwrap();
    let mut child = sdk
        .command()
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let socket = accept_runner_barrier(&listener);
    if let Some(socket) = &socket {
        read_barrier(socket, b'H');
    }
    // SAFETY: signal only the positive PID of the child we own.
    assert_eq!(
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) },
        0
    );
    let drained = socket.as_ref().is_some_and(reaped);
    let finished = wait_runner_condition(|| child.try_wait().unwrap().is_some());
    drop(socket);
    let output = child.wait_with_output().unwrap();
    assert!(finished && drained, "{output:?}");
    assert_eq!(output.status.code(), Some(130), "{output:?}");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("using flutter test"));
    assert!(!sdk.launches().contains("suite-worker"));
    assert_eq!(
        fs::read(sdk.root.join(".dart_tool/hook-entries")).unwrap(),
        b"build\n"
    );
}

fn barrier() -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

fn read_barrier(mut socket: &TcpStream, expected: u8) {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let mut byte = [0];
    socket.read_exact(&mut byte).unwrap();
    assert_eq!(byte, [expected]);
}

fn reaped(mut socket: &TcpStream) -> bool {
    match socket.read(&mut [0]) {
        Ok(0) => true,
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => true,
        result => panic!("SDK process socket did not close: {result:?}"),
    }
}

#[cfg(target_os = "macos")]
#[test]
fn direct_hooks_validate_selected_macos_compiler_and_sdk() {
    use std::os::unix::fs::PermissionsExt as _;
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let (_fixture, sdk) = hermetic_project();
    let controls = sdk.root.join(".dart_tool");
    let toolchain = sdk.root.parent().unwrap().join("toolchain");
    fs::create_dir_all(toolchain.join("SDK")).unwrap();
    fs::write(toolchain.join("SDK/SDKSettings.json"), "identity1").unwrap();
    let xcrun = toolchain.join("xcrun");
    fs::write(&xcrun, "#!/bin/sh\ncase \"$1\" in\n--find) printf '%s/%s\\n' \"$DEVELOPER_DIR\" \"$2\";;\n--show-sdk-path) printf '%s/SDK\\n' \"$DEVELOPER_DIR\";;\nesac\n").unwrap();
    fs::set_permissions(&xcrun, fs::Permissions::from_mode(0o755)).unwrap();
    for tool in ["clang", "ar", "ld"] {
        fs::write(toolchain.join(tool), "tool-one").unwrap();
    }
    fs::write(
        controls.join("expected-tool"),
        toolchain.join("clang").to_str().unwrap(),
    )
    .unwrap();
    let capture = controls.join("bundle-capture");
    let run = || {
        let result = sdk
            .command()
            .env("PATH", &toolchain)
            .env("DEVELOPER_DIR", &toolchain)
            .env("FAKE_SDK_BUNDLE_CAPTURE", &capture)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        let bundle = PathBuf::from(fs::read_to_string(&capture).unwrap());
        fs::read_to_string(bundle.join("packages/example/generated.txt")).unwrap()
    };
    let overwrite = |path: PathBuf, contents: &str| {
        let metadata = fs::metadata(&path).unwrap();
        assert_eq!(metadata.len(), contents.len() as u64);
        fs::write(&path, contents).unwrap();
        let modified = metadata.modified().unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
    };
    assert_eq!(run(), "first:import1:base:tool-one");
    assert_eq!(run(), "first:import1:base:tool-one");
    assert_eq!(fs::read(controls.join("hook-entries")).unwrap(), b"build\n");
    overwrite(toolchain.join("clang"), "tool-two");
    assert_eq!(run(), "first:import1:base:tool-two");
    assert_eq!(run(), "first:import1:base:tool-two");
    assert_eq!(
        fs::read(controls.join("hook-entries")).unwrap(),
        b"build\nbuild\n"
    );
    overwrite(toolchain.join("SDK/SDKSettings.json"), "identity2");
    assert_eq!(run(), "first:import1:base:tool-two");
    assert_eq!(
        fs::read(controls.join("hook-entries")).unwrap(),
        b"build\nbuild\nbuild\n"
    );
}

fn find_generated_data(path: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(path).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.file_name().is_some_and(|name| name == "generated.txt") {
            return Some(path);
        }
        if path.is_dir()
            && let Some(found) = find_generated_data(&path)
        {
            return Some(found);
        }
    }
    None
}

#[test]
#[ignore = "requires Flutter, cached hooks and code_assets, and the host C toolchain"]
fn direct_live_native_loads_a_linked_source_built_batch() {
    let (dir, sdk) = direct_live_project();
    let root = dir.path();
    let pubspec = root.join("pubspec.yaml");
    let native = super::live::dependencies(&sdk, &["hooks", "code_assets"]);
    let spec = fs::read_to_string(&pubspec)
        .unwrap()
        .replace("dev_dependencies:", &format!("{native}dev_dependencies:"));
    fs::write(pubspec, spec).unwrap();
    get_live_dependencies(root, &sdk);

    fs::create_dir(root.join("hook")).unwrap();
    fs::write(
        root.join("support.c"),
        "#ifdef _WIN32\n__declspec(dllexport)\n#endif\nint flux_support(void) { return 40; }\n",
    )
    .unwrap();
    fs::write(
        root.join("answer.c"),
        "#ifdef _WIN32\n__declspec(dllimport)\n#endif\nint flux_support(void);\n\
         #ifdef _WIN32\n__declspec(dllexport)\n#endif\nint flux_answer(void) { return flux_support() + 2; }\n",
    )
    .unwrap();
    fs::write(
        root.join("hook/build.dart"),
        r#"
import 'dart:io';
import 'package:code_assets/code_assets.dart';
import 'package:hooks/hooks.dart';

void main(List<String> args) async => build(args, (input, output) async {
  File('build-entries').writeAsStringSync('entered\n', mode: FileMode.append, flush: true);
  final apple = Platform.isMacOS;
  final windows = Platform.isWindows;
  final suffix = windows ? 'dll' : apple ? 'dylib' : 'so';
  final support = input.outputDirectory.resolve('libflux_support.$suffix');
  final answer = input.outputDirectory.resolve('libflux_answer.$suffix');
  final supportImport = input.outputDirectory.resolve('support.lib').toFilePath();
  final cc = input.config.code.cCompiler?.compiler.toFilePath() ?? (windows ? 'cl.exe' : 'cc');
  final sysroot = apple
      ? (Process.runSync('xcrun', ['--show-sdk-path', '--sdk', 'macosx']).stdout as String).trim()
      : null;
  Future<void> compile(String source, Uri destination, List<String> libraries) async {
    final filename = destination.pathSegments.last;
    final result = await Process.run(cc, windows ? [
      // The fixture uses no CRT, so the hook needn't inherit the user's LIB or INCLUDE.
      '/nologo', '/LD', '/GS-', '/Zl', source,
      '/Fo${input.outputDirectory.resolve('$source.obj').toFilePath()}',
      '/Fe${destination.toFilePath()}',
      '/link', '/NOENTRY', '/NODEFAULTLIB', ...libraries,
      '/IMPLIB:${input.outputDirectory.resolve(source == 'support.c' ? 'support.lib' : 'answer.lib').toFilePath()}',
    ] : [
      if (apple) ...[
        '-isysroot', sysroot!, '-mmacos-version-min=13',
        '-dynamiclib', '-Wl,-headerpad_max_install_names', '-Wl,-install_name,@rpath/$filename',
      ] else ...[
        '-shared', '-fPIC', '-Wl,-soname,$filename', r'-Wl,-rpath,$ORIGIN',
      ],
      source, ...libraries, '-o', destination.toFilePath(),
    ]);
    if (result.exitCode != 0) throw StateError('${result.stdout}\n${result.stderr}');
    output.dependencies.add(input.packageRoot.resolve(source));
    output.assets.code.add(CodeAsset(
      package: input.packageName, name: source, linkMode: DynamicLoadingBundled(), file: destination,
    ));
  }
  await compile('support.c', support, []);
  await compile('answer.c', answer, [windows ? supportImport : support.toFilePath()]);
});
"#,
    )
    .unwrap();
    fs::write(
        root.join("test/widget_test.dart"),
        r#"
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'package:flutter_test/flutter_test.dart';

@Native<Int32 Function()>(assetId: 'package:example/answer.c')
external int flux_answer();

void main() {
  test('reads a linked native asset from an absolute installed path', () {
    final path = Platform.environment['UNIT_TEST_ASSETS']!;
    final manifest = jsonDecode(File('$path/NativeAssetsManifest.json').readAsStringSync());
    final target = (manifest['native-assets'] as Map).values.single as Map;
    for (final name in ['answer', 'support']) {
      final asset = target['package:example/$name.c'] as List;
      expect(asset.first, 'absolute');
      expect(File(asset.last as String).isAbsolute, isTrue);
      expect(File(asset.last as String).existsSync(), isTrue);
    }
    expect(flux_answer(), 42);
  });
}
"#,
    )
    .unwrap();
    let result = super::parity::compare(
        root,
        &sdk,
        "native-linked",
        &["test/widget_test.dart"],
        Execution::COLD_HOOKS,
        |_, _| {},
    );
    assert_live_native_passed(&result.direct);
    assert_eq!(result.proof["hook_launches"], json!(["example"]));
    for project in [root, result.reference.path()] {
        assert_eq!(
            fs::read(project.join("build-entries")).unwrap(),
            b"entered\n"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires Flutter, cached sqlite3 and objective_c, and Xcode"]
fn direct_live_native_loads_sqlite_and_rebuilds_added_objective_c_source() {
    let _fixture = KERNEL_DEPENDENCY_FIXTURES.lock().unwrap();
    let (dir, sdk) = super::direct_live_project_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let root = dir.path();
    let pubspec = root.join("pubspec.yaml");
    let native = super::live::dependencies(&sdk, &["sqlite3", "objective_c"]);
    let spec = fs::read_to_string(&pubspec).unwrap().replace(
        "dev_dependencies:",
        &format!("{native}  ffi: any\ndev_dependencies:"),
    ) + "\nhooks:\n  user_defines:\n    sqlite3:\n      source: system\n      name: /usr/lib/libsqlite3.dylib\n";
    fs::write(&pubspec, &spec).unwrap();
    get_live_dependencies(root, &sdk);

    let packages = root.join(".dart_tool/package_config.json");
    let config: serde_json::Value = serde_json::from_slice(&fs::read(&packages).unwrap()).unwrap();
    let location = config["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|package| package["name"] == "objective_c")
        .unwrap();
    let hosted = url::Url::from_file_path(&packages)
        .unwrap()
        .join(location["rootUri"].as_str().unwrap())
        .unwrap()
        .to_file_path()
        .unwrap();
    let objective = root.join("local_objective");
    fs::create_dir(&objective).unwrap();
    let copy = Command::new("/bin/cp")
        .arg("-R")
        .args(["pubspec.yaml", "src", "lib", "hook"].map(|name| hosted.join(name)))
        .arg(&objective)
        .output()
        .unwrap();
    assert!(copy.status.success(), "{copy:?}");
    let spec =
        format!("{spec}\ndependency_overrides:\n  objective_c:\n    path: local_objective\n");
    fs::write(&pubspec, &spec).unwrap();
    get_live_dependencies(root, &sdk);

    fs::write(
        root.join("test/widget_test.dart"),
        r#"
import 'dart:ffi';
import 'dart:io';
import 'package:ffi/ffi.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:objective_c/objective_c.dart';
import 'package:sqlite3/sqlite3.dart';

@Native<Int32 Function()>(assetId: 'package:objective_c/objective_c.dylib')
external int flux_objc_value();

void main() {
  test('queries SQLite through the sqlite3 hook', () {
    if (Platform.environment['FLUX_FIXTURE_SQLITE_PROCESS'] == '1') {
      final dlopen = DynamicLibrary.process().lookupFunction<
          Pointer<Void> Function(Pointer<Utf8>, Int),
          Pointer<Void> Function(Pointer<Utf8>, int)>('dlopen');
      using((arena) {
        // RTLD_NOW | RTLD_GLOBAL makes SQLite visible to process symbol lookup.
        expect(dlopen('/usr/lib/libsqlite3.dylib'.toNativeUtf8(allocator: arena), 0xa), isNot(nullptr));
      });
    }
    final db = sqlite3.openInMemory();
    try {
      db.execute('CREATE TABLE example (score INTEGER); INSERT INTO example VALUES (42);');
      expect(db.select('SELECT score FROM example').single['score'], 42);
    } finally {
      db.close();
    }
  });
  test('loads the real Objective-C library, including a newly discovered source', () {
    expect(NSString('Hello from Foundation').toDartString(), 'Hello from Foundation');
    if (File('local_objective/src/flux_extra.m').existsSync()) {
      expect(flux_objc_value(), 23);
    }
  });
}
"#,
    ).unwrap();
    let first = super::parity::compare(
        root,
        &sdk,
        "native-sqlite-system",
        &["test/widget_test.dart"],
        Execution::COLD_HOOKS,
        |_, _| {},
    );
    assert_live_native_passed(&first.direct);

    fs::write(
        objective.join("src/flux_extra.m"),
        "#import <Foundation/Foundation.h>\nint flux_objc_value(void) { return [@23 intValue]; }\n",
    )
    .unwrap();
    let updated = super::parity::compare(
        root,
        &sdk,
        "native-objc-edit",
        &["test/widget_test.dart"],
        Execution {
            bundle: "miss",
            native: "miss",
            hooks: "miss",
            ..Execution::WARM
        },
        |_, _| {},
    );
    assert_live_native_passed(&updated.direct);

    fs::write(&pubspec, spec.replace("source: system", "source: process")).unwrap();
    let process = super::parity::compare(
        root,
        &sdk,
        "native-sqlite-process",
        &["test/widget_test.dart"],
        Execution {
            sdk_probe: "hit",
            ..Execution::COLD_HOOKS
        },
        |flux, flutter| {
            flux.env("FLUX_FIXTURE_SQLITE_PROCESS", "1");
            flutter.env("FLUX_FIXTURE_SQLITE_PROCESS", "1");
        },
    );
    assert_live_native_passed(&process.direct);
}

fn get_live_dependencies(root: &Path, sdk: &Path) {
    let result = Command::new(sdk.join(if cfg!(windows) {
        "bin/flutter.bat"
    } else {
        "bin/flutter"
    }))
    .current_dir(root)
    .args(["pub", "get", "--offline"])
    .output()
    .unwrap();
    assert!(
        result.status.success(),
        "{result:?}\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn assert_live_native_passed(output: &std::process::Output) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success()
            && stderr.contains("direct Flutter execution")
            && !stderr.contains("using flutter test"),
        "{stderr}\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

const PACKAGES: &str = "environment:\n  sdk: '>=3.4.0 <4.0.0'\n";

const ROUTED_HOOK: &str = r#"
import 'dart:io';
import 'package:hooks/hooks.dart';
import 'package:data_assets/data_assets.dart';

void main(List<String> args) async => await build(args, (input, output) async {
  Directory('.dart_tool').createSync();
  File('.dart_tool/build-mark').writeAsStringSync('ran\n', mode: FileMode.append, flush: true);
  if (!input.config.buildDataAssets) return;
  final file = File.fromUri(input.outputDirectory.resolve('route.txt'));
  file.writeAsStringSync('from dependency');
  output.assets.data.add(DataAsset(package: input.packageName, name: 'route.txt', file: file.uri),
    routing: const ToBuildHooks());
});
"#;

const CONSUMING_HOOK: &str = r#"
import 'dart:convert';
import 'dart:io';
import 'package:hooks/hooks.dart';
import 'package:code_assets/code_assets.dart';
import 'package:data_assets/data_assets.dart';

void main(List<String> args) async => await build(args, (input, output) async {
  Directory('.dart_tool').createSync();
  File('.dart_tool/build-mark').writeAsStringSync('ran\n', mode: FileMode.append, flush: true);
  final wire = jsonDecode(File(args.single.substring('--config='.length)).readAsStringSync());
  final config = input.config;
  final arch = AbiName[Platform.version.split('"')[1]];
  if (config.buildDataAssets != __DATA_ENABLED__ || !config.buildCodeAssets || config.linkingEnabled ||
      config.code.targetOS.name != Platform.operatingSystem ||
      config.code.targetArchitecture.name != arch || config.code.linkModePreference.name != 'dynamic' ||
      Directory.current.path != input.packageRoot.toFilePath().replaceFirst(RegExp(r'[/\\]$'), '') ||
      Platform.environment.containsKey('FLUX_TEST_HOOK_SECRET') ||
      wire['user_defines']['workspace_pubspec']['defines']['tag'] != 'fixture tag' ||
      !wire['user_defines']['workspace_pubspec']['base_path'].endsWith('pubspec.yaml')) {
    throw StateError('Incorrect tester hook inputs');
  }
  if (!config.buildDataAssets) return;
  final routed = input.assets.encodedAssets['z_route']!.single.asDataAsset;
  final text = File.fromUri(routed.file).readAsStringSync();
  final file = File.fromUri(input.outputDirectory.resolve('final.txt'));
  file.writeAsStringSync('$text + bundled');
  output.assets.data.add(DataAsset(package: input.packageName, name: 'generated/final%23data.txt', file: file.uri));
});

const AbiName = {
  'macos_arm64': 'arm64', 'macos_x64': 'x64', 'linux_arm64': 'arm64',
  'linux_x64': 'x64', 'windows_arm64': 'arm64', 'windows_x64': 'x64',
  'linux_riscv64': 'riscv64',
};
"#;

fn hook_package(root: &Path, name: &str, pins: &str, dependencies: &str, hook: &str) {
    let package = root.join(name);
    fs::create_dir_all(package.join("hook")).unwrap();
    fs::write(
        package.join("pubspec.yaml"),
        format!("name: {name}\n{PACKAGES}dependencies:\n{pins}{dependencies}"),
    )
    .unwrap();
    fs::write(package.join("hook/build.dart"), hook).unwrap();
    fs::write(
        package.join("hook/link.dart"),
        "import 'dart:io'; void main() { File('link-mark').writeAsStringSync('ran'); exit(91); }",
    )
    .unwrap();
}

#[test]
#[ignore = "requires installed Flutter and cached hooks, data_assets and code_assets"]
fn direct_live_hooks_bundle_data_from_a_root_dev_dependency() {
    let (dir, sdk) = direct_live_project();
    let root = dir.path();
    let version: serde_json::Value =
        serde_json::from_slice(&fs::read(sdk.join("bin/cache/flutter.version.json")).unwrap())
            .unwrap();
    let data_enabled = !matches!(version["channel"].as_str().unwrap(), "stable" | "beta");
    let dart_enabled = if data_enabled { "true" } else { "false" };
    let unreachable_hook =
        "import 'dart:io'; void main() { File('build-mark').writeAsStringSync('ran'); exit(92); }";
    let pins = super::live::dependencies(&sdk, &["hooks", "data_assets", "code_assets"]);
    hook_package(root, "negative", &pins, "", unreachable_hook);
    hook_package(root, "z_route", &pins, "", ROUTED_HOOK);
    hook_package(
        root,
        "a_bundle",
        &pins,
        "  z_route:\n    path: ../z_route\ndev_dependencies:\n  negative:\n    path: ../negative\n",
        &CONSUMING_HOOK.replace("__DATA_ENABLED__", dart_enabled),
    );
    let manifest = root.join("pubspec.yaml");
    let spec = fs::read_to_string(&manifest).unwrap().replace(
        "dev_dependencies:\n",
        "dev_dependencies:\n  a_bundle:\n    path: a_bundle\n",
    ) + "hooks:\n  user_defines:\n    a_bundle:\n      tag: fixture tag\n";
    fs::write(manifest, spec).unwrap();
    let get = Command::new(sdk.join(if cfg!(windows) {
        "bin/flutter.bat"
    } else {
        "bin/flutter"
    }))
    .current_dir(root)
    .args(["pub", "get", "--offline"])
    .output()
    .unwrap();
    assert!(get.status.success(), "{get:?}");
    fs::write(
        root.join("test/widget_test.dart"),
        r#"
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  test('loads hook data by its package key', () async {
    const key = 'packages/a_bundle/generated/final#data.txt';
    final assets = await AssetManifest.loadFromAssetBundle(rootBundle);
    if (__DATA_ENABLED__) {
      expect(await rootBundle.loadString(key), 'from dependency + bundled');
      expect(assets.getAssetVariants(key)!.single.key, key);
    } else {
      expect(assets.listAssets(), isNot(contains(key)));
    }
    expect(assets.listAssets(), isNot(contains('packages/z_route/route.txt')));
  });
}
"#
        .replace("__DATA_ENABLED__", dart_enabled),
    )
    .unwrap();

    // Stable checks disabled data assets; an SDK exposing the experiment also checks routing.
    let scratch = tempfile::tempdir().unwrap();
    let artifacts = std::env::var_os("FLUX_PARITY_ARTIFACT_DIR")
        .map_or_else(|| scratch.path().to_owned(), PathBuf::from);
    fs::create_dir_all(&artifacts).unwrap();
    let (output, proof) = super::parity::evidence(
        direct_live_command(root, &sdk)
            .env("FLUX_TEST_HOOK_SECRET", "must not reach hook")
            .env("FLUTTER_DART_DATA_ASSETS", "true"),
        &artifacts.join("hook-data-direct-only.flux.json"),
    );
    assert!(output.status.success(), "{output:?}");
    super::parity::assert_execution(&proof, Execution::COLD_HOOKS, 0, "hook data (direct only)");
    assert_eq!(proof["hook_launches"], json!(["z_route", "a_bundle"]));
    assert_eq!(proof["worker_launches"], json!(["test/widget_test.dart"]));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("using flutter test"));
    for package in ["z_route", "a_bundle"] {
        assert_eq!(
            fs::read(root.join(package).join(".dart_tool/build-mark")).unwrap(),
            b"ran\n"
        );
        assert!(!root.join(package).join("link-mark").exists());
    }
    assert!(!root.join("negative/build-mark").exists());
}
