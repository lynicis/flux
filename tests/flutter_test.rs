use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

#[path = "fixtures/flutter_runner/compile_errors.rs"]
mod compile_errors;
#[path = "fixtures/flutter_runner/daemon.rs"]
mod daemon;
#[path = "fixtures/flutter_runner/hooks.rs"]
mod hooks;
#[path = "fixtures/flutter_runner/live.rs"]
mod live;
#[path = "fixtures/flutter_runner/oracle.rs"]
mod oracle;
#[path = "fixtures/flutter_runner/parity.rs"]
mod parity;
#[path = "fixtures/flutter_runner/plugins.rs"]
mod plugins;
#[path = "fixtures/flutter_runner/qualification_hooks.rs"]
mod release_hooks;
use parity::Execution;

fn flux(root: &Path) -> Command {
    fs::create_dir_all(root.join("test")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
    command
        .env_clear()
        .env("CI", "1")
        .env("PATH", root.join("no-sdk-on-path"));
    // Windows sockets cannot initialize without the system root.
    #[cfg(windows)]
    if let Some(system_root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", system_root);
    }
    command.arg("-C").arg(root.join("test")).arg("test");
    command
}

fn launcher(bin: &Path, unix: &str, windows: &str) {
    fs::create_dir_all(bin).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let path = bin.join("flutter");
        let _ = windows;
        fs::write(&path, unix).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(windows)]
    {
        let _ = unix;
        fs::write(bin.join("flutter.bat"), windows).unwrap();
    }
}

fn fake_flutter(bin: &Path) {
    launcher(
        bin,
        "#!/bin/sh\n[ -f pubspec.yaml ] || exit 91\nif [ -n \"$FAKE_SDK_DELEGATION\" ]; then printf 'flutter\\n' >> \"$FAKE_SDK_DELEGATION\" || exit 92; fi\nprintf '%s\\n' \"$@\"\necho 'flutter output' >&2\nexit 7\n",
        "@echo off\r\nif not exist pubspec.yaml exit /b 91\r\nif defined FAKE_SDK_DELEGATION echo flutter>>\"%FAKE_SDK_DELEGATION%\"\r\n:next\r\nif \"%~1\"==\"\" goto done\r\necho %~1\r\nshift\r\ngoto next\r\n:done\r\necho flutter output 1>&2\r\nexit /b 7\r\n",
    );
}

fn sdk_metadata(root: &Path, main: &[&str], dev: &[&str], dependencies: &[(&str, &str, &[&str])]) {
    let mut locations = vec![
        json!({"name": "example", "rootUri": "../", "packageUri": "lib/", "languageVersion": "3.4"}),
    ];
    let mut graph = vec![
        json!({"name": "example", "version": "0.0.0", "dependencies": main, "devDependencies": dev}),
    ];
    for &(name, location, edges) in dependencies {
        locations.push(json!({
            "name": name, "rootUri": format!("../{location}"), "packageUri": "lib/", "languageVersion": "3.4"
        }));
        graph.push(json!({"name": name, "version": "0.0.0", "dependencies": edges}));
        let dir = root.join(location);
        fs::create_dir_all(&dir).unwrap();
        if !dir.join("pubspec.yaml").exists() {
            assert!(edges.is_empty());
            fs::write(dir.join("pubspec.yaml"), format!("name: {name}\n")).unwrap();
        }
    }
    let dir = root.join(".dart_tool");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("package_config.json"),
        serde_json::to_vec(&json!({"configVersion": 2, "packages": locations, "generator": "pub"}))
            .unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("package_graph.json"),
        serde_json::to_vec(&json!({"roots": ["example"], "packages": graph, "configVersion": 1}))
            .unwrap(),
    )
    .unwrap();
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_flutter_executes_a_widget_suite() {
    let (dir, sdk) = direct_live_project();
    let root = dir.path();
    fs::write(
        root.join("test/widget_test.dart"),
        "// A comment mentioning @Skip() is not metadata.\n\
         import 'package:flutter/widgets.dart';\n\
         import 'package:flutter_test/flutter_test.dart';\n\
         void main() {\n\
           test('Skipped case', () => fail('a skipped case ran'), skip: true);\n\
           testWidgets('Flux widget', (tester) async {\n\
             await tester.pumpWidget(const SizedBox());\n\
             expect(find.byType(SizedBox), findsOneWidget);\n\
           });\n\
         }\n",
    )
    .unwrap();

    let output = direct_live_command(root, &sdk).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("direct Flutter execution (stateless)"),
        "{output:?}"
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{output:?}"
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 skipped"),
        "{output:?}"
    );
    assert!(
        !root.join("build").exists(),
        "used Flutter-owned build outputs"
    );
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_kernel_reuse_runs_tests_and_observes_dependency_and_config_edits() {
    let _fixture = KERNEL_DEPENDENCY_FIXTURES.lock().unwrap();
    let (dir, sdk) = direct_live_project_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let root = dir.path();
    let lib = root.join("lib");
    fs::create_dir(&lib).unwrap();
    let helper = lib.join("helper.dart");
    fs::write(&helper, "const answer = 'a';\n").unwrap();
    fs::write(
        root.join("test/widget_test.dart"),
        "import 'dart:io';\n\
         import 'package:example/helper.dart';\n\
         import 'package:flutter_test/flutter_test.dart';\n\
         void main() { test('shared dependency', () {\n\
           File('results').writeAsStringSync(answer, mode: FileMode.append);\n\
         }); }\n",
    )
    .unwrap();
    let config = root.join("test/flutter_test_config.dart");

    for step in 0..5 {
        match step {
            2 => {
                let mtime = fs::metadata(&helper).unwrap().modified().unwrap();
                fs::write(&helper, "const answer = 'b';\n").unwrap();
                fs::File::options()
                    .write(true)
                    .open(&helper)
                    .unwrap()
                    .set_times(fs::FileTimes::new().set_modified(mtime))
                    .unwrap();
            }
            3 => fs::write(
                &config,
                "import 'dart:io';\n\
                 Future<void> testExecutable(Future<void> Function() run) async {\n\
                   File('results').writeAsStringSync('C', mode: FileMode.append);\n\
                   await run();\n\
                 }\n",
            )
            .unwrap(),
            4 => fs::remove_file(&config).unwrap(),
            _ => {}
        }
        let output = direct_live_command(root, &sdk).output().unwrap();
        assert!(output.status.success(), "step {step}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("direct Flutter execution"),
            "step {step}: {output:?}"
        );
        assert!(
            !stderr.contains("private Flutter kernel"),
            "step {step}: {output:?}"
        );
        assert_eq!(
            stderr.contains("Flutter kernel cache hit"),
            matches!(step, 1 | 4),
            "step {step}: {output:?}"
        );
    }
    assert_eq!(fs::read_to_string(root.join("results")).unwrap(), "aabCbb");
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_flutter_reports_failure_without_replaying_registration() {
    let (dir, sdk) = direct_live_project();
    let root = dir.path();
    fs::write(
        root.join("test/widget_test.dart"),
        "import 'dart:io';\n\
         import 'package:flutter_test/flutter_test.dart';\n\
         void main() {\n\
           File('registrations').writeAsStringSync('registered\\n', mode: FileMode.append, flush: true);\n\
           test('Flux intentional failure', () => expect(1, 2));\n\
         }\n",
    )
    .unwrap();

    let parity::Compared {
        direct: output,
        reference,
        oracle,
        ..
    } = parity::compare(
        root,
        &sdk,
        "case-failure",
        &["test/widget_test.dart"],
        Execution::COLD,
        |_, _| {},
    );
    let stderr = String::from_utf8_lossy(&output.stderr).replace('\\', "/");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&oracle.stdout).contains("Expected: <2>"));
    assert_eq!(
        fs::read(reference.path().join("registrations")).unwrap(),
        b"registered\n"
    );
    assert!(
        stderr.contains("direct Flutter execution (stateless)"),
        "{output:?}"
    );
    assert!(
        stderr.contains("test/widget_test.dart: Flux intentional failure:"),
        "{output:?}"
    );
    assert!(stderr.contains("Expected: <2>"), "{output:?}");
    assert_eq!(
        fs::read_to_string(root.join("registrations")).unwrap(),
        "registered\n"
    );
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_selection_uses_nearest_configs_defines_flavor_and_goldens() {
    let (dir, sdk) = direct_live_project();
    let root = dir.path();
    let manifest = root.join("pubspec.yaml");
    fs::write(
        &manifest,
        fs::read_to_string(&manifest)
            .unwrap()
            .replace("flutter: {}", "flutter:\n  default-flavor: local"),
    )
    .unwrap();
    fs::create_dir(root.join("test/nested")).unwrap();
    for (folder, marker) in [("test", "top"), ("test/nested", "nested")] {
        fs::write(
            root.join(folder).join("flutter_test_config.dart"),
            format!(
                "import 'dart:async';\n\
                 import 'dart:io';\n\
                 Future<void> testExecutable(FutureOr<void> Function() main) async {{\n\
                   File('config-{marker}').writeAsStringSync('$pid\\n', mode: FileMode.append, flush: true);\n\
                   await main();\n\
                 }}\n",
            ),
        )
        .unwrap();
        fs::write(
            root.join(folder).join("golden_test.dart"),
            format!(
                "import 'dart:io';\n\
                 import 'package:flutter/services.dart';\n\
                 import 'package:flutter/widgets.dart';\n\
                 import 'package:flutter_test/flutter_test.dart';\n\
                 void main() {{\n\
                   File('register-{marker}').writeAsStringSync('registered\\n', mode: FileMode.append, flush: true);\n\
                   const first = String.fromEnvironment('API_VALUE');\n\
                   const second = String.fromEnvironment('SECOND_VALUE');\n\
                   test('case $first', () {{}});\n\
                   test('case $first', () {{}});\n\
                   test('case $first and more', () {{}});\n\
                   test('case $first and more!', () {{}});\n\
                   test('case $second', () {{}}, skip: true);\n\
                   testWidgets('draw {marker} $appFlavor', (tester) async {{\n\
                     expect(const String.fromEnvironment('API_VALUE'), 'a,b=with spaces');\n\
                     expect(appFlavor, File('expected-flavor').readAsStringSync());\n\
                     await tester.pumpWidget(const Center(child: RepaintBoundary(child: SizedBox(width: 10, height: 10))));\n\
                     await expectLater(find.byType(RepaintBoundary).last, matchesGoldenFile('goldens/image.png'));\n\
                   }});\n\
                 }}\n",
            ),
        )
        .unwrap();
    }

    for (iteration, (flavor, option)) in [
        ("local", "--update-goldens"),
        ("explicit", "--flavor=explicit"),
    ]
    .into_iter()
    .enumerate()
    {
        fs::write(root.join("expected-flavor"), flavor).unwrap();
        let result = parity::compare(
            root,
            &sdk,
            flavor,
            &[
                "--dart-define",
                "API_VALUE=a,b=with spaces",
                "--dart-define=SECOND_VALUE=with spaces and more",
                option,
                "test",
                "test/nested",
                "./test/golden_test.dart",
            ],
            if iteration == 0 {
                Execution::COLD
            } else {
                Execution {
                    sdk_probe: "hit",
                    native: "hit",
                    ..Execution::COLD
                }
            },
            |_, _| {},
        );
        assert!(result.direct.status.success(), "{:?}", result.direct);
        assert_eq!(
            result.proof["selected"],
            json!([
                {"path":"test/golden_test.dart", "configuration":"test/flutter_test_config.dart"},
                {"path":"test/nested/golden_test.dart", "configuration":"test/nested/flutter_test_config.dart"},
            ])
        );
        let cases = result.proof["cases"].as_array().unwrap();
        let mut occurrences = BTreeMap::new();
        for row in cases {
            let name = row["name"].to_string();
            for sensitive in ["a,b=with spaces", "and more"] {
                assert!(!name.contains(sensitive), "evidence leaked {name}");
            }
            *occurrences
                .entry((row["outcome"].as_str().unwrap(), name))
                .or_insert(0) += 1;
        }
        let mut counts = occurrences
            .into_iter()
            .map(|((outcome, _), count)| (outcome, count))
            .collect::<Vec<_>>();
        counts.sort_unstable();
        assert_eq!(
            counts,
            [
                ("passed", 1), // Top golden.
                ("passed", 1), // Nested golden.
                ("passed", 2), // First overlapping name, one case per suite.
                ("passed", 2), // Second overlapping name, one case per suite.
                ("passed", 4), // Same name twice per suite.
                ("skipped", 2)
            ]
        );
        assert!(
            !result
                .proof
                .to_string()
                .contains(&format!("draw top {flavor}"))
        );
        for project in [root, result.reference.path()] {
            let main = fs::read_to_string(project.join("config-top")).unwrap();
            let nested = fs::read_to_string(project.join("config-nested")).unwrap();
            assert_eq!(main.lines().count(), iteration + 1);
            assert_eq!(nested.lines().count(), iteration + 1);
            assert_ne!(
                main.lines().last(),
                nested.lines().last(),
                "suites shared a process"
            );
            let registrations = "registered\n".repeat(iteration + 1);
            for marker in ["top", "nested"] {
                assert_eq!(
                    fs::read_to_string(project.join(format!("register-{marker}"))).unwrap(),
                    registrations
                );
            }
        }
        for folder in ["test", "test/nested"] {
            let key = Path::new(folder).join("goldens/image.png");
            let golden = fs::read(root.join(&key)).unwrap();
            assert!(golden.starts_with(b"\x89PNG\r\n\x1a\n"));
            assert_eq!(golden, fs::read(result.reference.path().join(key)).unwrap());
        }
    }
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_filters_full_case_names_before_running_group_hooks() {
    let _fixture = KERNEL_DEPENDENCY_FIXTURES.lock().unwrap();
    let (dir, sdk) = direct_live_project_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let root = dir.path();
    fs::write(
        root.join("test/widget_test.dart"),
        r#"
import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
void main() {
  group('vehicles', () {
    setUpAll(() => File('setup').writeAsStringSync('setup\n', mode: FileMode.append));
    test('[fleet] active car', () {});
    test('[fleet] skipped', () => fail('skip ran'), skip: 'fixture reason');
    test('[fleet] bicycle', () => fail('second regex was ignored'));
    test('active car', () => fail('literal brackets were ignored'));
  });
  group('unselected', () {
    setUpAll(() => fail('unselected setup ran'));
    test('[fleet] active car', () => fail('group was not filtered out'));
  });
}
"#,
    )
    .unwrap();
    let output = parity::compare(
        root,
        &sdk,
        "filters",
        &[
            "test/widget_test.dart",
            "--name",
            r"^vehicles (?=\[fleet\])",
            "--name",
            "car|skipped",
            "--plain-name=[fleet]",
        ],
        Execution::COLD,
        |direct, _| {
            direct.arg("--reporter=expanded");
        },
    )
    .direct;
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("vehicles [fleet] active car"), "{stdout}");
    assert!(stdout.contains("vehicles [fleet] skipped"), "{stdout}");
    assert!(stdout.contains("1 passed, 0 failed, 1 skipped"), "{stdout}");
    assert!(!stdout.contains("bicycle"), "{stdout}");
    assert!(!stdout.contains("unselected"), "{stdout}");

    let skipped = parity::compare(
        root,
        &sdk,
        "skipped",
        &["test/widget_test.dart", "--plain-name", "skipped"],
        Execution::WARM,
        |_, _| {},
    )
    .direct;
    assert!(skipped.status.success(), "{skipped:?}");
    let unmatched = parity::compare(
        root,
        &sdk,
        "unmatched",
        &["test/widget_test.dart", "--plain-name", "no match"],
        Execution::WARM,
        |_, _| {},
    )
    .direct;
    assert_eq!(unmatched.status.code(), Some(79), "{unmatched:?}");
    assert_eq!(
        fs::read_to_string(root.join("setup")).unwrap(),
        "setup\nsetup\n"
    );
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_reports_no_cases_in_a_discovered_suite() {
    let (dir, sdk) = direct_live_project();
    let root = dir.path();
    fs::write(root.join("test/widget_test.dart"), "void main() {}\n").unwrap();

    let output = parity::compare(
        root,
        &sdk,
        "empty-case-suite",
        &["test/widget_test.dart"],
        Execution::COLD,
        |_, _| {},
    )
    .direct;
    assert_eq!(output.status.code(), Some(79), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("No tests were found."), "{stdout}");
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_rejects_invalid_name_regex_before_compiling_the_suite() {
    let (dir, sdk) = direct_live_project();
    let root = dir.path();
    fs::write(
        root.join("test/widget_test.dart"),
        "void main() => missingFunction();\n",
    )
    .unwrap();

    let output = direct_live_command(root, &sdk)
        .args(["--name", "valid", "--name", "["])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(64), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains(r#"Couldn't parse --name "[""#), "{stderr}");
    assert!(!stderr.contains("missingFunction"), "{stderr}");
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_reports_final_outcomes_of_declared_retries_without_suite_replay() {
    let (dir, sdk) = direct_live_project();
    let root = dir.path();
    fs::write(
        root.join("test/widget_test.dart"),
        r#"
import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
void main() {
  final log = File('attempts');
  void record(String event) =>
      log.writeAsStringSync('$event\n', mode: FileMode.append);
  record('registered');
  var attempts = 0;
  test('recovering case', () {
    record('recovering');
    expect(++attempts, 2);
  }, retry: 1);
  test('exhausted case', () {
    record('exhausted');
    fail('still failing');
  }, retry: 1);
}
"#,
    )
    .unwrap();

    let recovered = direct_live_command(root, &sdk)
        .args(["--reporter=expanded", "--plain-name", "recovering case"])
        .output()
        .unwrap();
    assert_eq!(recovered.status.code(), Some(0), "{recovered:?}");
    let stdout = String::from_utf8(recovered.stdout).unwrap();
    assert!(stdout.contains("recovering case: passed"), "{stdout}");
    assert!(stdout.contains("1 passed, 0 failed, 0 skipped"), "{stdout}");

    let exhausted = direct_live_command(root, &sdk)
        .args(["--reporter=expanded", "--plain-name", "exhausted case"])
        .output()
        .unwrap();
    assert_eq!(exhausted.status.code(), Some(1), "{exhausted:?}");
    let stdout = String::from_utf8(exhausted.stdout).unwrap();
    assert!(stdout.contains("exhausted case: failed"), "{stdout}");
    assert!(stdout.contains("0 passed, 1 failed, 0 skipped"), "{stdout}");
    assert!(stdout.contains("0 suite errors"), "{stdout}");
    assert_eq!(
        fs::read_to_string(root.join("attempts")).unwrap(),
        "registered\nrecovering\nrecovering\nregistered\nexhausted\nexhausted\n"
    );
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_reports_runtime_skips_without_losing_other_cases() {
    let (dir, sdk) = direct_live_project();
    fs::write(
        dir.path().join("test/widget_test.dart"),
        "import 'package:flutter_test/flutter_test.dart';\n\
         void main() {\n\
           test('dynamically skipped', () => markTestSkipped('temporary condition'));\n\
           test('independent case', () {});\n\
         }\n",
    )
    .unwrap();
    let output = direct_live_command(dir.path(), &sdk)
        .args(["--reporter", "expanded"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("dynamically skipped: skipped"), "{stdout}");
    assert!(stdout.contains("independent case: passed"), "{stdout}");
    assert!(stdout.contains("1 passed, 0 failed, 1 skipped"), "{stdout}");
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_uses_vm_platform_selection_for_cases_and_groups() {
    let (dir, sdk) = direct_live_project();
    fs::write(
        dir.path().join("test/widget_test.dart"),
        r#"
import 'package:test_api/scaffolding.dart';
void main() {
  group('browser group', () {
    setUpAll(() => throw StateError('browser setup ran'));
    test('browser case', () => throw StateError('browser test ran'));
  }, testOn: 'browser');
  test('vm skipped', () => throw StateError('platform skip ignored'),
      onPlatform: {'vm': const Skip('VM-specific skip')});
  test('vm case', () {}, testOn: 'vm');
  group('parent skipped', () {
    setUpAll(() => throw StateError('a skipped group hook ran'));
    test('child enabled', () {}, skip: false);
  }, skip: true);
}
"#,
    )
    .unwrap();
    let output = direct_live_command(dir.path(), &sdk)
        .args(["--reporter", "expanded"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("vm skipped: skipped"), "{stdout}");
    assert!(stdout.contains("vm case: passed"), "{stdout}");
    assert!(
        stdout.contains("parent skipped child enabled: passed"),
        "{stdout}"
    );
    assert!(!stdout.contains("browser case"), "{stdout}");
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_bundle_matches_flutter_assets_and_fonts() {
    let (dir, sdk) = direct_live_project();
    let root = dir.path();
    // flutter_tools only resolves package directory wildcards from 3.50; the
    // 3.47.9 oracle fails its own build on them, so parity skips the feature there.
    let version: serde_json::Value =
        serde_json::from_slice(&fs::read(sdk.join("bin/cache/flutter.version.json")).unwrap())
            .unwrap();
    let framework = version["frameworkVersion"].as_str().unwrap().split('.');
    let supports_package_wildcards = framework
        .map(|part| part.parse::<u32>().unwrap_or(0))
        .chain([0, 0])
        .collect::<Vec<u32>>()
        >= vec![3, 50];
    let manifest = fs::read_to_string(root.join("pubspec.yaml")).unwrap();
    fs::create_dir_all(root.join("assets/2x")).unwrap();
    fs::create_dir_all(root.join("assets/wide2x")).unwrap();
    fs::create_dir_all(root.join("assets/deep")).unwrap();
    fs::create_dir_all(root.join("assets/literal!/2x")).unwrap();
    fs::create_dir_all(root.join("font_package/lib/public")).unwrap();
    fs::create_dir_all(root.join("font_package/fonts")).unwrap();
    fs::write(
        root.join("font_package/pubspec.yaml"),
        r#"name: font_package
environment:
  sdk: '>=3.4.0 <4.0.0'
flutter:
  assets:
    - package-asset
  fonts:
    - family: Packaged
      fonts:
        - asset: fonts/regular.otf
        - asset: packages/font_package/public/bold.otf
          weight: 900
    - family: EmptyPackageFamily
      fonts: []
  licenses: [extra]
"#,
    )
    .unwrap();
    let material = sdk.join("bin/cache/artifacts/material_fonts/MaterialIcons-Regular.otf");
    for file in [
        "font file.otf",
        "font_package/fonts/regular.otf",
        "font_package/lib/public/bold.otf",
    ] {
        fs::copy(&material, root.join(file)).unwrap();
    }
    for (path, bytes) in [
        ("assets/#bar.txt", "escaped"),
        ("assets/2x/x", "variant"),
        ("assets/wide2x/x", "same scale"),
        ("assets/deep/excluded.txt", "not immediate"),
        ("assets/literal!/asset!", "base spelling"),
        ("assets/literal!/2x/asset!", "variant spelling"),
        ("explicit%name", "map uses literal percent"),
        ("red.txt", "red"),
        ("blue.txt", "blue"),
        ("font_package/package-asset", "dev dependency asset"),
        ("font_package/lib/public/data", "explicit package wildcard"),
        ("font_package/extra", "package additional license"),
        ("LICENSE", "base license"),
        ("NOTICES", "preferred notice"),
        ("extra-license", "additional license text"),
    ] {
        fs::write(root.join(path), bytes).unwrap();
    }
    let package_wildcard = if supports_package_wildcards {
        "    - packages/font_package/public/\n"
    } else {
        ""
    };
    let mut colon_assets = String::new();
    if !cfg!(windows) {
        fs::create_dir(root.join("font_package/lib/2x")).unwrap();
        for (name, declaration) in [
            ("icon:dark.png", "icon:dark.png"),
            ("32:dark.png", "32:dark.png"),
            ("a_b:dark.png", "a_b:dark.png"),
            ("a+b.2-c:dark:more.png", "a+b.2-c:dark:more.png"),
            ("escaped:dark.png", "escaped%3Adark.png"),
        ] {
            fs::write(root.join("font_package/lib").join(name), "colon asset").unwrap();
            fs::write(root.join("font_package/lib/2x").join(name), "colon variant").unwrap();
            colon_assets.push_str(&format!("    - packages/font_package/{declaration}\n"));
        }
    }
    fs::write(
        root.join("pubspec.yaml"),
        manifest
            .replace(
                "dev_dependencies:\n",
                "dev_dependencies:\n  font_package:\n    path: font_package\n",
            )
            .replace(
                "flutter: {}\n",
                &format!(
                    r#"flutter:
  default-flavor: red
  uses-material-design: true
  licenses: [extra-license]
  assets:
    - assets/
    - assets/x
    - assets/literal%21/asset%21
    - path: explicit%name
{package_wildcard}    - path: red.txt
      flavors: [red]
      platforms: [web]
    - path: blue.txt
      flavors: [blue]
    - font file.otf
{colon_assets}  fonts:
    - family: Custom
      fonts:
        - asset: font file.otf
          weight: 700
          style: italic
    - family: EmptyAppFamily
      fonts:
        - weight: 400
  deferred-components:
    - name: deferred_fonts
      assets:
        - path: font file.otf
          transformers: [{{package: never_run}}]
"#
                ),
            ),
    )
    .unwrap();
    let flutter = sdk.join(if cfg!(windows) {
        "bin/flutter.bat"
    } else {
        "bin/flutter"
    });
    let setup = Command::new(&flutter)
        .current_dir(root)
        .args(["pub", "get", "--offline"])
        .output()
        .unwrap();
    assert!(setup.status.success(), "{setup:?}");
    fs::write(
        root.join("test/widget_test.dart"),
        r#"
import 'dart:io';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  test('loads Test Bundle', () async {
    expect(await rootBundle.loadString('assets/#bar.txt'), 'escaped');
    expect(await rootBundle.loadString('assets/2x/x'), 'variant');
    expect(await rootBundle.loadString('assets/literal!/asset!'), 'base spelling');
    expect(await rootBundle.loadString('assets/literal!/2x/asset!'), 'variant spelling');
    expect(await rootBundle.loadString('explicit%name'), 'map uses literal percent');
    const flavor = String.fromEnvironment('FLUTTER_APP_FLAVOR');
    expect(await rootBundle.loadString('$flavor.txt'), flavor);
    expect(await rootBundle.loadString('packages/font_package/package-asset'), 'dev dependency asset');
    expect(await rootBundle.loadString('packages/font_package/public/data'), 'explicit package wildcard');
    if (!Platform.isWindows) {
      expect(await rootBundle.loadString('packages/font_package/icon:dark.png'), 'colon asset');
      const variants = {
        'packages/font_package/icon:dark.png': '2x/icon:dark.png',
        'packages/font_package/32:dark.png': 'packages/font_package/2x/32:dark.png',
        'packages/font_package/a_b:dark.png': 'packages/font_package/2x/a_b:dark.png',
        'packages/font_package/a+b.2-c:dark:more.png': '2x/a+b.2-c:dark:more.png',
        'packages/font_package/escaped:dark.png': 'packages/font_package/2x/escaped:dark.png',
      };
      final manifest = await AssetManifest.loadFromAssetBundle(rootBundle);
      for (final entry in variants.entries) {
        expect(manifest.getAssetVariants(entry.key)!.map((variant) => variant.key), contains(entry.value));
        expect(await rootBundle.loadString(entry.value), 'colon variant');
      }
    }
    final custom = FontLoader('Custom')..addFont(rootBundle.load('font file.otf'));
    final packaged = FontLoader('packages/font_package/Packaged')
        ..addFont(rootBundle.load('packages/font_package/fonts/regular.otf'))
        ..addFont(rootBundle.load('packages/font_package/public/bold.otf'));
    await custom.load();
    await packaged.load();
    final dir = Platform.environment['UNIT_TEST_ASSETS']!;
    for (final key in ['AssetManifest.bin', 'FontManifest.json', 'NOTICES.Z']) {
      File('$dir/$key').copySync('${Platform.environment['BUNDLE_CAPTURE']!}/$key');
    }
    if (!Platform.isWindows) {
      expect(File('$dir/2x/icon:dark.png').readAsStringSync(), 'colon variant');
    }
    expect(File('$dir/assets/%23bar.txt').existsSync(), true);
    expect(File('$dir/assets/deep/excluded.txt').existsSync(), false);
    expect(File('$dir/${flavor == 'blue' ? 'red' : 'blue'}.txt').existsSync(), false);
    expect(File('$dir/fonts/MaterialIcons-Regular.otf').lengthSync(), greaterThan(0));
  });
}
"#,
    )
    .unwrap();
    if !supports_package_wildcards {
        let dart = root.join("test/widget_test.dart");
        fs::write(
            &dart,
            fs::read_to_string(&dart).unwrap().replace(
                "    expect(await rootBundle.loadString('packages/font_package/public/data'), \
                 'explicit package wildcard');\n",
                "",
            ),
        )
        .unwrap();
    }
    let stock = root.join("stock");
    let direct = root.join("direct");
    fs::create_dir(&stock).unwrap();
    fs::create_dir(&direct).unwrap();
    let run = parity::compare(
        root,
        &sdk,
        "assets-default",
        &["test/widget_test.dart"],
        Execution::COLD,
        |flux, flutter| {
            flux.env("BUNDLE_CAPTURE", &direct);
            flutter.env("BUNDLE_CAPTURE", &stock);
        },
    )
    .direct;
    assert!(run.status.success(), "{run:?}");
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("direct Flutter execution (stateless)"),
        "{run:?}"
    );
    assert!(!root.join("build").exists());
    for key in ["AssetManifest.bin", "FontManifest.json"] {
        assert_eq!(
            fs::read(direct.join(key)).unwrap(),
            fs::read(stock.join(key)).unwrap(),
            "{key}"
        );
    }
    let notices = |dir: &Path| {
        let mut text = String::new();
        std::io::Read::read_to_string(
            &mut flate2::read::GzDecoder::new(fs::File::open(dir.join("NOTICES.Z")).unwrap()),
            &mut text,
        )
        .unwrap();
        text
    };
    let text = notices(&direct);
    assert_eq!(text, notices(&stock));
    assert!(text.contains("example\n\npreferred notice"));
    assert!(text.ends_with("additional license text\n--------------------------------------------------------------------------------\npackage additional license"));
    assert!(!text.contains("base license"));

    let blue = parity::compare(
        root,
        &sdk,
        "assets-explicit",
        &["test/widget_test.dart", "--flavor", "blue"],
        Execution {
            sdk_probe: "hit",
            native: "hit",
            ..Execution::COLD
        },
        |flux, flutter| {
            flux.env("BUNDLE_CAPTURE", &direct);
            flutter.env("BUNDLE_CAPTURE", &stock);
        },
    )
    .direct;
    assert!(blue.status.success(), "{blue:?}");
    assert!(
        String::from_utf8_lossy(&blue.stderr).contains("direct Flutter execution"),
        "{blue:?}"
    );
    assert_eq!(
        fs::read(direct.join("AssetManifest.bin")).unwrap(),
        fs::read(stock.join("AssetManifest.bin")).unwrap()
    );
}

const SHADER_SOURCE: &str = "#version 460 core\n\
    #include <flutter/runtime_effect.glsl>\n\
    out vec4 fragColor;\n\
    void main() { fragColor = vec4(0.25, 0.5, 0.75, 1.0); }\n";

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_shaders_match_flutter_at_framework_project_and_package_keys() {
    let _fixture = KERNEL_DEPENDENCY_FIXTURES.lock().unwrap();
    let (dir, sdk) = direct_live_project_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let root = dir.path();
    let stock = root.join("stock-shaders");
    let direct = root.join("direct-shaders");
    let package = root.join("shader_package");
    fs::create_dir_all(package.join("lib/shaders")).unwrap();
    fs::create_dir_all(root.join("shaders/includes")).unwrap();
    fs::write(
        package.join("pubspec.yaml"),
        "name: shader_package\nenvironment:\n  sdk: '>=3.4.0 <4.0.0'\n\
         flutter:\n  shaders: [packages/shader_package/shaders/color.frag]\n",
    )
    .unwrap();
    fs::write(
        package.join("lib/shaders/color.frag"),
        SHADER_SOURCE.replace("0.25", "0.75"),
    )
    .unwrap();
    fs::write(
        root.join("shaders/color.frag"),
        SHADER_SOURCE
            .replace("out vec4", "#include \"shared.glsl\"\nout vec4")
            .replace("0.25", "COLOR"),
    )
    .unwrap();
    fs::write(
        root.join("shaders/shared.glsl"),
        "#include <includes/color.glsl>\n",
    )
    .unwrap();
    fs::write(
        root.join("shaders/includes/color.glsl"),
        "#define COLOR 0.25\n",
    )
    .unwrap();
    let manifest = root.join("pubspec.yaml");
    let source = fs::read_to_string(&manifest).unwrap();
    fs::write(
        manifest,
        source
            .replace(
                "dev_dependencies:\n",
                "dev_dependencies:\n  shader_package:\n    path: shader_package\n",
            )
            .replace(
                "flutter: {}\n",
                "flutter:\n  shaders: [shaders/color.frag]\n",
            ),
    )
    .unwrap();
    fs::write(
        root.join("test/widget_test.dart"),
        r#"
import 'dart:io';
import 'dart:ui' as ui;
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  test('framework, project and package shaders are loadable', () async {
    final keys = [
      'shaders/ink_sparkle.frag',
      'shaders/stretch_effect.frag',
      'shaders/color.frag',
      'packages/shader_package/shaders/color.frag',
    ];
    expect((await AssetManifest.loadFromAssetBundle(rootBundle)).listAssets(),
        unorderedEquals(keys.skip(2)));
    final destination = Directory(Platform.environment['SHADER_CAPTURE']!)
      ..createSync();
    for (final (index, key) in keys.indexed) {
      final data = await rootBundle.load(key);
      await ui.FragmentProgram.fromAsset(key);
      File('${destination.path}/$index').writeAsBytesSync(
          data.buffer.asUint8List(data.offsetInBytes, data.lengthInBytes));
    }
  });
}
"#,
    )
    .unwrap();

    let flutter = sdk.join(if cfg!(windows) {
        "bin/flutter.bat"
    } else {
        "bin/flutter"
    });
    let setup = Command::new(&flutter)
        .current_dir(root)
        .args(["pub", "get", "--offline"])
        .output()
        .unwrap();
    assert!(setup.status.success(), "{setup:?}");
    let compare = |name, execution| {
        parity::compare(
            root,
            &sdk,
            name,
            &["test/widget_test.dart"],
            execution,
            |flux, flutter| {
                flux.env("SHADER_CAPTURE", &direct);
                flutter.env("SHADER_CAPTURE", &stock);
            },
        )
    };
    let run = compare("shaders-cold", Execution::COLD).direct;
    assert!(run.status.success(), "{run:?}");
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("direct Flutter execution"),
        "{run:?}"
    );
    assert!(!root.join("build/unit_test_assets").exists());
    for index in ["0", "1", "2", "3"] {
        let bytes = fs::read(direct.join(index)).unwrap();
        assert_eq!(bytes.get(4..8), Some(b"IPLR".as_slice()));
        assert!(
            bytes == fs::read(stock.join(index)).unwrap(),
            "shader {index}"
        );
    }
    let original = fs::read(direct.join("2")).unwrap();
    let warm = compare("shaders-warm", Execution::WARM);
    assert!(warm.direct.status.success(), "{:?}", warm.direct);

    fs::create_dir(root.join("includes")).unwrap();
    fs::write(root.join("includes/color.glsl"), "#define COLOR 0.50\n").unwrap();
    // The independent Flutter workspace avoids its cached transitive includes.
    let shadowed = compare(
        "shaders-edited",
        Execution {
            bundle: "miss",
            ..Execution::WARM
        },
    )
    .direct;
    assert!(shadowed.status.success(), "{shadowed:?}");
    let updated = fs::read(direct.join("2")).unwrap();
    assert!(
        updated != original,
        "the project include did not shadow its counterpart"
    );
    assert!(
        updated == fs::read(stock.join("2")).unwrap(),
        "shadowed shader differs from Flutter"
    );
}

fn direct_live_project() -> (tempfile::TempDir, std::path::PathBuf) {
    direct_live_project_in(&std::env::temp_dir())
}

fn direct_live_project_in(parent: &Path) -> (tempfile::TempDir, std::path::PathBuf) {
    let sdk = std::path::PathBuf::from(std::env::var_os("FLUTTER_ROOT").expect("set FLUTTER_ROOT"));
    let dir = tempfile::Builder::new()
        .prefix("flux live suite ")
        .tempdir_in(parent)
        .unwrap();
    let root = dir.path();
    fs::create_dir(root.join("test")).unwrap();
    let protocol = live::dependencies(&sdk, &["meta", "stack_trace"]);
    fs::write(
        root.join("pubspec.yaml"),
        format!(
            "name: example\nenvironment:\n  sdk: '>=3.4.0 <4.0.0'\n\
             dependencies:\n  flutter:\n    sdk: flutter\n\
             dev_dependencies:\n  flutter_test:\n    sdk: flutter\n\
             {protocol}flutter: {{}}\n"
        ),
    )
    .unwrap();
    let setup = Command::new(sdk.join(if cfg!(windows) {
        "bin/flutter.bat"
    } else {
        "bin/flutter"
    }))
    .current_dir(root)
    .args(["pub", "get", "--offline"])
    .output()
    .unwrap();
    assert!(setup.status.success(), "{setup:?}");
    (dir, sdk)
}

fn direct_live_command(root: &Path, sdk: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
    command
        .env("FLUTTER_ROOT", sdk)
        .env("XDG_CACHE_HOME", root.join("flux-cache"))
        .env("CI", "true")
        .arg("-C")
        .arg(root)
        .args(["-v", "test", "test/widget_test.dart"]);
    command
}

// Keep fixture creation and cleanup from changing the dependency ancestry of another compile.
static KERNEL_DEPENDENCY_FIXTURES: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct DirectSdk {
    _dir: tempfile::TempDir,
    sdk: std::path::PathBuf,
    icu: std::path::PathBuf,
    root: std::path::PathBuf,
    record: std::path::PathBuf,
}

impl DirectSdk {
    fn new() -> Self {
        Self::new_in(&std::env::temp_dir())
    }

    fn new_in(parent: &Path) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("flux fake sdk ")
            .tempdir_in(parent)
            .unwrap();
        let executable = dir
            .path()
            .join(format!("fake-sdk{}", std::env::consts::EXE_SUFFIX));
        let result = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .arg("--edition=2024")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/flutter_runner/sdk.rs"
            ))
            .arg("-o")
            .arg(&executable)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        let sdk = dir.path().join("sdk");
        let root = dir.path().join("app");
        // Creating sidecars must not change a source directory or any of its ancestors.
        let control = dir.path().join("control");
        fs::create_dir(&control).unwrap();
        let record = control.join("launches");
        fs::create_dir_all(root.join("test")).unwrap();
        fs::write(root.join("test/widget_test.dart"), "void main() {}\n").unwrap();
        fs::write(
            root.join("pubspec.yaml"),
            "name: example\nflutter: {}\ndev_dependencies:\n  flutter_test:\n    sdk: flutter\n",
        )
        .unwrap();
        let flutter_test = sdk.join("packages/flutter_test");
        fs::create_dir_all(&flutter_test).unwrap();
        fs::write(flutter_test.join("pubspec.yaml"),
            "name: flutter_test\ndependencies:\n  stack_trace: any\n  stream_channel: any\n  test_api: any\n").unwrap();
        let protocol = ["stack_trace", "stream_channel", "test_api"];
        sdk_metadata(
            &root,
            &[],
            &["flutter_test"],
            &[
                ("flutter_test", "../sdk/packages/flutter_test", &protocol),
                ("stack_trace", "../sdk/packages/stack_trace", &[]),
                ("stream_channel", "../sdk/packages/stream_channel", &[]),
                ("test_api", "../sdk/packages/test_api", &[]),
            ],
        );
        let tools_config = sdk.join("packages/flutter_tools/.dart_tool");
        fs::create_dir_all(&tools_config).unwrap();
        let locations: Vec<_> = protocol.map(|name| {
            let lib = sdk.join("packages").join(name).join("lib");
            fs::create_dir_all(&lib).unwrap();
            fs::write(lib.join("fixture.dart"), "// a protocol package fixture").unwrap();
            json!({"name":name, "rootUri":format!("../../{name}/"), "packageUri":"lib/", "languageVersion":"3.4"})
        }).into_iter().collect();
        fs::write(
            tools_config.join("package_config.json"),
            json!({"configVersion":2,"packages":locations}).to_string(),
        )
        .unwrap();

        let host = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", _) => "darwin-x64",
            ("linux", "x86_64") => "linux-x64",
            ("linux", "aarch64") => "linux-arm64",
            ("linux", "riscv64") => "linux-riscv64",
            ("windows", "x86_64") => "windows-x64",
            ("windows", "aarch64") => "windows-arm64",
            host => panic!("unsupported fake SDK host: {host:?}"),
        };
        let cache = sdk.join("bin/cache");
        let dart = cache.join("dart-sdk");
        let engine = cache.join("artifacts/engine");
        let patched = engine.join("common/flutter_patched_sdk");
        let platform = engine.join(host);
        for path in [
            dart.join("bin/snapshots"),
            patched.clone(),
            platform.clone(),
        ] {
            fs::create_dir_all(path).unwrap();
        }
        let suffix = std::env::consts::EXE_SUFFIX;
        let tester = platform.join(format!("flutter_tester{suffix}"));
        fs::copy(&executable, &tester).unwrap();
        fs::copy(
            &executable,
            dart.join(format!("bin/dartaotruntime{suffix}")),
        )
        .unwrap();
        fs::write(dart.join(format!("bin/dart{suffix}")), "bundled Dart").unwrap();
        fs::write(dart.join("version"), "3.4.0").unwrap();
        fs::write(
            dart.join("bin/snapshots/frontend_server_aot.dart.snapshot"),
            "snapshot",
        )
        .unwrap();
        fs::write(patched.join("platform_strong.dill"), "patched SDK").unwrap();
        fs::write(patched.join("vm_outline_strong.dill"), "outline").unwrap();
        let icu = platform.join("icudtl.dat");
        fs::write(&icu, "ICU data").unwrap();
        fs::write(cache.join("flutter.version.json"), json!({
            "frameworkVersion":"3.50.4","channel":"stable","repositoryUrl":"https://example.invalid/flutter",
            "frameworkRevision":"abcdefabcdef","engineRevision":"123456123456","dartSdkVersion":"3.4.0"
        }).to_string()).unwrap();
        fake_flutter(&sdk.join("bin"));
        Self {
            _dir: dir,
            sdk,
            icu,
            root,
            record,
        }
    }

    fn command(&self) -> Command {
        let mut command = flux(&self.root);
        command
            .env("FLUTTER_ROOT", &self.sdk)
            .env("FAKE_SDK_RECORD", &self.record)
            .env(
                "FAKE_SDK_DELEGATION",
                self.record.with_extension("delegations"),
            )
            .arg("test/widget_test.dart")
            .arg("-v");
        command
    }

    fn shader_compiler(&self) -> std::path::PathBuf {
        let host = self.icu.parent().unwrap();
        let suffix = std::env::consts::EXE_SUFFIX;
        let compiler = host.join(format!("impellerc{suffix}"));
        fs::copy(host.join(format!("flutter_tester{suffix}")), &compiler).unwrap();
        fs::create_dir(host.join("shader_lib")).unwrap();
        compiler
    }

    fn launches(&self) -> String {
        fs::read_to_string(&self.record).unwrap_or_default()
    }

    fn delegations(&self) -> usize {
        match fs::read_to_string(self.record.with_extension("delegations")) {
            Ok(log) => log.lines().count(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(error) => panic!("reading Flutter delegation markers: {error}"),
        }
    }
}

fn assert_clean_refuses(root: &Path) {
    let graph = root.join(".dart_tool/package_graph.json");
    let before = fs::read(&graph).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_flux"))
        .arg("-C")
        .arg(root)
        .args(["clean", "--all"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("active"),
        "{result:?}"
    );
    assert_eq!(fs::read(graph).unwrap(), before);
}

#[test]
fn direct_shaders_delegate_for_tool_incompatibility_but_not_invalid_source() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let compiler = sdk.shader_compiler();
    fs::write(
        sdk.root.join("pubspec.yaml"),
        "name: example\ndev_dependencies:\n  flutter_test:\n    sdk: flutter\n\
         flutter:\n  shaders: [color.frag]\n",
    )
    .unwrap();
    let shader = sdk.root.join("color.frag");
    fs::write(&shader, "valid project shader").unwrap();

    let run = |mode| {
        sdk.command()
            .env("FAKE_SHADER_MODE", mode)
            .env("FAKE_SDK_BUNDLE_CAPTURE", sdk.root.join("bundle-capture"))
            .output()
            .unwrap()
    };
    for mode in ["reject-iplr", "bad-iplr", "stall-probe"] {
        let output = run(mode);
        assert_eq!(output.status.code(), Some(7), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .collect::<Vec<_>>(),
            ["test", "--no-pub", "test/widget_test.dart"]
        );
    }
    let launches = sdk.launches();
    assert_eq!(launches.matches("shader-probe\n").count(), 3);
    assert!(
        !launches.contains("shader-sksl") && !launches.contains("suite-worker"),
        "{launches}"
    );

    let good = run("");
    assert!(good.status.success(), "{good:?}");
    let warm = run("reject-iplr");
    assert!(warm.status.success(), "{warm:?}");
    assert_eq!(sdk.launches().matches("shader-probe\n").count(), 4);

    fs::write(&shader, "#error invalid project shader").unwrap();
    let invalid = run("");
    assert_eq!(invalid.status.code(), Some(1), "{invalid:?}");
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("invalid project shader"),
        "{invalid:?}"
    );
    assert_eq!(sdk.launches().matches("suite-worker\n").count(), 2);

    // A still-present artifact with different bytes cannot reuse the admission result.
    fs::write(compiler, "broken SDK binary").unwrap();
    let broken_tool = run("");
    assert_eq!(broken_tool.status.code(), Some(7), "{broken_tool:?}");
}

#[cfg(unix)]
#[test]
fn direct_shaders_use_the_next_include_if_the_first_is_unreadable() {
    use std::os::unix::fs::PermissionsExt;

    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let compiler = sdk.shader_compiler();
    let unreadable = sdk.root.join("color.glsl");
    fs::write(&unreadable, "unreadable shadow").unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    // A privileged user can still open mode-000 files and cannot exercise this case.
    if fs::File::open(&unreadable).is_ok() {
        return;
    }
    fs::write(
        compiler.with_file_name("shader_lib").join("color.glsl"),
        "SDK color",
    )
    .unwrap();
    fs::write(sdk.root.join("color.frag"), "#include <color.glsl>\n").unwrap();
    fs::write(
        sdk.root.join("pubspec.yaml"),
        "name: example\ndev_dependencies:\n  flutter_test:\n    sdk: flutter\n\
         flutter:\n  shaders: [color.frag]\n",
    )
    .unwrap();
    let capture = sdk.root.join("bundle-capture");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let child = sdk
        .command()
        .env("FAKE_SDK_BUNDLE_CAPTURE", &capture)
        .env(
            "FAKE_SDK_BUNDLE_READER",
            listener.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let Some(reader) = accept_runner_barrier(&listener) else {
        let output = child.wait_with_output().unwrap();
        panic!("worker did not open the bundle: {output:?}");
    };
    let bundle = std::path::PathBuf::from(fs::read_to_string(capture).unwrap());
    let shader = fs::read(bundle.join("color.frag"));
    drop(reader);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(shader.unwrap(), b"\x08\0\0\0IPLRsksl SDK color");
    assert!(
        !bundle.exists(),
        "uncertain shader inputs must not be published"
    );
}

#[test]
fn direct_shaders_retry_admission_and_compilation_without_sksl() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    sdk.shader_compiler();
    fs::write(
        sdk.root.join("pubspec.yaml"),
        "name: example\ndev_dependencies:\n  flutter_test:\n    sdk: flutter\n\
         flutter:\n  shaders: [color.frag]\n",
    )
    .unwrap();
    fs::write(sdk.root.join("color.frag"), "shader source").unwrap();

    let capture = sdk.root.join("bundle-capture");
    let invoke = |mode: &str| {
        sdk.command()
            .env("FAKE_SDK_BUNDLE_CAPTURE", &capture)
            .env("FAKE_SHADER_MODE", mode)
            .arg("--no-cache")
            .output()
            .unwrap()
    };
    let recovered = invoke("retry");
    assert!(recovered.status.success(), "{recovered:?}");
    let stderr = String::from_utf8_lossy(&recovered.stderr);
    assert!(
        stderr.matches("warning:").count() == 1
            && stderr.contains("first SkSL error")
            && !stderr.contains("probe SkSL error"),
        "{stderr}"
    );
    let bundle = std::path::PathBuf::from(fs::read_to_string(&capture).unwrap());
    assert_eq!(
        fs::read(bundle.join("color.frag")).unwrap(),
        b"\x08\0\0\0IPLRvulkan shader source"
    );
    assert!(!bundle.join("color.frag.spirv").exists());

    let failed = invoke("fail");
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(
        stderr.contains("second Vulkan error") && !stderr.contains("warning:"),
        "{stderr}"
    );
    assert_eq!(
        sdk.launches()
            .lines()
            .filter(|line| matches!(*line, "shader-sksl" | "shader-vulkan" | "suite-worker"))
            .collect::<Vec<_>>(),
        [
            "shader-sksl",
            "shader-vulkan",
            "suite-worker",
            "shader-sksl",
            "shader-vulkan"
        ]
    );
    assert_eq!(
        fs::read(bundle.join("color.frag")).unwrap(),
        b"\x08\0\0\0IPLRvulkan shader source"
    );
}

#[test]
fn direct_shaders_reuse_only_while_transitive_includes_and_precedence_match() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let compiler = sdk.shader_compiler();
    let library = compiler.with_file_name("shader_lib");
    let shader_dir = sdk.root.join("paths with spaces");
    fs::create_dir(&shader_dir).unwrap();
    fs::write(
        sdk.root.join("pubspec.yaml"),
        "name: example\ndev_dependencies:\n  flutter_test:\n    sdk: flutter\n\
         flutter:\n  assets: [ordinary]\n  shaders:\n    - path: paths with spaces/color.frag\n    - static.frag\n",
    )
    .unwrap();
    fs::write(sdk.root.join("ordinary"), "first").unwrap();
    fs::write(sdk.root.join("static.frag"), "unrelated").unwrap();
    fs::write(shader_dir.join("color.frag"), "#include <shared.glsl>\n").unwrap();
    fs::write(
        shader_dir.join("shared.glsl"),
        "#include <transitive.glsl>\n",
    )
    .unwrap();
    let original = library.join("transitive.glsl");
    fs::write(&original, "library").unwrap();

    let capture = sdk.root.join("bundle-capture");
    let run = |args: &[&str]| {
        let output = sdk
            .command()
            .env("FAKE_SDK_BUNDLE_CAPTURE", &capture)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        std::path::PathBuf::from(fs::read_to_string(&capture).unwrap())
    };
    let compilations = || {
        sdk.launches()
            .lines()
            .filter(|line| *line == "shader-sksl")
            .count()
    };
    let key = "paths%20with%20spaces/color.frag";
    let first = run(&[]);
    assert_eq!(
        fs::read(first.join(key)).unwrap(),
        b"\x08\0\0\0IPLRsksl library"
    );
    assert_eq!(compilations(), 2);
    assert_eq!(run(&[]), first);
    assert_eq!(compilations(), 2, "warm run recompiled a shader");

    let mtime = fs::metadata(&original).unwrap().modified().unwrap();
    fs::write(&original, "changed").unwrap();
    fs::File::options()
        .write(true)
        .open(&original)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    let changed = run(&[]);
    assert_eq!(
        fs::read(changed.join(key)).unwrap(),
        b"\x08\0\0\0IPLRsksl changed"
    );
    assert_eq!(compilations(), 3);

    fs::write(shader_dir.join("transitive.glsl"), "parent").unwrap();
    let shadow = run(&[]);
    assert_eq!(
        fs::read(shadow.join(key)).unwrap(),
        b"\x08\0\0\0IPLRsksl parent"
    );
    assert_eq!(compilations(), 4);
    fs::write(sdk.root.join("transitive.glsl"), "working directory").unwrap();
    let shadow = run(&[]);
    assert_eq!(
        fs::read(shadow.join(key)).unwrap(),
        b"\x08\0\0\0IPLRsksl working directory"
    );
    assert_eq!(compilations(), 5);

    fs::write(sdk.root.join("ordinary"), "second").unwrap();
    let assets_changed = run(&[]);
    assert_eq!(
        fs::read(assets_changed.join("ordinary")).unwrap(),
        b"second"
    );
    assert_eq!(compilations(), 5);
    fs::write(assets_changed.join(key), "corrupt").unwrap();
    let repaired = run(&[]);
    assert_eq!(
        fs::read(repaired.join(key)).unwrap(),
        b"\x08\0\0\0IPLRsksl working directory"
    );
    assert_eq!(compilations(), 6);
    let refreshed = run(&["--no-cache"]);
    assert_ne!(refreshed, repaired);
    assert_eq!(compilations(), 8);
}

#[test]
fn direct_shaders_reject_a_generation_if_reused_inputs_change_during_compilation() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    sdk.shader_compiler();
    fs::write(
        sdk.root.join("pubspec.yaml"),
        "name: example\ndev_dependencies:\n  flutter_test:\n    sdk: flutter\n\
         flutter:\n  shaders: [color.frag, static.frag]\n",
    )
    .unwrap();
    let color = sdk.root.join("color.frag");
    let stable = sdk.root.join("static.frag");
    fs::write(&color, "old color").unwrap();
    fs::write(&stable, "old stable").unwrap();

    let capture = sdk.root.join("bundle-capture");
    let command = || {
        let mut command = sdk.command();
        command.env("FAKE_SDK_BUNDLE_CAPTURE", &capture);
        command
    };
    let first = command().output().unwrap();
    assert!(first.status.success(), "{first:?}");
    let bundle = std::path::PathBuf::from(fs::read_to_string(&capture).unwrap());
    fs::write(&color, "new color").unwrap();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let child = command()
        .env(
            "FAKE_SHADER_BARRIER",
            listener.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let connection = accept_runner_barrier(&listener);
    let Some(connection) = connection else {
        drop(listener);
        let output = child.wait_with_output().unwrap();
        panic!("shader compiler did not enter the process barrier: {output:?}");
    };
    fs::write(&stable, "new stable").unwrap();
    drop(connection);
    drop(listener);

    let failed = child.wait_with_output().unwrap();
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    assert!(
        String::from_utf8_lossy(&failed.stderr)
            .contains("asset changed while building \"bundle/static.frag\""),
        "{failed:?}"
    );
    assert_eq!(
        sdk.launches()
            .lines()
            .filter(|line| *line == "suite-worker")
            .count(),
        1
    );
    assert_eq!(
        fs::read(bundle.join("static.frag")).unwrap(),
        b"\x08\0\0\0IPLRsksl old stable"
    );
}

#[test]
fn direct_bundle_cache_refreshes_membership_and_repairs_corruption() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    fs::create_dir(sdk.root.join("assets")).unwrap();
    let declaration = |value| {
        fs::write(
            sdk.root.join("pubspec.yaml"),
            format!("name: example\ndev_dependencies:\n  flutter_test:\n    sdk: flutter\nflutter:\n  assets: [{value}]\n"),
        )
        .unwrap();
    };
    declaration("assets/");
    let source = sdk.root.join("assets/a");
    fs::write(&source, "aaa").unwrap();
    fs::write(sdk.root.join("assets/unchanged"), "same").unwrap();
    let capture = sdk.root.join("bundle-capture");
    let invoke = |args: &[&str]| {
        sdk.command()
            .env("FAKE_SDK_BUNDLE_CAPTURE", &capture)
            .args(args)
            .output()
            .unwrap()
    };
    let run = |args: &[&str]| {
        let output = invoke(args);
        assert!(output.status.success(), "{output:?}");
        std::path::PathBuf::from(fs::read_to_string(&capture).unwrap())
    };
    let first = run(&[]);
    assert_eq!(fs::read(first.join("assets/a")).unwrap(), b"aaa");
    let stable_time = fs::metadata(first.join("assets/unchanged"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(run(&[]), first);

    let modified = fs::metadata(&source).unwrap().modified().unwrap();
    fs::write(&source, "bbb").unwrap();
    fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    fs::write(sdk.root.join("assets/b"), "new").unwrap();
    let changed = run(&[]);
    assert_ne!(changed, first);
    assert_eq!(fs::read(changed.join("assets/a")).unwrap(), b"bbb");
    assert_eq!(fs::read(changed.join("assets/b")).unwrap(), b"new");
    assert_eq!(
        fs::metadata(changed.join("assets/unchanged"))
            .unwrap()
            .modified()
            .unwrap(),
        stable_time
    );
    assert!(!first.exists(), "retired unpinned bundle was retained");

    fs::remove_file(&source).unwrap();
    fs::write(changed.join("assets/b"), "bad").unwrap();
    let repaired = run(&[]);
    assert!(!repaired.join("assets/a").exists());
    assert_eq!(fs::read(repaired.join("assets/b")).unwrap(), b"new");
    fs::remove_file(repaired.join("AssetManifest.bin")).unwrap();
    let repaired = run(&[]);
    assert!(repaired.join("AssetManifest.bin").is_file());

    declaration("missing");
    let failed = invoke(&["--no-cache"]);
    assert!(!failed.status.success(), "{failed:?}");
    assert_eq!(fs::read(repaired.join("assets/b")).unwrap(), b"new");
    declaration("assets/");
    assert_eq!(run(&[]), repaired);
    let rebuilt = run(&["--no-cache"]);
    assert_ne!(rebuilt, repaired);
    assert_eq!(run(&[]), rebuilt);
}

#[test]
fn direct_bundle_and_kernel_prepare_concurrently_and_workers_wait_for_both() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let _fixture = KERNEL_DEPENDENCY_FIXTURES.lock().unwrap();
    let sdk = DirectSdk::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let dependency = url::Url::from_file_path(sdk.root.join("test/widget_test.dart")).unwrap();
    let capture = sdk.root.join("bundle-capture");
    let command = || {
        let mut command = sdk.command();
        command
            .env("FAKE_SDK_BUNDLE_CAPTURE", &capture)
            .env("FAKE_SDK_DEPENDENCY", dependency.as_str());
        command
    };
    let cold = command().output().unwrap();
    assert!(cold.status.success(), "{cold:?}");
    let first = std::path::PathBuf::from(fs::read_to_string(&capture).unwrap());
    let generation = first.parent().unwrap();
    let cache = generation.parent().unwrap();
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .open(cache.join("writer.lock"))
        .unwrap();
    lock.lock().unwrap();
    fs::write(
        sdk.root.join("pubspec.yaml"),
        "name: example\ndev_dependencies:\n  flutter_test:\n    sdk: flutter\nflutter:\n  assets: [fresh]\n",
    )
    .unwrap();
    fs::write(sdk.root.join("fresh"), "ready").unwrap();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let child = command()
        .env(
            "FAKE_SDK_COMPILER_BARRIER",
            listener.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let connection = accept_runner_barrier(&listener);
    drop(lock);
    let Some(connection) = connection else {
        drop(listener);
        let output = child.wait_with_output().unwrap();
        panic!("compiler did not start while bundle publication was blocked: {output:?}");
    };
    let published = wait_runner_condition(|| {
        fs::read_to_string(cache.join("current"))
            .ok()
            .is_some_and(|name| {
                Some(name.as_str()) != generation.file_name().and_then(|name| name.to_str())
            })
    });
    assert_clean_refuses(&sdk.root);
    let workers_before_kernel = sdk
        .launches()
        .lines()
        .filter(|line| *line == "suite-worker")
        .count();
    drop(connection);
    drop(listener);
    let output = child.wait_with_output().unwrap();
    assert!(
        published,
        "bundle did not finish while compilation was blocked"
    );
    assert_eq!(workers_before_kernel, 1, "worker started without a kernel");
    assert!(output.status.success(), "{output:?}");
    let bundle = std::path::PathBuf::from(fs::read_to_string(&capture).unwrap());
    assert_eq!(fs::read(bundle.join("fresh")).unwrap(), b"ready");

    let warm = command().output().unwrap();
    assert!(warm.status.success(), "{warm:?}");
    let stderr = String::from_utf8_lossy(&warm.stderr);
    assert!(
        stderr.contains("Flutter kernel cache hit")
            && stderr.contains("Flutter Test Bundle cache hit"),
        "overlapping preparation: {output:?}\nwarm run: {warm:?}"
    );
    assert_eq!(
        fs::read_to_string(&capture).unwrap(),
        bundle.to_str().unwrap()
    );

    let lock = fs::File::options()
        .read(true)
        .write(true)
        .open(cache.join("writer.lock"))
        .unwrap();
    lock.lock().unwrap();
    // Change the pubspec so this failure exercises a real compile even with kernel reuse.
    let mut pubspec = fs::OpenOptions::new()
        .append(true)
        .open(sdk.root.join("pubspec.yaml"))
        .unwrap();
    writeln!(pubspec, "# force a new Test Bootstrap input").unwrap();
    let mut failed = command()
        .env("FAKE_SDK_MODE", "application-compile-error")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let cancelled = wait_runner_condition(|| failed.try_wait().unwrap().is_some());
    drop(lock);
    let output = failed.wait_with_output().unwrap();
    assert!(
        cancelled,
        "fatal compile did not interrupt the bundle lock wait"
    );
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("fixture application diagnostic"),
        "{output:?}"
    );
    assert_eq!(
        sdk.launches()
            .lines()
            .filter(|line| *line == "suite-worker")
            .count(),
        3
    );
}

#[test]
fn direct_bundle_fallback_does_not_emit_isolated_compile_failures() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let capture = sdk.root.join("bundle");
    let warm = sdk
        .command()
        .env("FAKE_SDK_BUNDLE_CAPTURE", &capture)
        .output()
        .unwrap();
    assert!(warm.status.success(), "{warm:?}");
    let bundle = std::path::PathBuf::from(fs::read_to_string(capture).unwrap());
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .open(
            bundle
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("writer.lock"),
        )
        .unwrap();
    lock.lock().unwrap();

    fs::write(
        sdk.root.join("pubspec.yaml"),
        "name: example\ndev_dependencies:\n  flutter_test:\n    sdk: flutter\n\
         flutter:\n  assets:\n    - path: asset\n      transformers: [{package: fixture}]\n",
    )
    .unwrap();
    for file in ["asset", "test/b_broken_test.dart", "test/helper.dart"] {
        fs::write(sdk.root.join(file), "void main() {}").unwrap();
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let child = flux(&sdk.root)
        .arg("-v")
        .env("FLUTTER_ROOT", &sdk.sdk)
        .env("FAKE_SDK_RECORD", &sdk.record)
        .env("FAKE_SDK_MODE", "shared-helper-error")
        .env(
            "FAKE_SDK_COMPILER_BARRIER",
            listener.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // By the healthy-only compilation, the broken suite has been isolated.
    let accept = || accept_runner_barrier(&listener);
    let healthy = accept()
        .and_then(|all| {
            drop(all);
            accept()
        })
        .and_then(|broken| {
            drop(broken);
            accept()
        });
    let did_isolate = healthy.is_some();
    drop(lock);
    drop(healthy);
    drop(listener);
    let output = child.wait_with_output().unwrap();
    assert!(
        did_isolate,
        "compiler did not isolate the suite: {output:?}"
    );
    assert_eq!(output.status.code(), Some(7), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .collect::<Vec<_>>(),
        ["test", "--no-pub"]
    );
    assert!(!String::from_utf8_lossy(&output.stderr).contains("fixture shared helper diagnostic"));
    assert_eq!(
        sdk.launches()
            .lines()
            .filter(|line| *line == "suite-worker")
            .count(),
        1
    );
}

#[test]
fn direct_bundle_failure_drains_a_started_compiler_before_returning() {
    use std::io::{ErrorKind, Read};
    use std::time::Duration;

    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let capture = sdk.root.join("warm-bundle");
    let warm = sdk
        .command()
        .env("FAKE_SDK_BUNDLE_CAPTURE", &capture)
        .output()
        .unwrap();
    assert!(warm.status.success(), "{warm:?}");
    let active = std::path::PathBuf::from(fs::read_to_string(capture).unwrap());
    let cache = active.parent().unwrap().parent().unwrap();
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .open(cache.join("writer.lock"))
        .unwrap();
    lock.lock().unwrap();
    fs::write(sdk.root.join("pubspec.yaml"),
        "name: example\ndev_dependencies:\n  flutter_test:\n    sdk: flutter\nflutter:\n  assets: [missing]\n").unwrap();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut child = sdk
        .command()
        .env(
            "FAKE_SDK_COMPILER_BARRIER",
            listener.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Accepting the socket alone can race cancellation before the compiler sends its marker.
    let mut connection = None;
    let mut marker = [0];
    let started = wait_runner_condition(|| {
        if connection.is_none() {
            match listener.accept() {
                Ok((socket, _)) => {
                    socket.set_nonblocking(true).unwrap();
                    connection = Some(socket);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => return false,
                Err(error) => panic!("accepting the compiler barrier: {error}"),
            }
        }
        match connection.as_mut().unwrap().read(&mut marker) {
            Ok(1) => true,
            Err(error) if error.kind() == ErrorKind::WouldBlock => false,
            result => panic!("compiler barrier closed before its marker: {result:?}"),
        }
    });
    drop(lock);
    let finished = wait_runner_condition(|| child.try_wait().unwrap().is_some());
    let drained = connection.as_mut().is_some_and(|socket| {
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        match socket.read(&mut [0]) {
            Ok(0) => true,
            Err(error) if cfg!(windows) && error.kind() == ErrorKind::ConnectionReset => true,
            _ => false,
        }
    });
    drop(connection);
    drop(listener);
    let output = child.wait_with_output().unwrap();
    assert!(
        started && marker == *b"C",
        "compiler did not start: {output:?}"
    );
    assert!(finished && drained, "compiler was not drained: {output:?}");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no file or variants"),
        "{output:?}"
    );
    assert_eq!(
        sdk.launches()
            .lines()
            .filter(|line| *line == "suite-worker")
            .count(),
        1
    );
    assert!(active.join("AssetManifest.bin").is_file());
}

#[test]
fn direct_bundle_keeps_an_old_generation_readable_through_worker_exit() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    fs::write(sdk.root.join("pubspec.yaml"),
        "name: example\ndev_dependencies:\n  flutter_test:\n    sdk: flutter\nflutter:\n  assets: [asset]\n").unwrap();
    let source = sdk.root.join("asset");
    fs::write(&source, "original").unwrap();
    let old_capture = sdk.root.join("old-bundle");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let reader = sdk
        .command()
        .env("FAKE_SDK_BUNDLE_CAPTURE", &old_capture)
        .env(
            "FAKE_SDK_BUNDLE_READER",
            listener.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let connection = accept_runner_barrier(&listener);
    let Some(connection) = connection else {
        drop(listener);
        let output = reader.wait_with_output().unwrap();
        panic!("worker did not observe its bundle: {output:?}");
    };
    let old = std::path::PathBuf::from(fs::read_to_string(&old_capture).unwrap());
    fs::write(&source, "new").unwrap();
    let new_capture = sdk.root.join("new-bundle");
    let result = sdk
        .command()
        .env("FAKE_SDK_BUNDLE_CAPTURE", &new_capture)
        .arg("--no-cache")
        .output()
        .unwrap();
    let old_bytes = fs::read(old.join("asset"));
    drop(connection);
    let reader = reader.wait_with_output().unwrap();
    assert!(reader.status.success(), "{reader:?}");
    assert!(result.status.success(), "{result:?}");
    let new = std::path::PathBuf::from(fs::read_to_string(&new_capture).unwrap());
    assert_ne!(old, new);
    assert_eq!(old_bytes.unwrap(), b"original");
    assert_eq!(fs::read(new.join("asset")).unwrap(), b"new");
    assert!(!old.exists(), "retired bundle survived the last reader");
}

#[test]
fn direct_bundle_delegates_only_effective_transformers_and_rejects_invalid_assets() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    fs::create_dir(sdk.root.join("assets")).unwrap();
    let manifest = |assets: &str| {
        fs::write(sdk.root.join("pubspec.yaml"), format!(
        "name: example\ndev_dependencies:\n  flutter_test:\n    sdk: flutter\nflutter:\n  default-flavor: red\n  assets:\n{assets}"
    )).unwrap()
    };
    manifest(
        "    - path: missing\n      flavors: [blue]\n      transformers: [{package: fixture}]\n\
         \x20   - path: assets/\n      transformers: [{package: fixture}]\n",
    );
    let empty = sdk.command().output().unwrap();
    assert!(empty.status.success(), "{empty:?}");
    fs::write(sdk.root.join("assets/new"), "transform me").unwrap();
    let transformed = sdk.command().output().unwrap();
    assert_eq!(transformed.status.code(), Some(7), "{transformed:?}");
    assert_eq!(
        String::from_utf8_lossy(&transformed.stdout)
            .lines()
            .collect::<Vec<_>>(),
        ["test", "--no-pub", "test/widget_test.dart"]
    );
    assert!(
        String::from_utf8_lossy(&transformed.stderr).contains("effective asset transformers"),
        "{transformed:?}"
    );

    for (entry, diagnostic) in [
        ("    - missing\n", "no file or variants"),
        (
            "    - path: missing\n      flavors: [blue]\n      transformers: [{}]\n",
            "asset transformer requires a package name",
        ),
        ("    - ../secret\n", "asset path escapes"),
        (
            "    - assets/\n    - path: assets/new\n      flavors: [blue]\n",
            "with different flavors",
        ),
    ] {
        manifest(entry);
        let invalid = sdk.command().output().unwrap();
        assert_eq!(invalid.status.code(), Some(1), "{invalid:?}");
        assert!(
            String::from_utf8_lossy(&invalid.stderr).contains(diagnostic),
            "{invalid:?}"
        );
        assert!(invalid.stdout.is_empty(), "{invalid:?}");
    }
    fs::write(sdk.root.join("pubspec.yaml"), "name: example\ndev_dependencies:\n  flutter_test:\n    sdk: flutter\nflutter:\n  default-flavor: [red]\n").unwrap();
    let invalid = sdk.command().args(["--flavor", "red"]).output().unwrap();
    assert_eq!(invalid.status.code(), Some(1), "{invalid:?}");
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("invalid default Flutter flavor"),
        "{invalid:?}"
    );
    assert_eq!(
        sdk.launches()
            .lines()
            .filter(|line| *line == "suite-worker")
            .count(),
        1
    );
}

#[test]
fn direct_bundle_rejects_invalid_font_metadata_before_launch() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    fs::write(sdk.root.join("font.otf"), "font bytes").unwrap();
    let prefix = "name: example\ndev_dependencies:\n  flutter_test:\n    sdk: flutter\nflutter:\n";
    for (fonts, diagnostic) in [
        ("  fonts: null\n", "font families"),
        (
            "  fonts:\n    - family: 100\n",
            "font family must be a string",
        ),
        (
            "  fonts:\n    - familly: App\n      fonts:\n        - asset: font.otf\n",
            "familly",
        ),
        (
            "  fonts:\n    - family: App\n      fonts:\n        - asset: null\n",
            "font asset must be a string",
        ),
        (
            "  fonts:\n    - family: App\n      fonts:\n        - asset: font.otf\n          weight: null\n",
            "invalid font weight",
        ),
        (
            "  fonts:\n    - family: App\n      fonts:\n        - asset: font.otf\n          style: null\n",
            "invalid font style",
        ),
        (
            "  fonts:\n    - family: App\n      fonts:\n        - asset: font.otf\n          weigth: 400\n",
            "weigth",
        ),
    ] {
        fs::write(sdk.root.join("pubspec.yaml"), format!("{prefix}{fonts}")).unwrap();
        let invalid = sdk.command().output().unwrap();
        assert_eq!(invalid.status.code(), Some(1), "{fonts}\n{invalid:?}");
        assert!(
            String::from_utf8_lossy(&invalid.stderr).contains(diagnostic),
            "{fonts}\n{invalid:?}"
        );
    }
    assert!(!sdk.launches().lines().any(|line| line == "suite-worker"));
}

#[test]
fn direct_bundle_preserves_deferred_asset_precedence_over_fonts() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    fs::write(sdk.root.join("font.otf"), "font bytes").unwrap();
    let manifest = |assets| {
        fs::write(
            sdk.root.join("pubspec.yaml"),
            format!(
                "name: example\ndev_dependencies:\n  flutter_test:\n    sdk: flutter\nflutter:\n{assets}\
                 \x20 fonts:\n    - family: App\n      fonts:\n        - asset: font.otf\n\
                 \x20 deferred-components:\n    - name: fonts\n      assets:\n\
                 \x20       - path: font.otf\n          transformers: [{{package: never_run}}]\n"
            ),
        )
        .unwrap();
    };
    manifest("  assets: [font.otf]\n");
    let capture = sdk.root.join("bundle");
    let direct = sdk
        .command()
        .env("FAKE_SDK_BUNDLE_CAPTURE", &capture)
        .output()
        .unwrap();
    assert!(direct.status.success(), "{direct:?}");
    let bundle = std::path::PathBuf::from(fs::read_to_string(&capture).unwrap());
    assert_eq!(fs::read(bundle.join("font.otf")).unwrap(), b"font bytes");

    // With no ordinary declaration to replace, the deferred asset follows the font.
    manifest("");
    let fallback = sdk.command().output().unwrap();
    assert_eq!(fallback.status.code(), Some(7), "{fallback:?}");
    assert!(
        String::from_utf8_lossy(&fallback.stderr).contains("effective asset transformers"),
        "{fallback:?}"
    );
    assert_eq!(
        sdk.launches()
            .lines()
            .filter(|line| *line == "suite-worker")
            .count(),
        1
    );
}

#[test]
fn direct_bundle_does_not_replace_a_declared_font_with_implicit_material_icons() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let prefix = "name: example\ndev_dependencies:\n  flutter_test:\n    sdk: flutter\n";
    let material = sdk.sdk.join("bin/cache/artifacts/material_fonts");
    fs::create_dir_all(&material).unwrap();
    fs::write(material.join("MaterialIcons-Regular.otf"), "SDK").unwrap();
    fs::create_dir(sdk.root.join("fonts")).unwrap();
    fs::write(sdk.root.join("fonts/MaterialIcons-Regular.otf"), "app").unwrap();
    fs::write(
        sdk.root.join("pubspec.yaml"),
        format!(
            "{prefix}flutter:
  uses-material-design: true
  fonts:
    - family: App
      fonts:
        - asset: fonts/MaterialIcons-Regular.otf
"
        ),
    )
    .unwrap();
    let capture = sdk.root.join("bundle");
    let command = || {
        sdk.command()
            .env("FAKE_SDK_BUNDLE_CAPTURE", &capture)
            .output()
            .unwrap()
    };
    let first = command();
    assert!(first.status.success(), "{first:?}");
    let bundle = std::path::PathBuf::from(fs::read_to_string(&capture).unwrap());
    let key = "fonts/MaterialIcons-Regular.otf";
    assert_eq!(fs::read(bundle.join(key)).unwrap(), b"app");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(bundle.join("FontManifest.json")).unwrap())
            .unwrap(),
        json!([
            {"family":"MaterialIcons","fonts":[{"asset":key}]},
            {"family":"App","fonts":[{"asset":key}]}
        ])
    );

    fs::write(
        sdk.root.join("pubspec.yaml"),
        format!("{prefix}flutter: {{}}\n"),
    )
    .unwrap();
    let mut dep = fs::OpenOptions::new()
        .append(true)
        .open(sdk.sdk.join("packages/flutter_test/pubspec.yaml"))
        .unwrap();
    writeln!(dep, "flutter:\n  uses-material-design: true").unwrap();
    let second = command();
    assert!(second.status.success(), "{second:?}");
    let bundle = std::path::PathBuf::from(fs::read_to_string(&capture).unwrap());
    assert!(!bundle.join(key).exists());
}

fn wait_runner_condition(mut ready: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    loop {
        if ready() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn accept_runner_barrier(listener: &std::net::TcpListener) -> Option<std::net::TcpStream> {
    let mut connection = None;
    wait_runner_condition(|| match listener.accept() {
        Ok((socket, _)) => {
            connection = Some(socket);
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => false,
        Err(error) => panic!("waiting for SDK barrier: {error}"),
    });
    connection
}

#[test]
fn direct_discovers_default_and_overlapping_selections_and_compiles_each_once() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    fs::create_dir(sdk.root.join("test/nested")).unwrap();
    for file in [
        "test/nested/other_test.dart",
        "test/._ignore_test.dart",
        "test/helper.dart",
    ] {
        fs::write(sdk.root.join(file), "void main() {}\n").unwrap();
    }

    for targets in [
        &[][..],
        &["test", "test/nested", "./test/widget_test.dart"][..],
    ] {
        let output = flux(&sdk.root)
            .env("FLUTTER_ROOT", &sdk.sdk)
            .env("FAKE_SDK_RECORD", &sdk.record)
            .arg("-v")
            .args(targets)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap().replace('\\', "/");
        assert!(stdout.contains("test/nested/other_test.dart"), "{stdout}");
        assert!(stdout.contains("test/widget_test.dart"), "{stdout}");
        assert!(!stdout.contains("ignore_test.dart"), "{stdout}");
        assert!(!stdout.contains("helper.dart"), "{stdout}");
    }

    let launches = sdk.launches();
    assert_eq!(
        launches
            .lines()
            .filter(|line| *line == "suite-compiler")
            .count(),
        1
    );
    assert_eq!(
        launches
            .lines()
            .filter(|line| *line == "suite-worker")
            .count(),
        4
    );
}

#[test]
fn direct_kernel_cache_rejects_an_edit_during_compilation_even_with_restored_mtime() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    use std::io::Read as _;
    use std::net::TcpListener;
    use std::process::Stdio;

    let sdk = DirectSdk::new();
    let helper = sdk.root.join("test/helper.dart");
    fs::write(&helper, "const answer = 1;\n").unwrap();
    let modified = fs::metadata(&helper).unwrap().modified().unwrap();
    let dependency = url::Url::from_file_path(&helper).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut running = sdk
        .command()
        .env("FAKE_SDK_DEPENDENCY", dependency.as_str())
        .env(
            "FAKE_SDK_COMPILE_ADDRESS",
            listener.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut compiler, _) = accept_sdk_connection(&listener, &mut running);
    compiler
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    compiler.read_exact(&mut [0]).unwrap();
    fs::write(&helper, "const answer = 2;\n").unwrap();
    fs::File::options()
        .write(true)
        .open(&helper)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();
    drop(compiler);

    let output = running.wait_with_output().unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert!(
        !sdk.launches().contains("suite-worker"),
        "{}",
        sdk.launches()
    );
    assert!(!sdk.root.join(".dart_tool/flux_test/index.json").exists());
}

#[test]
fn direct_kernel_cache_does_not_publish_a_dependency_when_an_ancestor_above_its_package_moves() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    use std::io::Read as _;
    use std::net::TcpListener;
    use std::process::Stdio;

    let sdk = DirectSdk::new();
    let source = sdk.root.join("test/dependencies");
    let staged = sdk.root.join("test/next-dependencies");
    for (dir, body) in [
        (&source, "const answer = 1;"),
        (&staged, "const answer = 2;"),
    ] {
        fs::create_dir_all(dir.join("nested_package/lib")).unwrap();
        fs::write(
            dir.join("nested_package/pubspec.yaml"),
            "name: nested_package\n",
        )
        .unwrap();
        fs::write(dir.join("nested_package/lib/helper.dart"), body).unwrap();
    }
    let dependency =
        url::Url::from_file_path(source.join("nested_package/lib/helper.dart")).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut running = sdk
        .command()
        .env("FAKE_SDK_DEPENDENCY", dependency.as_str())
        .env(
            "FAKE_SDK_COMPILE_ADDRESS",
            listener.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut compiler, _) = accept_sdk_connection(&listener, &mut running);
    compiler
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    compiler.read_exact(&mut [0]).unwrap();
    fs::rename(&source, sdk.root.join("test/old-dependencies")).unwrap();
    fs::rename(staged, source).unwrap();
    drop(compiler);

    let output = running.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("private Flutter kernel"),
        "{output:?}"
    );
    let output = sdk
        .command()
        .env("FAKE_SDK_DEPENDENCY", dependency.as_str())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(sdk.launches().matches("suite-compiler\n").count(), 2);
    assert_eq!(sdk.launches().matches("suite-worker\n").count(), 2);
}

#[cfg(unix)]
#[test]
fn direct_kernel_cache_rebuilds_after_an_intermediate_symlink_changes_during_compilation() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    use std::io::Read as _;
    use std::net::TcpListener;
    use std::os::unix::fs::symlink;
    use std::process::Stdio;

    let _fixture = KERNEL_DEPENDENCY_FIXTURES.lock().unwrap();
    let sdk = DirectSdk::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let base = sdk.root.parent().unwrap();
    for (dir, body) in [
        ("sources/old", "const answer = 1;"),
        ("sources/new", "const answer = 2;"),
    ] {
        fs::create_dir_all(base.join(dir)).unwrap();
        fs::write(base.join(dir).join("helper.dart"), body).unwrap();
    }
    fs::create_dir(base.join("links")).unwrap();
    fs::create_dir_all(base.join("routing/anchor")).unwrap();
    symlink("../routing/anchor", base.join("links/hop")).unwrap();
    symlink("hop/../current", base.join("links/entry")).unwrap();
    symlink("../sources/old", base.join("routing/current")).unwrap();
    symlink("../sources/new", base.join("routing/next")).unwrap();
    symlink(base.join("links/entry"), sdk.root.join("test/dependency")).unwrap();
    let source = sdk.root.join("test/dependency/helper.dart");
    let dependency = url::Url::from_file_path(&source).unwrap();

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut running = sdk
        .command()
        .env("FAKE_SDK_DEPENDENCY", dependency.as_str())
        .env(
            "FAKE_SDK_COMPILE_ADDRESS",
            listener.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut compiler, _) = accept_sdk_connection(&listener, &mut running);
    compiler
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    compiler.read_exact(&mut [0]).unwrap();
    assert_eq!(fs::read_to_string(&source).unwrap(), "const answer = 1;");
    fs::rename(base.join("routing/next"), base.join("routing/current")).unwrap();
    assert_eq!(fs::read_to_string(&source).unwrap(), "const answer = 2;");
    drop(compiler);

    let output = running.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("private Flutter kernel"),
        "{output:?}"
    );
    let rerun = || {
        let output = sdk
            .command()
            .env("FAKE_SDK_DEPENDENCY", dependency.as_str())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        output
    };
    let rebuilt = rerun();
    let warm = rerun();
    assert_eq!(
        sdk.launches().matches("suite-compiler\n").count(),
        2,
        "rebuild: {rebuilt:?}\nwarm: {warm:?}"
    );
    assert_eq!(sdk.launches().matches("suite-worker\n").count(), 3);
}

#[test]
fn direct_does_not_cache_a_kernel_missing_its_suite_dependency() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    for content in ["// first build", "// edited suite"] {
        fs::write(sdk.root.join("test/widget_test.dart"), content).unwrap();
        let output = sdk
            .command()
            .env("FAKE_SDK_MODE", "incomplete-dependencies")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    assert_eq!(sdk.launches().matches("suite-compiler\n").count(), 2);
}

#[test]
fn direct_verbose_prints_phase_timings_without_evidence() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let output = sdk
        .command()
        .env_remove("FLUX_TEST_EVIDENCE")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    for phase in ["admission", "compiler", "bundle", "workers"] {
        assert!(stderr.contains(&format!("flux: {phase} took")), "{stderr}");
    }
}

#[test]
fn direct_kernel_cache_retains_a_missing_pin_until_its_reader_exits() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    use std::io::Read as _;
    use std::net::TcpListener;
    use std::process::Stdio;
    use std::time::Duration;

    let sdk = DirectSdk::new();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let mut readers = Vec::new();
    for value in 0..5 {
        let mut child = sdk
            .command()
            .arg(format!("--dart-define=BUILD={value}"))
            .env("FAKE_SDK_WORKER_ADDRESS", &address)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (mut worker, _) = accept_sdk_connection(&listener, &mut child);
        worker
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        worker.read_exact(&mut [0]).unwrap();
        if value == 0 {
            let state = sdk.root.join(".dart_tool/flux_test");
            let index: Value =
                serde_json::from_slice(&fs::read(state.join("index.json")).unwrap()).unwrap();
            let (key, entry) = index.as_object().unwrap().iter().next().unwrap();
            fs::remove_file(
                state
                    .join("kernels")
                    .join(key)
                    .join(entry["generation"].as_str().unwrap())
                    .join("pin"),
            )
            .unwrap();
        }
        readers.push((child, worker));
    }
    for _ in 0..2 {
        let result = sdk.command().arg("--dart-define=BUILD=6").output().unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("private Flutter kernel"),
            "{result:?}"
        );
    }
    assert_eq!(sdk.launches().matches("suite-compiler\n").count(), 7);
    let (child, worker) = readers.remove(0);
    drop(worker);
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success(), "{result:?}");

    for _ in 0..2 {
        let result = sdk.command().arg("--dart-define=BUILD=6").output().unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(
            !String::from_utf8_lossy(&result.stderr).contains("private Flutter kernel"),
            "{result:?}"
        );
    }
    assert_eq!(sdk.launches().matches("suite-compiler\n").count(), 8);
    for (child, worker) in readers {
        drop(worker);
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success(), "{result:?}");
    }
}

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn daemon_live_executes_suite_and_transitive_edits_from_standalone_kernels() {
    let _fixture = KERNEL_DEPENDENCY_FIXTURES.lock().unwrap();
    let (dir, sdk) = direct_live_project_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let root = dir.path();
    fs::create_dir(root.join("lib")).unwrap();
    let helper = root.join("lib/helper.dart");
    let suite = root.join("test/widget_test.dart");
    let suite_source = |letter: char| {
        format!(
            "import 'dart:io';\n\
         import 'package:example/helper.dart';\n\
         import 'package:flutter_test/flutter_test.dart';\n\
         void main() {{ test('resident edit', () {{\n\
           File('results').writeAsStringSync('${{answer}}{letter}', mode: FileMode.append);\n\
         }}); }}\n"
        )
    };
    fs::write(&helper, "const answer = 'a';\n").unwrap();
    fs::write(&suite, suite_source('1')).unwrap();
    let run = |label, execution| {
        parity::compare(
            root,
            &sdk,
            label,
            &["test/widget_test.dart"],
            execution,
            |flux, _| {
                for key in ["CI", "GITHUB_ACTIONS", "GITLAB_CI", "TF_BUILD"] {
                    flux.env_remove(key);
                }
            },
        )
    };

    let initial = run(
        "daemon-cold",
        Execution {
            compiler: "daemon_full",
            ..Execution::COLD
        },
    );
    assert_eq!(
        fs::read(initial.reference.path().join("results")).unwrap(),
        b"a1"
    );
    fs::write(&suite, suite_source('2')).unwrap();
    let incremental = Execution {
        compiler: "daemon_incremental",
        kernel: &["miss"],
        ..Execution::WARM
    };
    let edited_suite = run("daemon-suite-edit", incremental);
    assert_eq!(
        fs::read(edited_suite.reference.path().join("results")).unwrap(),
        b"a1a2"
    );
    let mtime = fs::metadata(&helper).unwrap().modified().unwrap();
    fs::write(&helper, "const answer = 'b';\n").unwrap();
    fs::File::options()
        .write(true)
        .open(&helper)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    let edited_library = run("daemon-library-edit", incremental);
    assert_eq!(
        fs::read(edited_library.reference.path().join("results")).unwrap(),
        b"a1a2b2"
    );
    let clean = Command::new(env!("CARGO_BIN_EXE_flux"))
        .arg("-C")
        .arg(root)
        .arg("clean")
        .output()
        .unwrap();
    assert!(clean.status.success(), "{clean:?}");
    for result in [initial.direct, edited_suite.direct, edited_library.direct] {
        assert!(result.status.success(), "{result:?}");
    }
    assert_eq!(fs::read_to_string(root.join("results")).unwrap(), "a1a2b2");
}

#[test]
fn daemon_rebuilds_after_a_resident_diagnostic() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let helper = sdk.root.join("test/helper.dart");
    let uri = url::Url::from_file_path(&helper).unwrap();
    let run = || {
        sdk.command()
            .env_remove("CI")
            .env_remove("GITHUB_ACTIONS")
            .env_remove("GITLAB_CI")
            .env_remove("TF_BUILD")
            .env("FAKE_SDK_MODE", "resident")
            .env("FAKE_SDK_DEPENDENCY", uri.as_str())
            .output()
            .unwrap()
    };
    fs::write(&helper, "initial").unwrap();
    let first = run();
    assert!(first.status.success(), "{first:?}");
    fs::write(&helper, "fixture diagnostic").unwrap();
    let failed = run();
    assert!(!failed.status.success(), "{failed:?}");
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("fixture resident diagnostic"),
        "{failed:?}"
    );
    fs::write(&helper, "corrected").unwrap();
    let corrected = run();
    let clean = Command::new(env!("CARGO_BIN_EXE_flux"))
        .arg("-C")
        .arg(&sdk.root)
        .arg("clean")
        .output()
        .unwrap();
    assert!(clean.status.success(), "{clean:?}");
    assert!(corrected.status.success(), "{corrected:?}");
    assert_eq!(
        sdk.launches().matches("suite-compiler\n").count(),
        2,
        "{corrected:?}"
    );
    assert_eq!(sdk.launches().matches("suite-recompile\n").count(), 1);
}

#[test]
fn daemon_recompiles_a_content_edit_in_the_existing_frontend_server() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let _fixture = KERNEL_DEPENDENCY_FIXTURES.lock().unwrap();
    let sdk = DirectSdk::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let dependency = sdk.root.join("test/helper.dart");
    let replacement = sdk.root.join("test/replacement.dart");
    fs::write(&dependency, "initial").unwrap();
    fs::write(&replacement, "initial").unwrap();
    let uri = url::Url::from_file_path(&dependency).unwrap();
    let replacement_uri = url::Url::from_file_path(&replacement).unwrap();
    let run = || {
        sdk.command()
            .env_remove("CI")
            .env("FAKE_SDK_MODE", "resident")
            .env("FAKE_SDK_DEPENDENCY", uri.as_str())
            .env("FAKE_SDK_NEW_DEPENDENCY", replacement_uri.as_str())
            .output()
            .unwrap()
    };
    let first = run();
    assert!(first.status.success(), "{first:?}");
    let timestamp = fs::metadata(&dependency).unwrap().modified().unwrap();
    fs::write(&dependency, "changed").unwrap();
    fs::File::options()
        .write(true)
        .open(&dependency)
        .unwrap()
        .set_modified(timestamp)
        .unwrap();
    let edited = run();
    fs::write(&dependency, "no longer a dependency").unwrap();
    fs::write(&replacement, "edited new dependency").unwrap();
    let changed_graph = run();
    let clean = Command::new(env!("CARGO_BIN_EXE_flux"))
        .arg("-C")
        .arg(&sdk.root)
        .arg("clean")
        .output()
        .unwrap();
    assert!(clean.status.success(), "{clean:?}");
    assert!(edited.status.success(), "{edited:?}");
    assert!(changed_graph.status.success(), "{changed_graph:?}");
    let launches = sdk.launches();
    assert_eq!(
        launches.matches("suite-compiler\n").count(),
        1,
        "{launches}"
    );
    assert_eq!(
        launches.matches("suite-recompile\n").count(),
        2,
        "{launches}"
    );
}

#[test]
fn direct_kernel_cache_serializes_concurrent_misses_and_rechecks_after_waiting() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    use std::io::Read as _;
    use std::net::TcpListener;
    use std::process::Stdio;

    let sdk = DirectSdk::new();
    let second_stderr = sdk.root.join("second-stderr");
    let capture = fs::File::create(&second_stderr).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut first = sdk
        .command()
        .env(
            "FAKE_SDK_COMPILE_ADDRESS",
            listener.local_addr().unwrap().to_string(),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut compiler, _) = accept_sdk_connection(&listener, &mut first);
    compiler
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    compiler.read_exact(&mut [0]).unwrap();

    let second = sdk
        .command()
        .env("FAKE_SDK_MODE", "compile-error")
        .stdout(Stdio::piped())
        .stderr(capture)
        .spawn()
        .unwrap();
    // The direct-execution marker is deferred until both branches finish.
    let bundle_ready = wait_runner_condition(|| {
        fs::read_to_string(&second_stderr).is_ok_and(|stderr| {
            stderr.contains("prepared Flutter Test Bundle")
                || stderr.contains("Flutter Test Bundle cache hit")
        })
    });
    drop(compiler);

    let first = first.wait_with_output().unwrap();
    assert!(first.status.success(), "{first:?}");
    let second = second.wait_with_output().unwrap();
    let stderr = fs::read_to_string(&second_stderr).unwrap();
    assert!(bundle_ready, "second preparation did not start: {stderr}");
    assert!(second.status.success(), "{second:?}\n{stderr}");
    assert_eq!(sdk.launches().matches("suite-compiler\n").count(), 1);
    assert_eq!(sdk.launches().matches("suite-worker\n").count(), 2);
}

#[test]
fn direct_kernel_cache_refresh_and_corruption_keep_the_last_complete_generation() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let state = sdk.root.join(".dart_tool/flux_test");
    let index = state.join("index.json");
    let cold = sdk.command().output().unwrap();
    assert!(cold.status.success(), "{cold:?}");
    let published = fs::read(&index).unwrap();

    let failed = sdk
        .command()
        .arg("--no-cache")
        .env("FAKE_SDK_MODE", "compile-error")
        .output()
        .unwrap();
    assert!(!failed.status.success(), "{failed:?}");
    assert_eq!(fs::read(&index).unwrap(), published);
    let warm = sdk.command().output().unwrap();
    assert!(warm.status.success(), "{warm:?}");
    assert!(
        String::from_utf8_lossy(&warm.stderr).contains("Flutter kernel cache hit"),
        "{warm:?}"
    );

    let refresh = sdk.command().arg("--no-cache").output().unwrap();
    assert!(refresh.status.success(), "{refresh:?}");
    let entries = serde_json::from_slice::<Value>(&fs::read(index).unwrap()).unwrap();
    let (key, entry) = entries.as_object().unwrap().iter().next().unwrap();
    let old: Value = serde_json::from_slice(&published).unwrap();
    assert_ne!(entry["generation"], old[key]["generation"]);
    let kernel = state
        .join("kernels")
        .join(key)
        .join(entry["generation"].as_str().unwrap())
        .join("test.dill");
    let mtime = fs::metadata(&kernel).unwrap().modified().unwrap();
    fs::write(&kernel, b"junk").unwrap();
    fs::File::options()
        .write(true)
        .open(&kernel)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(mtime))
        .unwrap();

    let repaired = sdk.command().output().unwrap();
    assert!(repaired.status.success(), "{repaired:?}");
    assert!(
        String::from_utf8_lossy(&repaired.stderr).contains("kernel integrity check failed"),
        "{repaired:?}"
    );
    let warm = sdk.command().output().unwrap();
    assert!(warm.status.success(), "{warm:?}");
    assert!(
        String::from_utf8_lossy(&warm.stderr).contains("Flutter kernel cache hit"),
        "{warm:?}"
    );
    assert_eq!(sdk.launches().matches("suite-compiler\n").count(), 4);
    assert_eq!(sdk.launches().matches("suite-worker\n").count(), 5);
}

#[test]
fn direct_kernel_cache_rejects_a_manifest_missing_a_reported_dependency() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let _fixture = KERNEL_DEPENDENCY_FIXTURES.lock().unwrap();
    let sdk = DirectSdk::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let dependency = "package:stack_trace/fixture.dart";
    let run = || {
        sdk.command()
            .env("FAKE_SDK_DEPENDENCY", dependency)
            .output()
            .unwrap()
    };
    let cold = run();
    assert!(cold.status.success(), "{cold:?}");
    assert!(
        !String::from_utf8_lossy(&cold.stderr).contains("private Flutter kernel"),
        "{cold:?}"
    );
    let state = sdk.root.join(".dart_tool/flux_test");
    let index: Value =
        serde_json::from_slice(&fs::read(state.join("index.json")).unwrap()).unwrap();
    let (key, entry) = index.as_object().unwrap().iter().next().unwrap();
    let path = state
        .join("kernels")
        .join(key)
        .join(entry["generation"].as_str().unwrap())
        .join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(
        manifest["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove(dependency)
            .is_some()
    );
    fs::write(path, manifest.to_string()).unwrap();

    let repaired = run();
    assert!(repaired.status.success(), "{repaired:?}");
    let warm = run();
    assert!(warm.status.success(), "{warm:?}");
    assert_eq!(sdk.launches().matches("suite-compiler\n").count(), 2);
}

#[test]
fn direct_kernel_cache_accepts_optional_package_config_fields_being_removed() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let cold = sdk.command().output().unwrap();
    assert!(cold.status.success(), "{cold:?}");
    let path = sdk.root.join(".dart_tool/package_config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let root = config["packages"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|pkg| pkg["name"] == "example")
        .unwrap()
        .as_object_mut()
        .unwrap();
    root.remove("packageUri");
    root.remove("languageVersion");
    fs::write(path, config.to_string()).unwrap();

    for _ in 0..2 {
        let result = sdk.command().output().unwrap();
        assert!(result.status.success(), "{result:?}");
    }
    assert_eq!(sdk.launches().matches("suite-compiler\n").count(), 2);
    assert_eq!(sdk.launches().matches("suite-worker\n").count(), 3);
}

#[test]
fn direct_kernel_cache_does_not_retain_a_kernel_larger_than_the_byte_limit() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    for _ in 0..2 {
        let result = sdk
            .command()
            .env("FAKE_SDK_KERNEL_BYTES", (512 * 1024 * 1024 + 1).to_string())
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("private Flutter kernel"),
            "{result:?}"
        );
    }
    assert_eq!(sdk.launches().matches("suite-compiler\n").count(), 2);
    assert_eq!(sdk.launches().matches("suite-worker\n").count(), 2);
}

#[test]
fn direct_schedules_successful_durations_first_and_preserves_history_on_failure() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let suite_dir = sdk.root.join("test");
    for name in [
        "a_test.dart",
        "b_test.dart",
        "z_test.dart",
        "unselected_test.dart",
    ] {
        fs::write(suite_dir.join(name), "void main() {}\n").unwrap();
    }
    let state = sdk.root.join(".dart_tool/flux_test");
    fs::create_dir_all(&state).unwrap();
    let path = state.join("durations.json");
    fs::write(
        &path,
        json!({
            "test/a_test.dart": 1_000_000,
            "test/b_test.dart": 1_000_000,
            "test/z_test.dart": 2_000_000,
            "test/unselected_test.dart": 3_000_000,
            "test/deleted_test.dart": 4_000_000,
        })
        .to_string(),
    )
    .unwrap();
    let order = sdk.root.join("suite-start-order");
    let output = flux(&sdk.root)
        .env("FLUTTER_ROOT", &sdk.sdk)
        .env("FAKE_SDK_RECORD", &sdk.record)
        .env("FAKE_SDK_SUITE_ORDER", &order)
        .env("FAKE_SDK_FAIL_SUITE", "z_test.dart")
        .args([
            "-j1",
            "test/widget_test.dart",
            "test/a_test.dart",
            "test/b_test.dart",
            "test/z_test.dart",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        fs::read_to_string(order).unwrap(),
        "z_test.dart\na_test.dart\nb_test.dart\nwidget_test.dart\n"
    );
    let durations: Value =
        serde_json::from_str(&fs::read_to_string(path).unwrap().replace("\\\\", "/")).unwrap();
    assert_eq!(durations["test/z_test.dart"], 2_000_000);
    assert_eq!(durations["test/unselected_test.dart"], 3_000_000);
    assert!(durations.get("test/deleted_test.dart").is_none());
    assert!(durations["test/a_test.dart"].as_u64().unwrap() < 1_000_000);
    assert!(durations["test/widget_test.dart"].is_number());
}

fn accept_sdk_connection(
    listener: &std::net::TcpListener,
    child: &mut std::process::Child,
) -> (std::net::TcpStream, std::net::SocketAddr) {
    use std::io::ErrorKind;
    listener.set_nonblocking(true).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match listener.accept() {
            Ok(peer) => {
                peer.0.set_nonblocking(false).unwrap();
                return peer;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                if let Some(status) = child.try_wait().unwrap() {
                    panic!("Flux exited before the SDK connected: {status}");
                }
                if std::time::Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("SDK did not connect to the test");
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => panic!("accepting SDK connection: {error}"),
        }
    }
}

#[test]
fn direct_worker_limit_keeps_independent_suites_running_after_protocol_loss() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    for suite in ["a_lost_test.dart", "z_peer_test.dart"] {
        fs::write(sdk.root.join("test").join(suite), "void main() {}\n").unwrap();
    }

    let output = flux(&sdk.root)
        .env("FLUTTER_ROOT", &sdk.sdk)
        .env("FAKE_SDK_RECORD", &sdk.record)
        .env("FAKE_SDK_MODE", "parallel-loss")
        .args(["-j", "2"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap().replace('\\', "/");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("a_lost_test.dart") && stderr.contains("protocol"),
        "{stderr}"
    );
    assert!(
        stdout.contains("test/widget_test.dart: 1 passed"),
        "{stdout}"
    );
    assert!(
        stdout.contains("test/z_peer_test.dart: 1 passed"),
        "{stdout}"
    );
    assert!(stdout.contains("2 passed, 0 failed, 0 skipped"), "{stdout}");
    assert!(stdout.contains("1 suite error"), "{stdout}");
    assert_eq!(
        sdk.launches()
            .lines()
            .filter(|line| *line == "suite-worker")
            .count(),
        3
    );
}

#[test]
fn direct_reports_empty_directories_without_starting_sdk_processes() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    fs::remove_file(sdk.root.join("test/widget_test.dart")).unwrap();
    for targets in [&[][..], &["test"][..]] {
        let output = flux(&sdk.root)
            .env("FLUTTER_ROOT", &sdk.sdk)
            .env("FAKE_SDK_RECORD", &sdk.record)
            .args(targets)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("does not appear to contain any test files")
                || stderr.contains("do not appear to contain any test files"),
            "{stderr}"
        );
    }
    assert!(sdk.launches().is_empty());
}

#[test]
fn direct_rejects_a_corrupt_compiler_output_before_launching_a_suite() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let fixture = DirectSdk::new();
    let output = fixture
        .command()
        .env("FAKE_SDK_MODE", "corrupt-kernel")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("invalid kernel header"),
        "{output:?}"
    );
    assert_eq!(
        fixture.launches(),
        "probe-compiler\nprobe-worker\nsuite-compiler\n"
    );
}

#[test]
fn direct_delegates_once_if_incremental_dependency_reporting_is_missing() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let fixture = DirectSdk::new();
    let output = fixture
        .command()
        .env("FAKE_SDK_MODE", "missing-delta")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(7), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .collect::<Vec<_>>(),
        ["test", "--no-pub", "test/widget_test.dart",]
    );
    assert_eq!(fixture.launches(), "probe-compiler\n");
    assert_eq!(fixture.delegations(), 1);
    assert!(
        !fixture
            .root
            .join(".dart_tool/flux_test/probes.json")
            .exists()
    );
}

#[test]
fn direct_probe_reuses_only_success_for_unchanged_artifact_contents() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let fixture = DirectSdk::new();
    for _ in 0..2 {
        let output = fixture.command().output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    assert_eq!(
        fixture.launches(),
        "probe-compiler\nprobe-worker\nsuite-compiler\nsuite-worker\nsuite-worker\n"
    );
    let artifact = fs::File::options().write(true).open(&fixture.icu).unwrap();
    let modified = artifact.metadata().unwrap().modified().unwrap();
    (&artifact).write_all(b"icu DATA").unwrap();
    artifact
        .set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();
    for _ in 0..2 {
        let output = fixture
            .command()
            .env("FAKE_SDK_MODE", "reject-probe")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(7), "{output:?}");
    }
    assert!(
        fixture
            .launches()
            .ends_with("probe-compiler\nprobe-worker\nprobe-compiler\nprobe-worker\n")
    );
    assert_eq!(fixture.launches().matches("suite-worker").count(), 2);
    assert_eq!(
        fs::read_dir(fixture.root.join(".dart_tool/flux_test/tmp"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn direct_worker_crash_never_delegates_after_launch() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let fixture = DirectSdk::new();
    let (output, proof) = parity::evidence(
        fixture.command().env("FAKE_SDK_MODE", "crash-worker"),
        &fixture.record.with_extension("crash.json"),
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    parity::assert_execution(&proof, Execution::COLD, 1, "crash before first case");
    assert_eq!(proof["cases"], json!([]));
    assert_eq!(proof["worker_launches"], json!(["test/widget_test.dart"]));
    assert_eq!(fixture.delegations(), 0);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("flutter_tester exited before connecting"),
        "{output:?}"
    );
    assert!(
        stderr.contains("new `flux test --flutter` invocation"),
        "{output:?}"
    );
    assert_eq!(
        fixture.launches(),
        "probe-compiler\nprobe-worker\nsuite-compiler\nsuite-worker\n"
    );
}

#[test]
fn direct_does_not_delegate_compiler_diagnostics_or_start_a_worker() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let fixture = DirectSdk::new();
    let output = fixture
        .command()
        .env("FAKE_SDK_MODE", "compile-error")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("fixture compilation diagnostic"),
        "{output:?}"
    );
    assert_eq!(
        fixture.launches(),
        "probe-compiler\nprobe-worker\nsuite-compiler\n"
    );
}

#[test]
fn direct_unsupported_request_and_forced_flutter_never_probe_the_sdk() {
    let fixture = DirectSdk::new();
    for args in [
        &["--coverage"][..],
        &["--flutter"][..],
        &["--machine"][..],
        &["--reporter", "json"][..],
    ] {
        let output = fixture.command().args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(7), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut expected = vec!["test", "--no-pub", "test/widget_test.dart"];
        if args != ["--flutter"] {
            expected.extend_from_slice(args);
        }
        assert_eq!(stdout.lines().collect::<Vec<_>>(), expected);
    }
    assert!(fixture.launches().is_empty());
    assert_eq!(fixture.delegations(), 4);
}

#[test]
fn direct_delegates_suite_annotations_without_probing() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let fixture = DirectSdk::new();
    let suite = fixture.root.join("test/widget_test.dart");
    for source in [
        "\u{feff}#!/usr/bin/env dart\r\n/* outer /* nested */ comment */\r\n\
         @Skip('suite skipped')\nlibrary;\n\
         import 'package:flutter_test/flutter_test.dart';\nvoid main() {}\n",
        "// @Tags is just a comment\r@test /* comment */ . TestOn('browser')\n\
         import 'package:flutter_test/flutter_test.dart' as test;\nvoid main() {}\n",
        "@Timeout.none\nimport 'package:flutter_test/flutter_test.dart';\nvoid main() {}\n",
    ] {
        fs::write(&suite, source).unwrap();
        let output = fixture.command().output().unwrap();
        assert_eq!(output.status.code(), Some(7), "{source}\n{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .collect::<Vec<_>>(),
            ["test", "--no-pub", "test/widget_test.dart"]
        );
        assert!(fixture.launches().is_empty());
    }
}

#[test]
fn direct_delegates_before_start_when_host_dart_plugin_support_is_unproven() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let fixture = DirectSdk::new();
    let plugin = fixture.sdk.join("packages/flutter_test/pubspec.yaml");
    writeln!(
        fs::OpenOptions::new().append(true).open(&plugin).unwrap(),
        "flutter:\n  plugin:\n    platforms:\n      {}:\n        dartPluginClass: Fixture",
        std::env::consts::OS,
    )
    .unwrap();
    let assert_fallback = |case: &str, args: &[&str]| {
        let output = fixture.command().args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(7), "{case}: {output:?}");
        assert!(fixture.launches().is_empty(), "{case}: {output:?}");
    };
    assert_fallback("unknown SDK", &[]);

    let cache = fixture.sdk.join("bin/cache");
    fs::write(cache.join("dart-sdk/version"), "3.14.4").unwrap();
    let mut version = json!({
        "frameworkVersion": "3.50.4",
        "channel": "stable",
        "repositoryUrl": "https://github.com/flutter/flutter.git",
        "frameworkRevision": "fd84ba6db81a704a5cc59ea539c3ecc244c930b0",
        "engineRevision": "9cd60c2018612c4602571f959abc20236181c996",
        "dartSdkVersion": "3.14.4"
    });
    let version_file = cache.join("flutter.version.json");
    fs::write(&version_file, version.to_string()).unwrap();
    assert_fallback("mismatched full framework revision", &[]);

    version["frameworkRevision"] = json!("fd84ba6db81a704a5cc59ea539c3ecc244c930b3");
    fs::write(&version_file, version.to_string()).unwrap();
    fs::write(cache.join("dart-sdk/version"), "3.14.3").unwrap();
    assert_fallback("mismatched bundled Dart version", &[]);
    fs::write(cache.join("dart-sdk/version"), "3.14.4").unwrap();
    assert_fallback(
        "custom Dart plugin registrant",
        &["--dart-define=flutter.dart_plugin_registrant=custom.dart"],
    );

    let root_manifest = fixture.root.join("pubspec.yaml");
    let manifest = fs::read_to_string(&root_manifest).unwrap();
    fs::write(
        &root_manifest,
        manifest.replace("flutter: {}", "flutter:\n  plugin: invalid"),
    )
    .unwrap();
    assert_fallback("malformed plugin in another manifest", &[]);

    fs::write(root_manifest, manifest).unwrap();
    writeln!(
        fs::OpenOptions::new().append(true).open(plugin).unwrap(),
        "environment:\n  flutter: false"
    )
    .unwrap();
    assert_fallback("malformed Flutter plugin constraint", &[]);
}

#[test]
fn direct_admits_generated_localizations_and_non_tester_plugins() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let fixture = DirectSdk::new();
    let plugin = fixture.sdk.join("packages/flutter_test/pubspec.yaml");
    writeln!(
        fs::OpenOptions::new().append(true).open(plugin).unwrap(),
        "flutter:\n  plugin:\n    platforms:\n      android:\n        dartPluginClass: Fixture"
    )
    .unwrap();
    let manifest = fixture.root.join("pubspec.yaml");
    let text = fs::read_to_string(&manifest)
        .unwrap()
        .replace("flutter: {}", "flutter:\n  generate: true");
    fs::write(&manifest, text).unwrap();
    fs::write(fixture.root.join("l10n.yaml"), "arb-dir: lib/l10n\n").unwrap();
    let generated = fixture.root.join("lib/l10n/app_localizations.dart");
    fs::create_dir_all(generated.parent().unwrap()).unwrap();
    fs::write(&generated, "class AppLocalizations {}").unwrap();
    let direct = fixture.command().output().unwrap();
    assert!(direct.status.success(), "{direct:?}");
    assert!(fixture.launches().contains("suite-worker"));
    fs::remove_file(generated).unwrap();
    let fallback = fixture.command().output().unwrap();
    assert_eq!(fallback.status.code(), Some(7), "{fallback:?}");
    assert_eq!(fixture.launches().matches("suite-worker\n").count(), 1);
}

#[test]
fn a_production_build_ignores_runtime_requests_to_enable_the_dev_runner() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") == Some("1") {
        return;
    }
    let fixture = DirectSdk::new();
    let output = fixture
        .command()
        .env("FLUX_DEV_FLUTTER_RUNNER", "1")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(7), "{output:?}");
    assert!(fixture.launches().is_empty());
}

#[test]
fn direct_worker_descendant_does_not_outlive_flux() {
    use std::io::{ErrorKind, Read};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let cases: &[bool] = if cfg!(windows) {
        &[false, true]
    } else {
        &[false]
    };
    for &kill_runner in cases {
        // The previous case's clean removes the package metadata needed by the next run.
        let fixture = DirectSdk::new();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut flux = fixture
            .command()
            .env(
                "FAKE_SDK_JOB_ADDRESS",
                listener.local_addr().unwrap().to_string(),
            )
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut connections = Vec::new();
        while connections.len() < 2 && Instant::now() < deadline {
            match listener.accept() {
                Ok((socket, _)) => connections.push(socket),
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("{error}"),
            }
        }
        if connections.len() < 2 {
            let _ = flux.kill();
            let _ = flux.wait();
            panic!("worker and its descendant did not start");
        }
        let (mut worker, mut descendant) = (None, None);
        for mut socket in connections {
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut ready = [0];
            socket.read_exact(&mut ready).unwrap();
            match ready[0] {
                b'W' => worker = Some(socket),
                b'D' => descendant = Some(socket),
                _ => panic!("unexpected SDK process marker"),
            }
        }
        let mut worker = worker.unwrap();
        if kill_runner {
            flux.kill().unwrap();
        } else {
            worker.write_all(b"x").unwrap();
        }
        let status = flux.wait().unwrap();
        if !kill_runner {
            assert_eq!(status.code(), Some(1), "{status:?}");
        }
        for mut socket in [worker, descendant.unwrap()] {
            match socket.read(&mut [0]) {
                Ok(0) => {}
                Err(error) if error.kind() == ErrorKind::ConnectionReset => {}
                result => panic!("SDK process survived Flux exit: {result:?}"),
            }
        }
        let cleaned = Command::new(env!("CARGO_BIN_EXE_flux"))
            .arg("-C")
            .arg(&fixture.root)
            .arg("clean")
            .output()
            .unwrap();
        assert!(cleaned.status.success(), "{cleaned:?}");
    }
}

#[cfg(windows)]
#[test]
fn ctrl_c_drains_windows_delegated_descendants() {
    use std::{
        io::{ErrorKind, Read},
        net::TcpListener,
        os::windows::process::CommandExt,
        time::Duration,
    };
    use windows_sys::Win32::System::{
        Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent},
        Threading::{CREATE_NEW_CONSOLE, CREATE_NEW_PROCESS_GROUP},
    };

    if std::env::var_os("FLUX_FIXTURE_PRIVATE_CONSOLE").is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "ctrl_c_drains_windows_delegated_descendants"])
            .env("FLUX_FIXTURE_PRIVATE_CONSOLE", "1")
            .creation_flags(CREATE_NEW_CONSOLE)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        return;
    }

    for interrupt in [false, true] {
        let fixture = DirectSdk::new();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let fake = fixture.icu.with_file_name("flutter_tester.exe");
        fs::write(
            fixture.sdk.join("bin/flutter.bat"),
            format!(
                "@echo off\r\n\"{}\" --delegated-job {}\r\nexit /b 7\r\n",
                fake.display(),
                listener.local_addr().unwrap(),
            ),
        )
        .unwrap();
        let mut child = fixture
            .command()
            .arg("--flutter")
            .creation_flags(CREATE_NEW_PROCESS_GROUP)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut worker = None;
        let mut descendant = None;
        for _ in 0..2 {
            let (mut socket, _) = accept_sdk_connection(&listener, &mut child);
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut marker = [0];
            socket.read_exact(&mut marker).unwrap();
            match marker[0] {
                b'W' => worker = Some(socket),
                b'D' => descendant = Some(socket),
                other => panic!("unexpected process marker: {other}"),
            }
        }
        assert_clean_refuses(&fixture.root);
        if interrupt {
            // SAFETY: the group ID is the live Flux child created above.
            assert_ne!(
                unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, child.id()) },
                0
            );
        } else {
            worker.unwrap().write_all(b"x").unwrap();
        }
        let retired = wait_runner_condition(|| child.try_wait().unwrap().is_some());
        if !retired {
            child.kill().unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(retired, "{output:?}");
        assert_eq!(
            output.status.code(),
            Some(if interrupt { 130 } else { 7 }),
            "{output:?}"
        );
        match descendant.unwrap().read(&mut [0]) {
            Ok(0) => {}
            Err(error) if error.kind() == ErrorKind::ConnectionReset => {}
            result => panic!("delegated descendant survived Flux exit: {result:?}"),
        }
        let cleaned = Command::new(env!("CARGO_BIN_EXE_flux"))
            .arg("-C")
            .arg(&fixture.root)
            .arg("clean")
            .output()
            .unwrap();
        assert!(cleaned.status.success(), "{cleaned:?}");
    }
}

#[test]
fn direct_ctrl_c_drains_the_probe_or_suite_before_clean_can_proceed() {
    use std::time::{Duration, Instant};
    #[cfg(windows)]
    use {
        std::os::windows::{
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
            process::CommandExt,
        },
        windows_sys::Win32::{
            Foundation::WAIT_OBJECT_0,
            System::{
                Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent},
                Threading::{
                    CREATE_NEW_CONSOLE, CREATE_NEW_PROCESS_GROUP, OpenProcess, PROCESS_SYNCHRONIZE,
                    WaitForSingleObject,
                },
            },
        },
    };

    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    #[cfg(windows)]
    if std::env::var_os("FLUX_FIXTURE_PRIVATE_CONSOLE").is_none() {
        // An isolated console works even when the CI host has no attached terminal.
        let result = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "direct_ctrl_c_drains_the_probe_or_suite_before_clean_can_proceed",
            ])
            .env("FLUX_FIXTURE_PRIVATE_CONSOLE", "1")
            .creation_flags(CREATE_NEW_CONSOLE)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        return;
    }
    for phase in ["stall-probe", "stall-worker"] {
        let fixture = DirectSdk::new();
        let proof = fixture.record.with_extension("cancelled.json");
        let mut command = fixture.command();
        #[cfg(windows)]
        command.creation_flags(CREATE_NEW_PROCESS_GROUP);
        let mut flux = command
            .env("FAKE_SDK_MODE", phase)
            .env("FLUX_TEST_EVIDENCE", &proof)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let marker = fixture.record.with_extension("pid");
        let deadline = Instant::now() + Duration::from_secs(5);
        let pid = loop {
            if let Ok(contents) = fs::read_to_string(&marker)
                && let Ok(pid) = contents.parse::<u32>()
            {
                break pid;
            }
            if Instant::now() >= deadline || flux.try_wait().unwrap().is_some() {
                let _ = flux.kill();
                panic!(
                    "SDK phase did not start: {:?}",
                    flux.wait_with_output().unwrap()
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let clean = || {
            Command::new(env!("CARGO_BIN_EXE_flux"))
                .arg("-C")
                .arg(&fixture.root)
                .arg("clean")
                .output()
                .unwrap()
        };
        assert_clean_refuses(&fixture.root);
        #[cfg(unix)]
        // SAFETY: signal only the positive child PID just returned by spawn.
        assert_eq!(
            unsafe { libc::kill(flux.id() as libc::pid_t, libc::SIGINT) },
            0
        );
        #[cfg(windows)]
        let sdk_child = unsafe {
            // Keep a handle to the child that entered the barrier, not a reusable PID.
            let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            assert!(!handle.is_null());
            let handle = OwnedHandle::from_raw_handle(handle);
            assert_ne!(GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, flux.id()), 0);
            handle
        };
        let retired = wait_runner_condition(|| flux.try_wait().unwrap().is_some());
        if !retired {
            flux.kill().unwrap();
        }
        let stopped = flux.wait_with_output().unwrap();
        assert!(retired, "interrupted Flux did not exit: {stopped:?}");
        assert_eq!(stopped.status.code(), Some(130), "{stopped:?}");
        assert!(!String::from_utf8_lossy(&stopped.stderr).contains("using flutter test"));
        #[cfg(unix)]
        {
            // SAFETY: signal zero checks existence without signalling the recorded SDK PID.
            assert_eq!(unsafe { libc::kill(pid as libc::pid_t, 0) }, -1);
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ESRCH)
            );
        }
        #[cfg(windows)]
        // SAFETY: the child process handle remains valid until its scope ends.
        assert_eq!(
            unsafe { WaitForSingleObject(sdk_child.as_raw_handle(), 0) },
            WAIT_OBJECT_0
        );
        let proof: Value = serde_json::from_slice(&fs::read(proof).unwrap()).unwrap();
        assert_eq!(proof["exit_code"], 130);
        assert_eq!(proof["recoveries"], 0);
        assert_eq!(proof["cases"], json!([]));
        assert_eq!(fixture.delegations(), 0);
        assert!(fixture.root.join(".dart_tool/package_config.json").exists());
        let cleaned = clean();
        assert!(cleaned.status.success(), "{cleaned:?}");
        assert!(!fixture.root.join(".dart_tool").exists());
        assert!(fixture.root.join(".flux-test.lock").exists());
    }
}

#[test]
fn clean_refuses_evidence_creation_while_exclusive_project_guard_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sdk = root.join("flutter-sdk");
    fake_flutter(&sdk.join("bin"));
    fs::write(root.join("pubspec.yaml"), "name: example\nflutter: {}\n").unwrap();
    sdk_metadata(root, &[], &[], &[]);
    let guard = fs::File::create(root.join(".flux-test.lock")).unwrap();
    guard.lock().unwrap();
    let proof = root.join(".dart_tool/proof.json");

    for path in [&proof, &root.join(".dart_tool/missing/proof.json")] {
        let output = flux(root)
            .arg("--flutter")
            .env("FLUTTER_ROOT", &sdk)
            .env("FLUX_TEST_EVIDENCE", path)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("Project cleanup is active"));
        assert!(!path.exists(), "published evidence without project access");
    }

    drop(guard);
    let (output, evidence) = parity::evidence(
        flux(root).arg("--flutter").env("FLUTTER_ROOT", &sdk),
        &proof,
    );
    assert_eq!(output.status.code(), Some(7), "{output:?}");
    assert_eq!(evidence["route"], "flutter_fallback");
}

#[test]
fn clean_refuses_during_delegation_and_preserves_the_root_guard_afterward() {
    use std::io::{BufRead, BufReader};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sdk = root.join("flutter-sdk");
    launcher(
        &sdk.join("bin"),
        "#!/bin/sh\necho ready\nread -r reply\n[ \"$reply\" = finish ]\n",
        "@echo off\r\necho ready\r\nset /p answer=\r\nif not \"%answer%\"==\"finish\" exit /b 1\r\n",
    );
    fs::write(root.join("pubspec.yaml"), "name: example\nflutter: {}\n").unwrap();
    sdk_metadata(root, &[], &[], &[]);
    fs::create_dir(root.join("build")).unwrap();
    let outputs = [
        "build/generated.txt",
        ".dart_tool/package_graph.json",
        ".flutter-plugins",
        ".flutter-plugins-dependencies",
        ".packages",
        "pubspec.lock",
    ];
    for path in outputs
        .into_iter()
        .filter(|path| !path.starts_with(".dart_tool"))
    {
        fs::write(root.join(path), "before clean").unwrap();
    }
    let guard = root.join(".flux-test.lock");
    fs::write(&guard, "persistent guard").unwrap();

    let start = || {
        let mut running = flux(root)
            .arg("--flutter")
            .env("FLUTTER_ROOT", &sdk)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        BufReader::new(running.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready.trim(), "ready");
        running
    };
    let mut first = start();
    let mut second = start();
    let clean = |all| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
        command.arg("-C").arg(root.join("test")).arg("clean");
        if all {
            command.arg("--all");
        }
        command.output().unwrap()
    };
    let finish = if cfg!(windows) {
        "finish\r\n"
    } else {
        "finish\n"
    };
    let refused = clean(true);
    let remaining = outputs.map(|path| root.join(path).is_file());
    first
        .stdin
        .take()
        .unwrap()
        .write_all(finish.as_bytes())
        .unwrap();
    assert!(first.wait().unwrap().success());
    let still_refused = clean(false);
    second
        .stdin
        .take()
        .unwrap()
        .write_all(finish.as_bytes())
        .unwrap();
    assert!(second.wait().unwrap().success());

    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert_eq!(still_refused.status.code(), Some(1), "{still_refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("active"),
        "{refused:?}"
    );
    assert_eq!(remaining, [true; 6]);
    assert!(clean(false).status.success());
    assert!(root.join("pubspec.lock").is_file());
    assert!(clean(true).status.success());
    assert!(!root.join("pubspec.lock").exists());
    assert_eq!(fs::read_to_string(guard).unwrap(), "persistent guard");
}

#[cfg(unix)]
#[test]
fn ctrl_c_drains_the_flutter_launcher_and_its_descendant_before_releasing_the_guard() {
    use std::io::{BufRead, BufReader};
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sdk = root.join("flutter-sdk");
    launcher(
        &sdk.join("bin"),
        "#!/bin/sh\n\
         trap 'echo interrupted > cancelled; exit 42' INT\n\
         exec 3<&0\n\
         /bin/sh -c 'trap \"\" INT; echo $$; read -r reply' <&3 &\n\
         wait\n",
        "",
    );
    fs::write(root.join("pubspec.yaml"), "name: example\nflutter: {}\n").unwrap();
    sdk_metadata(root, &[], &[], &[]);
    let mut running = flux(root)
        .arg("--flutter")
        .env("FLUTTER_ROOT", sdk)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = running.stdin.take().unwrap();
    let mut ready = String::new();
    let mut output = BufReader::new(running.stdout.take().unwrap());
    output.read_line(&mut ready).unwrap();
    let descendant: libc::pid_t = ready.trim().parse().expect("descendant is reading stdin");
    assert!(
        Command::new("/bin/kill")
            .arg("-INT")
            .arg(running.id().to_string())
            .status()
            .unwrap()
            .success()
    );

    let limit = Instant::now() + Duration::from_secs(4);
    let status = loop {
        if let Some(status) = running.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= limit {
            running.kill().unwrap();
            running.wait().unwrap();
            panic!("Flux did not drain the delegated child after SIGINT");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    // SAFETY: signal zero checks the PID printed by the descendant without signaling it.
    let descendant_gone = unsafe { libc::kill(descendant, 0) } == -1
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
    drop(input);
    ready.clear();
    output.read_line(&mut ready).unwrap();
    assert_eq!(status.code(), Some(130), "{status:?}");
    assert!(
        descendant_gone,
        "Flutter descendant {descendant} was still alive when Flux released the guard"
    );
    assert_eq!(
        fs::read_to_string(root.join("cancelled")).unwrap().trim(),
        "interrupted"
    );
    let cleaned = Command::new(env!("CARGO_BIN_EXE_flux"))
        .arg("-C")
        .arg(root)
        .arg("clean")
        .output()
        .unwrap();
    assert!(cleaned.status.success(), "{cleaned:?}");
}

#[cfg(unix)]
#[test]
fn tty_ctrl_c_cancels_a_launcher_that_ignores_sigint() {
    tty_cancellation("trap '' INT", false);
}

#[cfg(unix)]
#[test]
fn tty_ctrl_c_returns_130_even_when_the_launcher_exits_successfully() {
    tty_cancellation("trap 'echo graceful-exit >&2; exit 0' INT", true);
}

#[cfg(unix)]
fn tty_cancellation(launcher_trap: &str, graceful: bool) {
    use std::fs::File;
    use std::os::fd::FromRawFd;
    use std::os::unix::process::CommandExt;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sdk = root.join("flutter-sdk");
    launcher(
        &sdk.join("bin"),
        &format!(
            "#!/bin/sh\n\
             {launcher_trap}\n\
             echo 'flutter stdin ready'\n\
             read -r reply || exit 94\n\
             printf 'flutter read: %s\\n' \"$reply\" >&2\n\
             /bin/sh -c 'trap \"\" INT; echo \"$$\" > descendant; \
               echo \"descendant ready\"; exec /bin/sleep 30' &\n\
             wait\n"
        ),
        "",
    );
    fs::write(root.join("pubspec.yaml"), "name: example\nflutter: {}\n").unwrap();
    sdk_metadata(root, &[], &[], &[]);

    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty fills two owned fds; null optional pointers request defaults.
    unsafe {
        assert_eq!(
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ),
            0,
            "{}",
            std::io::Error::last_os_error()
        );
    }
    // SAFETY: both descriptors came from this successful openpty call.
    let (mut terminal, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
    // SAFETY: the exec callback only calls async-signal-safe operations to set up the PTY.
    let mut shell = unsafe {
        Command::new("/bin/bash")
            .args([
                "--noprofile",
                "--norc",
                "-i",
                "-c",
                "\"$@\"; printf 'flux status: %s\\n' \"$?\"; \
                 read -r reply && printf 'shell read: %s\\n' \"$reply\"",
                "pty-shell",
                env!("CARGO_BIN_EXE_flux"),
            ])
            .args(flux(root).arg("--flutter").get_args())
            .env_clear()
            .env("FLUTTER_ROOT", sdk)
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave)
            .pre_exec(|| {
                if libc::setsid() == -1
                    || libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) == -1
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            })
            .spawn()
            .unwrap()
    };

    let mut transcript = Vec::new();
    let result = (|| {
        expect_terminal_output(&mut terminal, &mut transcript, "flutter stdin ready")?;
        terminal.write_all(b"test input\n")?;
        expect_terminal_output(&mut terminal, &mut transcript, "flutter read: test input")?;
        expect_terminal_output(&mut terminal, &mut transcript, "descendant ready")?;
        terminal.write_all(b"\x03")?;
        expect_terminal_output(&mut terminal, &mut transcript, "flux status: ")?;
        terminal.write_all(b"back at the shell\n")?;
        expect_terminal_output(
            &mut terminal,
            &mut transcript,
            "shell read: back at the shell",
        )
    })();
    if result.is_err() {
        // In a failing case, hang up the foreground job and stop the test shell.
        drop(terminal);
        let _ = shell.kill();
    }
    let status = shell.wait().unwrap();
    let transcript = String::from_utf8_lossy(&transcript);
    assert!(result.is_ok(), "{result:?}\n{transcript}");
    assert!(status.success(), "{status:?}\n{transcript}");
    assert!(transcript.contains("flux status: 130\r\n"), "{transcript}");
    if graceful {
        assert!(transcript.contains("graceful-exit"), "{transcript}");
    }

    let descendant: libc::pid_t = fs::read_to_string(root.join("descendant"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: signal zero tests whether the descendant still exists without signaling it.
    assert_eq!(unsafe { libc::kill(descendant, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    let cleaned = Command::new(env!("CARGO_BIN_EXE_flux"))
        .arg("-C")
        .arg(root)
        .arg("clean")
        .output()
        .unwrap();
    assert!(cleaned.status.success(), "{cleaned:?}");
}

#[cfg(unix)]
fn expect_terminal_output(
    terminal: &mut std::fs::File,
    transcript: &mut Vec<u8>,
    marker: &str,
) -> std::io::Result<()> {
    use std::io::{self, Read};
    use std::os::fd::AsRawFd;
    use std::time::{Duration, Instant};

    let limit = Instant::now() + Duration::from_secs(4);
    while !String::from_utf8_lossy(transcript).contains(marker) {
        let remaining = limit.saturating_duration_since(Instant::now());
        let mut poll = libc::pollfd {
            fd: terminal.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll receives one live pollfd.
        match unsafe { libc::poll(&mut poll, 1, remaining.as_millis() as i32) } {
            0 => return Err(io::Error::new(io::ErrorKind::TimedOut, marker)),
            -1 => return Err(io::Error::last_os_error()),
            _ => {}
        }
        let mut buf = [0; 512];
        let count = terminal.read(&mut buf)?;
        if count == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, marker));
        }
        transcript.extend_from_slice(&buf[..count]);
    }
    Ok(())
}

#[test]
fn forwards_original_arguments_including_the_separator_and_omits_only_flux_controls() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sdk = root.join("flutter-sdk");
    fake_flutter(&sdk.join("bin"));
    fs::write(root.join("pubspec.yaml"), "name: example\nflutter: {}\n").unwrap();
    sdk_metadata(root, &[], &[], &[]);
    fs::create_dir(root.join("nested")).unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_flux"))
        .env("FLUTTER_ROOT", sdk)
        .current_dir(root.join("nested"))
        .args([
            "test",
            "--machine",
            "--flutter",
            "test/a suite",
            "--other",
            "--no-cache",
            "value with spaces",
            "--no-daemon",
            "--verbose",
            "-C",
            "..",
            "--no-pub",
            "--",
            "--flutter",
            "--pub",
            "--packages",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(7), "{result:?}");
    assert_eq!(
        String::from_utf8_lossy(&result.stdout)
            .lines()
            .collect::<Vec<_>>(),
        [
            "test",
            "--no-pub",
            "--machine",
            "test/a suite",
            "--other",
            "value with spaces",
            "--no-pub",
            "--",
            "--flutter",
            "--pub",
            "--packages"
        ]
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("flutter test --no-pub"), "{stderr}");
    assert!(stderr.contains("flutter output"), "{stderr}");
}

#[test]
fn flutter_option_values_are_not_flux_controls_or_conflicting_flags() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sdk = root.join("flutter-sdk");
    fake_flutter(&sdk.join("bin"));
    fs::write(root.join("pubspec.yaml"), "name: example\nflutter: {}\n").unwrap();
    sdk_metadata(root, &[], &[], &[]);

    let args = [
        "--plain-name",
        "--flutter",
        "--name",
        "--pub",
        "--tags",
        "--packages",
        "-t",
        "--verbose",
        "-x",
        "-C",
        "--dart-define=NAME=--flutter",
        "-x--no-cache",
        "--plain-name",
        "--",
        "--no-daemon",
        "--",
        "-C",
    ];
    let result = flux(root)
        .env("FLUTTER_ROOT", sdk)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(7), "{result:?}");
    assert_eq!(
        String::from_utf8_lossy(&result.stdout)
            .lines()
            .collect::<Vec<_>>(),
        [
            "test",
            "--no-pub",
            "--plain-name",
            "--flutter",
            "--name",
            "--pub",
            "--tags",
            "--packages",
            "-t",
            "--verbose",
            "-x",
            "-C",
            "--dart-define=NAME=--flutter",
            "-x--no-cache",
            "--plain-name",
            "--",
            "--",
            "-C",
        ]
    );
    assert_eq!(
        String::from_utf8_lossy(&result.stderr).trim(),
        "flutter output"
    );
}

#[test]
fn refuses_pub_even_after_a_literal_separator_value() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sdk = root.join("flutter-sdk");
    fake_flutter(&sdk.join("bin"));
    fs::write(root.join("pubspec.yaml"), "name: example\nflutter: {}\n").unwrap();
    sdk_metadata(root, &[], &[], &[]);

    for args in [
        &["--plain-name", "--", "--pub"][..],
        &["--pub"],
        &["--future-option", "--", "--pub"],
        &["--future-option", "--plain-name", "--pub"],
    ] {
        let result = flux(root)
            .env("FLUTTER_ROOT", &sdk)
            .args(args)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(1), "{args:?}: {result:?}");
        assert!(result.stdout.is_empty(), "{result:?}");
        assert!(
            stderr.contains("--pub") && stderr.contains("flux get"),
            "{stderr}"
        );
    }
}

#[test]
fn refuses_unvalidated_package_config_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sdk = root.join("flutter-sdk");
    fake_flutter(&sdk.join("bin"));
    fs::write(root.join("pubspec.yaml"), "name: example\nflutter: {}\n").unwrap();
    sdk_metadata(root, &[], &[], &[]);
    fs::write(root.join("alternate.json"), "{}").unwrap();

    for args in [
        &["--packages", "alternate.json"][..],
        &[
            "--flutter",
            "test/suite_test.dart",
            "--packages=alternate.json",
        ],
        &["--plain-name", "--", "--packages", "alternate.json"],
    ] {
        let result = flux(root)
            .env("FLUTTER_ROOT", &sdk)
            .args(args)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(1), "{args:?}: {result:?}");
        assert!(result.stdout.is_empty(), "{result:?}");
        assert!(
            stderr.contains("--packages") && stderr.contains("package_config.json"),
            "{stderr}"
        );
    }
}

#[test]
fn rejects_missing_graph_before_launching_flutter() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sdk = root.join("flutter-sdk");
    fake_flutter(&sdk.join("bin"));
    fs::write(root.join("pubspec.yaml"), "name: example\nflutter: {}\n").unwrap();
    fs::create_dir(root.join(".dart_tool")).unwrap();
    let config = root.join(".dart_tool/package_config.json");
    let original = r#"{"configVersion":2,"packages":[{"name":"example","rootUri":"../","packageUri":"lib/","languageVersion":"3.4"}],"generator":"pub"}"#;
    fs::write(&config, original).unwrap();

    let result = flux(root).env("FLUTTER_ROOT", sdk).output().unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(result.stdout.is_empty(), "{result:?}");
    assert_eq!(
        String::from_utf8_lossy(&result.stderr).trim(),
        "error: Package graph is outdated. Run `flux get` before testing."
    );
    assert_eq!(fs::read_to_string(config).unwrap(), original);
    assert!(!root.join(".dart_tool/package_graph.json").exists());
}

#[test]
fn admits_root_dev_closure_but_rejects_inconsistent_metadata_even_when_forced() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sdk = root.join("flutter-sdk");
    fake_flutter(&sdk.join("bin"));
    fs::write(
        root.join("pubspec.yaml"),
        "name: example\nflutter: {}\ndev_dependencies:\n  helper: {path: packages/helper}\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("packages/helper")).unwrap();
    fs::write(
        root.join("packages/helper/pubspec.yaml"),
        "name: helper\ndependencies:\n  asset: {path: ../asset}\ndev_dependencies:\n  unused: {path: ../unused}\n",
    ).unwrap();
    sdk_metadata(
        root,
        &[],
        &["helper"],
        &[
            ("helper", "packages/helper", &["asset"]),
            ("asset", "packages/asset", &[]),
        ],
    );
    let graph_file = root.join(".dart_tool/package_graph.json");
    let config_file = root.join(".dart_tool/package_config.json");
    let mut graph: Value = serde_json::from_slice(&fs::read(&graph_file).unwrap()).unwrap();
    let config: Value = serde_json::from_slice(&fs::read(&config_file).unwrap()).unwrap();
    // A transitive dev edge is not part of the root's closure even when present.
    graph["packages"][1]["devDependencies"] = json!(["unused"]);
    fs::write(&graph_file, serde_json::to_vec(&graph).unwrap()).unwrap();
    fs::create_dir(root.join("test")).unwrap();
    fs::write(root.join("test/widget_test.dart"), "void main() {}\n").unwrap();

    let run = |args: &[&str]| {
        flux(root)
            .env("FLUTTER_ROOT", &sdk)
            .args(args)
            .output()
            .unwrap()
    };
    let valid = run(&[]);
    assert_eq!(valid.status.code(), Some(7), "{valid:?}");

    type MetadataMutation = fn(&mut Value, &mut Value);
    let cases: [(&str, MetadataMutation); 9] = [
        ("legacy dev key", |g, _| {
            let project = g["packages"][0].as_object_mut().unwrap();
            let dev = project.remove("devDependencies").unwrap();
            project.insert("dev_dependencies".into(), dev);
        }),
        ("missing root dev edge", |g, _| {
            g["packages"][0]["devDependencies"] = json!([])
        }),
        ("wrong root", |g, _| g["roots"] = json!(["helper"])),
        ("omitted transitive edge", |g, _| {
            g["packages"][1]["dependencies"] = json!([])
        }),
        ("missing reachable graph row", |g, _| {
            g["packages"].as_array_mut().unwrap().pop();
        }),
        ("duplicate reachable graph row", |g, _| {
            let row = g["packages"][2].clone();
            g["packages"].as_array_mut().unwrap().push(row);
        }),
        ("missing reachable config row", |_, c| {
            c["packages"].as_array_mut().unwrap().pop();
        }),
        ("wrong root location", |_, c| {
            c["packages"][0]["rootUri"] = json!("../packages/helper")
        }),
        ("invalid language version", |_, c| {
            c["packages"][2]["languageVersion"] = json!("broken")
        }),
    ];
    for (case, corrupt) in cases {
        let (mut graph, mut config) = (graph.clone(), config.clone());
        corrupt(&mut graph, &mut config);
        let graph = serde_json::to_vec(&graph).unwrap();
        let config = serde_json::to_vec(&config).unwrap();
        fs::write(&graph_file, &graph).unwrap();
        fs::write(&config_file, &config).unwrap();

        let result = run(&["--flutter", "--machine"]);
        assert_eq!(result.status.code(), Some(1), "{case}: {result:?}");
        assert!(result.stdout.is_empty(), "{case}: {result:?}");
        assert_eq!(
            String::from_utf8_lossy(&result.stderr).trim(),
            "error: Package graph is outdated. Run `flux get` before testing.",
            "{case}",
        );
        assert_eq!(fs::read(&graph_file).unwrap(), graph, "{case}");
        assert_eq!(fs::read(&config_file).unwrap(), config, "{case}");
    }
}

#[test]
fn rejects_stale_locations_for_root_and_transitive_path_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sdk = root.join("flutter-sdk");
    fake_flutter(&sdk.join("bin"));
    let root_manifest = root.join("pubspec.yaml");
    let overrides = root.join("pubspec_overrides.yaml");
    let helper = root.join("packages/helper/pubspec.yaml");
    let asset_path = root.join("packages/asset new");
    fs::create_dir_all(helper.parent().unwrap()).unwrap();
    fs::create_dir_all(&asset_path).unwrap();
    fs::write(
        asset_path.join("pubspec.yaml"),
        "name: asset\nversion: 0.0.0\nenvironment: {sdk: '>=3.0.0 <4.0.0'}\n",
    )
    .unwrap();
    let old_edge = "name: helper\ndependencies:\n  asset: {path: '../asset old'}\ndev_dependencies:\n  unused:\n    git: {url: 'https://example.invalid/unused', tag_pattern: 'v{{version}}'}\n";
    let new_edge = "name: helper\ndependencies:\n  asset: {path: '../asset new'}\n";
    fs::write(&helper, old_edge).unwrap();

    for section in [
        "dependencies",
        "dev_dependencies",
        "dependency_overrides",
        "transitive",
        "pubspec_overrides.yaml",
    ] {
        let (main, dev, original, edited) = match section {
            "dependencies" => (
                &["asset"][..],
                &[][..],
                "dependencies:\n  asset: {path: 'packages/asset old'}\n",
                "dependencies:\n  asset: {path: 'packages/asset new'}\n",
            ),
            "dev_dependencies" => (
                &[][..],
                &["asset"][..],
                "dev_dependencies:\n  asset: {path: 'packages/asset old'}\n",
                "dev_dependencies:\n  asset: {path: 'packages/asset new'}\n",
            ),
            "dependency_overrides" => (
                &["asset"][..],
                &[][..],
                "dependencies:\n  asset: {path: 'packages/asset new'}\ndependency_overrides:\n  asset: {path: 'packages/asset old'}\n",
                "dependencies:\n  asset: {path: 'packages/asset new'}\ndependency_overrides:\n  asset: {path: 'packages/asset new'}\n",
            ),
            "transitive" => (
                &["helper"][..],
                &[][..],
                "dependencies:\n  helper: {path: packages/helper}\n",
                "dependencies:\n  helper: {path: packages/helper}\n",
            ),
            _ => (
                &["asset"][..],
                &[][..],
                "dependencies:\n  asset: {path: 'packages/asset old'}\ndependency_overrides:\n  asset: {path: 'packages/asset old'}\n",
                "dependencies:\n  asset: {path: 'packages/asset old'}\ndependency_overrides:\n  asset: {path: 'packages/asset old'}\n",
            ),
        };
        let write_root = |edges| {
            fs::write(
                &root_manifest,
                format!(
                    "name: example\nflutter: {{}}\nenvironment: {{sdk: '>=3.0.0 <4.0.0'}}\n{edges}"
                ),
            )
            .unwrap();
        };
        write_root(original);
        let write_override = |path| {
            fs::write(
                &overrides,
                format!("dependency_overrides:\n  asset: {{path: 'packages/asset {path}'}}\n"),
            )
            .unwrap();
        };
        if section == "pubspec_overrides.yaml" {
            write_override("old");
        }
        sdk_metadata(
            root,
            main,
            dev,
            &[
                ("helper", "packages/helper", &["asset"]),
                ("asset", "packages/asset old", &[]),
            ],
        );
        let get = || {
            Command::new(env!("CARGO_BIN_EXE_flux"))
                .args(["get", "--dart-version", "3.8.0", "-C"])
                .arg(root)
                .env("FLUTTER_ROOT", &sdk)
                .env("PUB_CACHE", root.join("pub-cache"))
                .env("XDG_CACHE_HOME", root.join("metadata-cache"))
                .output()
                .unwrap()
        };
        if section == "pubspec_overrides.yaml" {
            fs::copy(
                asset_path.join("pubspec.yaml"),
                root.join("packages/asset old/pubspec.yaml"),
            )
            .unwrap();
            let seeded = get();
            assert!(seeded.status.success(), "{seeded:?}");
        }
        let config = root.join(".dart_tool/package_config.json");
        let before = fs::read(&config).unwrap();
        let run = || {
            flux(root)
                .env("FLUTTER_ROOT", &sdk)
                .arg("--flutter")
                .output()
                .unwrap()
        };
        let valid = run();
        assert_eq!(valid.status.code(), Some(7), "{section}: {valid:?}");

        write_root(edited);
        if section == "transitive" {
            fs::write(&helper, new_edge).unwrap();
        }
        if section == "pubspec_overrides.yaml" {
            write_override("new");
        }
        let stale = run();
        assert_eq!(stale.status.code(), Some(1), "{section}: {stale:?}");
        assert!(stale.stdout.is_empty(), "{section}: {stale:?}");
        assert!(
            String::from_utf8_lossy(&stale.stderr).contains("Run `flux get`"),
            "{stale:?}"
        );
        assert_eq!(fs::read(config).unwrap(), before, "{section}");
        if section == "pubspec_overrides.yaml" {
            let repaired = get();
            assert!(repaired.status.success(), "{repaired:?}");
            assert_eq!(run().status.code(), Some(7));
            fs::remove_file(root.join(".dart_tool/package_graph.json")).unwrap();
            let warm = get();
            assert!(warm.status.success(), "{warm:?}");
            assert_eq!(run().status.code(), Some(7));
        }
    }
}

#[test]
fn runs_flutter_from_relative_sdk_root_and_preserves_output_and_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sdk = root.join("flutter sdk");
    fake_flutter(&sdk.join("bin"));
    fs::write(
        root.join("pubspec.yaml"),
        "name: example\ndev_dependencies:\n  flutter_test: {sdk: flutter}\n",
    )
    .unwrap();
    sdk_metadata(
        root,
        &[],
        &["flutter_test"],
        &[("flutter_test", "sdk_flutter_test", &[])],
    );

    let file = Path::new("test").join("name with spaces_test.dart");
    let result = flux(root)
        .current_dir(root.join("test"))
        .env("FLUTTER_ROOT", Path::new("..").join("flutter sdk"))
        .arg(&file)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(7), "{result:?}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        ["test", "--no-pub", file.to_str().unwrap()]
    );
    assert_eq!(
        String::from_utf8_lossy(&result.stderr).trim(),
        "flutter output"
    );
}

#[test]
fn discovers_flutter_on_path_and_leaves_test_discovery_to_flutter() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") == Some("1") {
        // The direct runner reports Flutter's empty-selection diagnostic itself.
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let bin = root.join("path-bin");
    fake_flutter(&bin);

    for declaration in [
        "environment:\n  flutter: '>=3.0.0'\n",
        "dependencies:\n  flutter: {sdk: flutter}\n",
        "dependency_overrides:\n  flutter: {sdk: flutter}\n",
        "flutter:\n  uses-material-design: true\n",
    ] {
        fs::write(
            root.join("pubspec.yaml"),
            format!("name: example\n{declaration}"),
        )
        .unwrap();
        if declaration.starts_with("dependencies:") {
            sdk_metadata(root, &["flutter"], &[], &[("flutter", "sdk_flutter", &[])]);
        } else {
            sdk_metadata(root, &[], &[], &[]);
        }
        let result = flux(root)
            .env("FLUTTER_ROOT", root.join("invalid-sdk"))
            .env("PATH", &bin)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(7), "{declaration}: {result:?}");
        assert_eq!(
            String::from_utf8_lossy(&result.stdout)
                .lines()
                .collect::<Vec<_>>(),
            ["test", "--no-pub"]
        );
    }
}

#[test]
fn detects_a_transitive_flutter_sdk_dependency_before_or_after_dependency_setup() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") == Some("1") {
        // The direct runner reports Flutter's empty-selection diagnostic itself.
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sdk = root.join("flutter-sdk");
    fake_flutter(&sdk.join("bin"));

    let run = || flux(root).env("FLUTTER_ROOT", &sdk).output().unwrap();
    fs::create_dir_all(root.join("packages/helper")).unwrap();
    fs::create_dir_all(root.join("packages/widgets")).unwrap();
    fs::write(
        root.join("pubspec.yaml"),
        "name: example\ndependencies:\n  helper: {path: packages/helper}\n",
    )
    .unwrap();
    fs::write(
        root.join("packages/helper/pubspec.yaml"),
        "name: helper\ndependencies:\n  widgets: {path: ../widgets}\n",
    )
    .unwrap();
    fs::write(
        root.join("packages/widgets/pubspec.yaml"),
        "name: widgets\ndependencies:\n  helper: {path: ../helper}\n  flutter: {sdk: flutter}\n",
    )
    .unwrap();
    let result = run();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("Run `flux get`"));

    fs::write(
        root.join("packages/widgets/pubspec.yaml"),
        "name: widgets\ndependencies:\n  helper: {path: ../helper}\ndev_dependencies:\n  flutter_test: {sdk: flutter}\n",
    )
    .unwrap();
    let result = run();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("no *_test.dart suites"));

    fs::write(
        root.join("pubspec.yaml"),
        "name: example\ndependencies:\n  widgets: ^1.0.0\n",
    )
    .unwrap();
    sdk_metadata(
        root,
        &["widgets"],
        &[],
        &[
            ("widgets", "packages/widgets", &["helper"]),
            ("helper", "packages/helper", &["widgets"]),
        ],
    );
    for lock in [
        "packages:\n  flutter:\n    dependency: transitive\n    description: flutter\n    source: sdk\n    version: '0.0.0'\n",
        "packages: {}\nsdks:\n  flutter: '>=3.0.0'\n",
    ] {
        fs::write(root.join("pubspec.lock"), lock).unwrap();
        let result = run();
        assert_eq!(result.status.code(), Some(7), "{result:?}");
    }
}

#[test]
fn an_empty_flutter_root_does_not_run_a_project_local_binary() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fake_flutter(&root.join("bin"));
    fs::write(root.join("pubspec.yaml"), "name: example\nflutter: {}\n").unwrap();
    sdk_metadata(root, &[], &[], &[]);

    let result = flux(root)
        .current_dir(root)
        .env("FLUTTER_ROOT", "")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("FLUTTER_ROOT"));
}

#[test]
fn reports_a_missing_flutter_sdk_instead_of_attempting_standalone_execution() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("pubspec.yaml"),
        "name: example\ndependencies:\n  flutter: {sdk: flutter}\n",
    )
    .unwrap();
    sdk_metadata(root, &["flutter"], &[], &[("flutter", "sdk_flutter", &[])]);

    let result = flux(root).output().unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("FLUTTER_ROOT") && stderr.contains("PATH"),
        "{stderr}"
    );
}
