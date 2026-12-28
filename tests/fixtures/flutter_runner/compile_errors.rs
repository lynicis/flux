use super::{DirectSdk, direct_live_command, direct_live_project, flux, parity};
use std::fs;

#[test]
fn direct_compile_bisects_a_shared_helper_and_runs_healthy_suites() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let fixture = DirectSdk::new();
    for path in [
        "a_healthy_test.dart",
        "b_broken_test.dart",
        "c_broken_test.dart",
        "helper.dart",
    ] {
        fs::write(fixture.root.join("test").join(path), "void main() {}\n").unwrap();
    }
    for _ in 0..2 {
        let output = flux(&fixture.root)
            .env("FLUTTER_ROOT", &fixture.sdk)
            .env("FAKE_SDK_RECORD", &fixture.record)
            .env("FAKE_SDK_MODE", "shared-helper-error")
            .args(["-v", "-r", "expanded"])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout).replace('\\', "/");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(
            stdout.contains("2 passed, 0 failed, 0 skipped; 2 suite errors, 4/4 suites"),
            "{output:?}"
        );
        assert!(
            stdout.contains("test/a_healthy_test.dart: fixture case: passed"),
            "{stdout}"
        );
        assert!(
            stdout.contains("test/widget_test.dart: fixture case: passed"),
            "{stdout}"
        );
        assert!(
            stdout.contains("test/b_broken_test.dart: suite error"),
            "{stdout}"
        );
        assert!(
            stdout.contains("test/c_broken_test.dart: suite error"),
            "{stdout}"
        );
        assert_eq!(
            stderr
                .matches("test/helper.dart:1:5: Error: fixture shared helper diagnostic")
                .count(),
            1,
            "{stderr}"
        );
        assert!(!stderr.contains("using flutter test"), "{stderr}");
    }
    assert_eq!(
        fixture
            .launches()
            .lines()
            .filter(|line| *line == "suite-worker")
            .count(),
        4
    );

    let warm = fixture
        .command()
        .arg("test/a_healthy_test.dart")
        .env("FAKE_SDK_MODE", "compile-error")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&warm.stdout).replace('\\', "/");
    assert!(warm.status.success(), "{warm:?}");
    assert!(stdout.contains("test/a_healthy_test.dart"), "{stdout}");
    assert!(stdout.contains("test/widget_test.dart"), "{stdout}");
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_compile_error_in_one_suite_keeps_healthy_results() {
    let (dir, sdk) = direct_live_project();
    let root = dir.path();
    fs::write(
        root.join("test/broken suite_test.dart"),
        "void main() { missingSuiteSymbol(': Error: this is source text'); }\n",
    )
    .unwrap();
    write_healthy_suite(root);

    let parity::Compared {
        direct: output,
        reference,
        oracle,
        ..
    } = parity::compare(
        root,
        &sdk,
        "compile-isolation",
        &["test"],
        parity::Execution {
            kernel: &["miss", "miss"],
            ..parity::Execution::COLD
        },
        |_, _| {},
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stock = String::from_utf8_lossy(&oracle.stderr);
    let diagnostic = "Error: Method not found: 'missingSuiteSymbol'.";
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        stderr.contains(diagnostic) && stock.contains(diagnostic),
        "{stderr}\n{stock}"
    );
    assert_eq!(
        fs::read(reference.path().join("healthy")).unwrap(),
        b"ran\n"
    );
    assert!(
        stderr.contains("': Error: this is source text'"),
        "{output:?}"
    );
    assert!(
        stdout.contains("1 passed, 0 failed, 0 skipped; 1 suite error, 2/2 suites"),
        "{output:?}"
    );
    assert_eq!(fs::read_to_string(root.join("healthy")).unwrap(), "ran\n");
    assert!(
        !root.join("build").exists(),
        "used Flutter-owned build outputs"
    );
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_compile_error_in_generated_suite_call_keeps_healthy_results() {
    let (dir, sdk) = direct_live_project();
    let root = dir.path();
    fs::write(
        root.join("test/bad_test.dart"),
        "void main(List<String> args) {}\n",
    )
    .unwrap();
    fs::create_dir(root.join("test/configured")).unwrap();
    fs::write(
        root.join("test/configured/flutter_test_config.dart"),
        "import 'dart:async';\nFuture<void> testExecutable(FutureOr<void> Function() testMain) async => await testMain();\n",
    )
    .unwrap();
    fs::write(
        root.join("test/configured/bad_test.dart"),
        "void main(List<String> args) {}\n",
    )
    .unwrap();
    write_healthy_suite(root);

    let output = direct_live_command(root, &sdk)
        .arg("test")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        stderr
            .matches("can't be assigned to the parameter type")
            .count(),
        2,
        "{stderr}"
    );
    assert!(
        stdout.contains("1 passed, 0 failed, 0 skipped; 2 suite errors, 3/3 suites"),
        "{stdout}\n{stderr}"
    );
    let paths = stdout.replace('\\', "/");
    assert!(
        paths.contains("test/bad_test.dart: suite error")
            && paths.contains("test/configured/bad_test.dart: suite error"),
        "{stdout}"
    );
    assert_eq!(fs::read_to_string(root.join("healthy")).unwrap(), "ran\n");
    assert!(
        !root.join("build").exists(),
        "used Flutter-owned build outputs"
    );
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_compile_unattributed_bootstrap_errors_stop_all_suites() {
    let (dir, sdk) = direct_live_project();
    let root = dir.path();
    fs::write(
        root.join("test/bad_test.dart"),
        "void main(List<String> args) {}\n",
    )
    .unwrap();
    fs::create_dir(root.join("test/configured")).unwrap();
    fs::write(
        root.join("test/configured/flutter_test_config.dart"),
        "void testExecutable(int arg) {}\n",
    )
    .unwrap();
    fs::write(
        root.join("test/configured/other_test.dart"),
        "void main() {}\n",
    )
    .unwrap();
    write_healthy_suite(root);

    let output = direct_live_command(root, &sdk)
        .arg("test")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        stderr.contains("can't be assigned to the parameter type 'int'"),
        "{stderr}"
    );
    assert!(
        stderr.contains("can't be assigned to the parameter type 'FutureOr"),
        "{stderr}"
    );
    assert!(!stderr.contains("using flutter test"), "{stderr}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(!root.join("healthy").exists(), "launched a healthy suite");
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_compile_bisects_shared_helpers() {
    let (dir, sdk) = direct_live_project();
    let root = dir.path();
    fs::write(
        root.join("test/shared helper.dart"),
        "void helper() { missingHelperSymbol(); }\n",
    )
    .unwrap();
    for name in ["a_broken_test.dart", "z_broken_test.dart"] {
        fs::write(
            root.join("test").join(name),
            "import 'shared helper.dart';\nvoid main() { helper(); }\n",
        )
        .unwrap();
    }
    write_healthy_suite(root);

    let output = direct_live_command(root, &sdk)
        .arg("test")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        stdout.contains("1 passed, 0 failed, 0 skipped; 2 suite errors, 3/3 suites"),
        "{output:?}"
    );
    assert!(
        stderr.contains(
            "test/shared%20helper.dart:1:17: Error: Method not found: 'missingHelperSymbol'."
        ),
        "{stderr}"
    );
    assert_eq!(fs::read_to_string(root.join("healthy")).unwrap(), "ran\n");
    assert!(
        !root.join("build").exists(),
        "used Flutter-owned build outputs"
    );
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_compile_app_errors_stop_even_when_a_suite_also_has_errors() {
    let (dir, sdk) = direct_live_project();
    let root = dir.path();
    fs::create_dir(root.join("lib")).unwrap();
    fs::write(
        root.join("lib/bad.dart"),
        "void app() { missingApplicationSymbol(); }\n",
    )
    .unwrap();
    fs::write(
        root.join("test/bad_test.dart"),
        "import 'package:example/bad.dart';\nvoid main() { app(); missingSuiteSymbol(); }\n",
    )
    .unwrap();
    write_healthy_suite(root);

    let output = direct_live_command(root, &sdk)
        .arg("test")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        stderr.contains("Method not found: 'missingApplicationSymbol'."),
        "{stderr}"
    );
    assert!(
        stderr.contains("Method not found: 'missingSuiteSymbol'."),
        "{stderr}"
    );
    assert!(stderr.contains("direct Flutter execution"), "{stderr}");
    assert!(!stderr.contains("using flutter test"), "{stderr}");
    assert!(!root.join("healthy").exists(), "launched a healthy suite");
    assert!(
        !root.join("build").exists(),
        "used Flutter-owned build outputs"
    );
}

#[test]
fn direct_compile_application_diagnostic_retires_compiler_without_retry_or_workers() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let fixture = DirectSdk::new();
    fs::write(
        fixture.root.join("test/healthy_test.dart"),
        "void main() {}\n",
    )
    .unwrap();
    let output = fixture
        .command()
        .arg("test")
        .env("FAKE_SDK_MODE", "application-compile-error")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        stderr.contains("test/widget_test.dart:5:1: Error: fixture Test Suite diagnostic"),
        "{stderr}"
    );
    assert!(
        stderr.contains("package:example/bad.dart:1:1: Error: fixture application diagnostic"),
        "{stderr}"
    );
    assert!(!stderr.contains("using flutter test"), "{stderr}");
    assert_eq!(
        fixture.launches(),
        "probe-compiler\nprobe-worker\nsuite-compiler\n"
    );
    let lease = fs::OpenOptions::new()
        .write(true)
        .open(fixture.record.with_extension("compiler-lock"))
        .unwrap();
    lease
        .try_lock()
        .expect("failed frontend_server outlived flux");
}

fn write_healthy_suite(root: &std::path::Path) {
    fs::write(
        root.join("test/widget_test.dart"),
        "import 'dart:io';\n\
         import 'package:flutter_test/flutter_test.dart';\n\
         void main() { test('healthy case', () => File('healthy').writeAsStringSync('ran\\n', mode: FileMode.append)); }\n",
    )
    .unwrap();
}
