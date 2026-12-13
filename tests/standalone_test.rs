use anyhow::{Context, Result, bail, ensure};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Instant;

const CALCULATOR: &str = include_str!("fixtures/standalone_test/calculator.dart");
const SUITE: &str = include_str!("fixtures/standalone_test/calculator_test.dart");
const CONFIG: &str = r#"{"configVersion":2,"packages":[
  {"name":"my_app","rootUri":"../","packageUri":"lib/"},
  {"name":"test","rootUri":"../not-copied-test-package/","packageUri":"lib/"},
  {"name":"helper","rootUri":"../local%20dependency","packageUri":"src"}
]}"#;

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for path in [".dart_tool", "lib", "test/nested", "local dependency/src"] {
        fs::create_dir_all(root.join(path)).unwrap();
    }
    fs::write(root.join("pubspec.yaml"), "name: my_app\n").unwrap();
    fs::write(root.join(".dart_tool/package_config.json"), CONFIG).unwrap();
    fs::write(root.join("lib/calculator.dart"), CALCULATOR).unwrap();
    fs::write(root.join("test/nested/calculator_test.dart"), SUITE).unwrap();
    dir
}

fn flux_command(binary: &Path, root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(binary);
    command
        .arg("-C")
        .arg(root.join("test"))
        .arg("test")
        .args(args)
        .env_clear()
        .env("PATH", root.join("no-sdk-on-path"));
    command
}

fn flux(root: &Path, args: &[&str]) -> Output {
    flux_command(Path::new(env!("CARGO_BIN_EXE_flux")), root, args)
        .output()
        .unwrap()
}

#[test]
#[ignore = "local timing benchmark; no SDK required"]
fn standalone_multi_suite_benchmark() -> Result<()> {
    let runs = match std::env::var("FLUX_BENCHMARK_RUNS") {
        Ok(value) => value
            .parse::<usize>()
            .context("parsing FLUX_BENCHMARK_RUNS")?,
        Err(std::env::VarError::NotPresent) => 5,
        Err(error) => return Err(error).context("reading FLUX_BENCHMARK_RUNS"),
    };
    ensure!(runs > 0, "FLUX_BENCHMARK_RUNS must be positive");

    let mut runners = Vec::new();
    if let Some(base) = std::env::var_os("FLUX_BENCHMARK_BASE") {
        ensure!(!base.is_empty(), "FLUX_BENCHMARK_BASE must not be empty");
        let base = Path::new(&base)
            .canonicalize()
            .context("resolving FLUX_BENCHMARK_BASE")?;
        ensure!(base.is_file(), "FLUX_BENCHMARK_BASE must be a file");
        runners.push(("baseline", base));
    }
    runners.push(("flux test", env!("CARGO_BIN_EXE_flux").into()));

    let helpers: String = (0..192)
        .map(|j| format!("int helper_{j}(int value) => value + {j};\n"))
        .collect();
    println!("\n| Workload | Runner | Median | Best |");
    println!("| --- | --- | ---: | ---: |");
    for (workload, suites, distinct) in [
        ("single", 1, false),
        ("shared imports", 128, false),
        ("distinct imports", 128, true),
    ] {
        let project = project();
        let root = project.path();
        fs::remove_file(root.join("test/nested/calculator_test.dart"))?;
        for i in 0..suites {
            let suffix = if distinct {
                format!("_{i:03}")
            } else {
                String::new()
            };
            if i == 0 || distinct {
                fs::write(root.join(format!("lib/helpers{suffix}.dart")), &helpers)?;
                fs::write(
                    root.join(format!("lib/calculator{suffix}.dart")),
                    format!("export 'helpers{suffix}.dart';\n{CALCULATOR}"),
                )?;
            }
            fs::write(
                root.join(format!("test/suite_{i:03}_test.dart")),
                SUITE.replace(
                    "my_app/calculator.dart",
                    &format!("my_app/calculator{suffix}.dart"),
                ),
            )?;
        }

        let n = runners.len();
        let mut commands = Vec::new();
        for (runner, binary) in &runners {
            let mut command = flux_command(binary, root, &[]);
            let output = command
                .output()
                .with_context(|| format!("warming {command:?}"))?;
            ensure!(
                output.status.success(),
                "{workload} / {runner} warm-up failed with {}:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            let passed = String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter(|line| line.starts_with("[PASS] "))
                .count();
            ensure!(
                passed == suites,
                "{workload} / {runner} warm-up: expected {suites} passing suites, got {passed}"
            );
            commands.push(command);
        }

        let mut samples = vec![Vec::with_capacity(runs); n];
        for round in 0..runs {
            for offset in 0..n {
                let index = (round % n + offset) % n;
                let command = &mut commands[index];
                let start = Instant::now();
                let output = command.output();
                let ms = start.elapsed().as_secs_f64() * 1000.0;
                let output = output.with_context(|| format!("running {command:?}"))?;
                if !output.status.success() {
                    bail!(
                        "{workload} / {} failed with {}:\n{}",
                        runners[index].0,
                        output.status,
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                samples[index].push(ms);
            }
        }

        for ((runner, _), samples) in runners.iter().zip(&mut samples) {
            samples.sort_by(f64::total_cmp);
            let len = samples.len();
            let median = (samples[(len - 1) / 2] + samples[len / 2]) / 2.0;
            let best = samples[0];
            println!("| {workload} | {runner} | {median:.3} ms | {best:.3} ms |");
        }
    }
    Ok(())
}

fn run_suite(body: &str) -> Output {
    let dir = project();
    fs::write(
        dir.path().join("test/nested/calculator_test.dart"),
        format!("import 'package:test/test.dart';\nvoid main() {{\n{body}\n}}\n"),
    )
    .unwrap();
    flux(dir.path(), &[])
}

#[test]
fn prefixes_nested_test_names_and_does_not_count_groups_as_tests() {
    let result = run_suite(
        "
        group('outer', () {
          group('inner', () {
            test('leaf', () { expect(2 + 3, 5); });
          });
          test('sibling', () { expect(1, 1); });
        });
        test('root', () { expect(2, 2); });
        ",
    );
    assert!(result.status.success(), "{result:?}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    let names: Vec<_> = stdout
        .lines()
        .map(|line| line.split_once(" (").unwrap().0)
        .collect();
    assert_eq!(
        names,
        [
            "[PASS] outer inner leaf",
            "[PASS] outer sibling",
            "[PASS] root"
        ]
    );
}

#[test]
fn runs_tests_with_unicode_and_escaped_punctuation_in_descriptions() {
    let result = run_suite(
        r#"
        group('İşlem → sürücü\'nün', () {
          test("\"\$50\" \\ 🚗", () {
            expect('sürücü\'nün', "sürücü'nün");
          });
        });
        "#,
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{stderr}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        stdout.starts_with(r#"[PASS] İşlem → sürücü\'nün \"$50\" \\ 🚗 ("#),
        "{stdout}"
    );
}

#[test]
fn runs_tests_with_literal_dollars_and_backslashes_in_raw_descriptions() {
    let result = run_suite(
        r#"
        group(r'${label}', () {
          test(r"C:\test\", () { expect(r'$name', '\$name'); });
        });
        "#,
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{stderr}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        stdout.starts_with(r"[PASS] ${label} C:\\test\\ ("),
        "{stdout}"
    );
}

#[test]
fn rejects_unsupported_string_forms_in_test_descriptions() {
    for (description, message) in [
        (r"'$name'", "interpolation"),
        (r"'\u2192'", "unsupported string escape"),
        ("r'''multiple'''", "multiline strings"),
        ("'first\nsecond'", "multiline strings"),
    ] {
        let result = run_suite(&format!("test({description}, () {{}});"));
        assert!(!result.status.success(), "{description}: {result:?}");
        assert!(result.stdout.is_empty(), "{description}: {result:?}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains(message), "{description}: {stderr}");
    }
}

#[test]
fn an_empty_group_description_still_prefixes_the_test_name() {
    let result = run_suite("group('', () { test('leaf', () { expect(1, 1); }); });");
    assert!(result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stdout).starts_with("[PASS]  leaf ("));
}

#[test]
fn runs_setup_for_each_test_even_when_registered_after_the_tests() {
    let result = run_suite(
        "group('scoped', () {
           test('first', () { expect(500, 600); });
           test('second', () { expect(500, 600); });
           setUp(() { expect(1, 2); });
         });
         test('outside', () { expect(1, 1); });",
    );
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(stdout.contains("[FAIL] scoped first"), "{result:?}");
    assert!(stdout.contains("[FAIL] scoped second"), "{stdout}");
    assert!(stdout.contains("[PASS] outside"), "{stdout}");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert_eq!(stderr.matches("calculator_test.dart:6:").count(), 2);
    assert!(!stderr.contains("expected 600"), "{stderr}");
}

#[test]
fn callbacks_share_mutable_late_locals_and_report_uninitialized_reads() {
    let result = run_suite(
        "late int shared;
         late int missing;
         test('writes', () { shared = 3; });
         test('reads and writes', () {
           expect(shared, 3);
           shared = shared + 1;
         });
         test('reads again', () { expect(shared, 4); });
         test('reads an uninitialized capture', () { expect(missing, 0); });
         test('can initialize that capture later', () { missing = 7; expect(missing, 7); });",
    );
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert_eq!(stdout.matches("[PASS]").count(), 4, "{result:?}");
    assert!(
        stdout.contains("[FAIL] reads an uninitialized capture"),
        "{stdout}"
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("calculator_test.dart:11:") && stderr.contains("late"),
        "{stderr}"
    );
}

#[test]
fn assignment_updates_the_binding_seen_by_an_already_registered_test() {
    let result = run_suite(
        "var value = 1;
         test('reads the updated local', () { expect(value, 2); });
         value = 2;",
    );
    assert!(result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stdout).contains("[PASS] reads the updated local"));
}

#[test]
fn nested_setups_run_in_order_and_initialize_shared_late_locals_before_every_test() {
    let result = run_suite(
        "late int value;
         group('inner', () {
           setUp(() { value = value * 2; });
           setUp(() { value = value + 3; });
           test('first', () { expect(value, 13); value = 99; });
           test('second', () { expect(value, 13); });
         });
         setUp(() { value = 5; });
         test('root', () { expect(value, 5); });",
    );
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        String::from_utf8_lossy(&result.stdout)
            .matches("[PASS]")
            .count(),
        3
    );
}

#[test]
fn rejects_bad_assignments_and_unsupported_callbacks_before_running_tests() {
    for (statement, message) in [
        ("final value = 1; value = 2;", "final"),
        (
            "late int value; value = false;",
            "expected `int`, got `bool`",
        ),
        ("late final int value;", "final"),
        ("setUp(() { missing(); });", "missing"),
        ("group('unused', () { () {}; });", "callbacks"),
    ] {
        let result = run_suite(&format!(
            "test('would pass', () {{ expect(1, 1); }});\n{statement}"
        ));
        assert_eq!(result.status.code(), Some(1), "{statement}: {result:?}");
        assert!(result.stdout.is_empty(), "{statement}: {result:?}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            stderr.contains("calculator_test.dart:4:") && stderr.contains(message),
            "{statement}: {stderr}"
        );
    }
}

#[test]
fn boolean_matchers_use_boolean_equality_and_respect_local_names() {
    let result = run_suite(
        "
        test('matching', () {
          expect(true, isTrue);
          expect(false, isFalse);
        });
        test('mismatch', () { expect(1, isTrue); });
        test('shadowed', () {
          final isTrue = 1;
          expect(1, isTrue);
        });
        ",
    );
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(stdout.contains("[PASS] matching"), "{result:?}");
    assert!(stdout.contains("[FAIL] mismatch"), "{stdout}");
    assert!(stdout.contains("[PASS] shadowed"), "{stdout}");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("calculator_test.dart:8:") && stderr.contains("expected true, got 1"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn reports_dangling_suite_links_and_still_runs_files_without_following_directories() {
    use std::os::unix::fs::symlink;

    let dir = project();
    let root = dir.path();
    fs::create_dir(root.join("outside")).unwrap();
    fs::write(root.join("outside/ignored_test.dart"), "not valid Dart").unwrap();
    symlink("missing.dart", root.join("test/broken_test.dart")).unwrap();
    symlink("../outside", root.join("test/dir_test.dart")).unwrap();
    symlink(
        "nested/calculator_test.dart",
        root.join("test/linked_test.dart"),
    )
    .unwrap();

    let result = flux(root, &[]);
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert_eq!(
        stdout.matches("[PASS] adds two numbers").count(),
        2,
        "{stdout}"
    );
    assert!(stdout.contains("linked_test.dart"), "{stdout}");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("broken_test.dart"), "{stderr}");
    assert!(stderr.contains("1 of 3 suites failed"), "{stderr}");
}

#[test]
fn executes_unchanged_dart_test_and_reacts_to_an_application_source_change() {
    let dir = project();
    let root = dir.path();
    let green = flux(root, &[]);
    assert!(green.status.success(), "{green:?}");
    assert!(String::from_utf8_lossy(&green.stdout).contains("[PASS] adds two numbers"));

    fs::write(
        root.join("lib/calculator.dart"),
        CALCULATOR.replace("left + right", "left - right"),
    )
    .unwrap();
    let red = flux(root, &[]);
    assert!(!red.status.success(), "{red:?}");
    assert!(String::from_utf8_lossy(&red.stdout).contains("[FAIL] adds two numbers"));
    let error = String::from_utf8_lossy(&red.stderr);
    assert!(
        error.contains("calculator_test.dart:7:") && error.contains("expected 5, got -1"),
        "{error}"
    );
    assert_eq!(
        fs::read_to_string(root.join("test/nested/calculator_test.dart")).unwrap(),
        SUITE
    );
    assert_eq!(
        fs::read_to_string(root.join(".dart_tool/package_config.json")).unwrap(),
        CONFIG
    );
    assert_eq!(fs::read_dir(root.join(".dart_tool")).unwrap().count(), 1);
    assert!(!root.join("pubspec.lock").exists());
}

#[test]
fn shared_imports_keep_suite_outcomes_independent() {
    let dir = project();
    let root = dir.path();
    fs::remove_file(root.join("test/nested/calculator_test.dart")).unwrap();
    fs::write(root.join("lib/calculator.dart"), "export 'math.dart';\n").unwrap();
    let math = root.join("lib/math.dart");
    fs::write(&math, CALCULATOR).unwrap();
    fs::write(
        root.join("test/a_test.dart"),
        SUITE
            .replace("adds two numbers", "expects 99")
            .replace("expect(result, 5)", "expect(result, 99)"),
    )
    .unwrap();
    fs::write(
        root.join("test/z_test.dart"),
        SUITE.replace("adds two numbers", "expects 5"),
    )
    .unwrap();

    let check = |expected: [&str; 2], summary: &str| {
        let result = flux(root, &[]);
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        let stdout = String::from_utf8_lossy(&result.stdout);
        let outcomes: Vec<_> = stdout
            .lines()
            .map(|line| line.split(" (").next().unwrap())
            .collect();
        assert_eq!(outcomes, expected, "{stdout}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains(summary), "{stderr}");
    };

    check(
        ["[FAIL] expects 99", "[PASS] expects 5"],
        "1 of 2 suites failed",
    );
    fs::write(math, CALCULATOR.replace("left + right", "left - right")).unwrap();
    check(
        ["[FAIL] expects 99", "[FAIL] expects 5"],
        "2 of 2 suites failed",
    );
}

#[test]
fn discovers_suites_recursively_and_explicit_selection_runs_only_that_file() {
    let dir = project();
    let root = dir.path();
    fs::write(root.join("test/helper.dart"), "not supported!").unwrap();
    fs::write(
        root.join("test/nested/a broken_test.dart"),
        SUITE
            .replace("expect(result, 5)", "expect(result, 99)")
            .replace("adds two numbers", "another test"),
    )
    .unwrap();
    let all = flux(root, &[]);
    let output = String::from_utf8_lossy(&all.stdout);
    assert!(
        !all.status.success()
            && output.contains("[FAIL] another test")
            && output.contains("[PASS] adds two numbers"),
        "{all:?}"
    );
    let selected = flux(root, &["test/nested/calculator_test.dart"]);
    assert!(selected.status.success(), "{selected:?}");
    assert!(!String::from_utf8_lossy(&selected.stdout).contains("another test"));

    let relative = Command::new(env!("CARGO_BIN_EXE_flux"))
        .current_dir(root.parent().unwrap())
        .arg("-C")
        .arg(root.file_name().unwrap())
        .args(["test", "test/nested/calculator_test.dart"])
        .env_clear()
        .output()
        .unwrap();
    assert!(relative.status.success(), "{relative:?}");
    assert!(String::from_utf8_lossy(&relative.stdout).contains("[PASS] adds two numbers"));

    let invalid = flux(root, &["missing.dart"]);
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("missing.dart"));
}

#[test]
fn follows_package_mappings_and_transitive_relative_imports_with_library_scope() {
    let dir = project();
    let root = dir.path();
    fs::write(root.join("lib/calculator.dart"), "import 'package:helper/math.dart';\nint add(int a, int b) { final int value = offset(a * b); return value - 1; }\n").unwrap();
    fs::write(root.join("local dependency/src/math.dart"), "import 'constant.dart';\nint offset(int number) => _bias(number, amount());\nint _bias(int a, int b) => a + b;\n").unwrap();
    fs::write(
        root.join("local dependency/src/constant.dart"),
        "int amount() => 3;\n",
    )
    .unwrap();
    fs::write(
        root.join("test/nested/calculator_test.dart"),
        SUITE.replace("expect(result, 5)", "expect(result, equals(8))"),
    )
    .unwrap();
    let result = flux(root, &[]);
    assert!(result.status.success(), "{result:?}");
}

#[test]
fn rejects_unsupported_code_even_in_uncalled_functions() {
    for (source, message) in [
        ("int unused() async => 0;", "async"),
        ("int unused() => unknown();", "unknown"),
        ("int unused() => 'zero';", "int"),
        ("int unused() => 1--2;", "--"),
        (
            "int unused(int a) { final int n = a; return missing(n); }",
            "missing",
        ),
    ] {
        let dir = project();
        fs::write(
            dir.path().join("lib/calculator.dart"),
            format!("{CALCULATOR}{source}\n"),
        )
        .unwrap();
        let result = flux(dir.path(), &[]);
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "{source}: {result:?}");
        assert!(
            error.contains("calculator.dart:2:") && error.contains(message),
            "{source}: {error}"
        );
        assert!(!String::from_utf8_lossy(&result.stdout).contains("[PASS]"));
    }
}

#[test]
fn reports_missing_imports_sdk_libraries_and_testing_apis_at_source_lines() {
    let dir = project();
    let root = dir.path();
    let suite = root.join("test/nested/calculator_test.dart");
    for (source, line, message) in [
        (
            SUITE.replace("my_app/calculator.dart", "unknown/calculator.dart"),
            2,
            "unknown",
        ),
        (format!("import 'dart:io';\n{SUITE}"), 1, "dart:io"),
        (
            SUITE.replace("expect(result, 5)", "expect(result, isNotNull)"),
            7,
            "isNotNull",
        ),
        (
            SUITE.replace("numbers', () {", "numbers', () async {"),
            5,
            "async",
        ),
        (
            SUITE.replace("import 'package:test/test.dart';", ""),
            5,
            "test",
        ),
    ] {
        fs::write(&suite, source).unwrap();
        let result = flux(root, &[]);
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "{result:?}");
        assert!(
            error.contains(&format!("calculator_test.dart:{line}:")) && error.contains(message),
            "{error}"
        );
        assert!(!String::from_utf8_lossy(&result.stdout).contains("[PASS]"));
    }
}

#[test]
fn rejects_empty_suites_and_stops_recursive_calls_without_crashing() {
    let dir = project();
    let root = dir.path();
    fs::write(
        root.join("lib/calculator.dart"),
        "int add(int a, int b) => add(b, a);\n",
    )
    .unwrap();
    let recursive = flux(root, &[]);
    assert_eq!(recursive.status.code(), Some(1), "{recursive:?}");
    let error = String::from_utf8_lossy(&recursive.stderr);
    assert!(
        error.contains("calculator.dart:1:") && error.contains("call depth"),
        "{error}"
    );
    fs::write(
        root.join("test/nested/calculator_test.dart"),
        "void main() {}\n",
    )
    .unwrap();
    let empty = flux(root, &[]);
    assert!(!empty.status.success(), "{empty:?}");
    assert!(String::from_utf8_lossy(&empty.stderr).contains("no tests"));
}

#[test]
fn uses_only_the_import_uri_written_in_source() {
    let dir = project();
    let root = dir.path();
    let suite = root.join("test/nested/calculator_test.dart");
    fs::write(
        &suite,
        SUITE.replace("calculator.dart'", "calculator.dart '"),
    )
    .unwrap();
    let output = flux(root, &[]);
    assert!(!output.status.success(), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("calculator_test.dart:2:") && error.contains("URI"),
        "{error}"
    );
}

#[test]
fn evaluates_each_test_callback_and_continues_after_a_failure() {
    let dir = project();
    let root = dir.path();
    fs::write(
        root.join("test/nested/calculator_test.dart"),
        r#"
import 'package:test/test.dart';
import 'package:my_app/calculator.dart';

/* An ignored /* nested */ comment. */
void main() {
  final label = "arithmetic";
  test('does not overflow silently', () {
    expect(9223372036854775807 + 1, 0);
  });
  test(label, () {
    var actual = (2 + 3) * 4 - -2;
    expect(actual, 22);
    expect(actual != add(10, 12), false);
    expect(label == 'arithmetic', true);
    expect('你好', equals('你好'));
    return;
  });
}
"#,
    )
    .unwrap();
    let output = flux(root, &[]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        stdout.contains("[FAIL] does not overflow silently")
            && stdout.contains("[PASS] arithmetic"),
        "{stdout}"
    );
    assert!(
        stderr.contains("calculator_test.dart:9:") && stderr.contains("integer overflow"),
        "{stderr}"
    );
}

#[test]
fn rejects_project_test_options_instead_of_silently_ignoring_them() {
    let dir = project();
    fs::write(
        dir.path().join("dart_test.yaml"),
        "tags:\n  slow:\n    skip: true\n",
    )
    .unwrap();
    let output = flux(dir.path(), &[]);
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("dart_test.yaml:1:"));
    assert!(output.stdout.is_empty());
}

#[test]
fn installs_package_configuration_and_runs_a_dependency_chain_without_an_sdk() {
    let dir = project();
    let root = dir.path();
    fs::remove_file(root.join(".dart_tool/package_config.json")).unwrap();
    fs::write(
        root.join("pubspec.yaml"),
        r#"
name: my_app
environment:
  sdk: '>=3.11.0 <4.0.0'
dependencies:
  is_even: {path: deps/is_even}
dev_dependencies:
  test: {path: deps/test}
"#,
    )
    .unwrap();
    for name in ["test", "is_even", "is_odd"] {
        let package = root.join("deps").join(name);
        fs::create_dir_all(package.join("lib/src")).unwrap();
        let deps = if name == "is_even" {
            "dependencies:\n  is_odd: {path: ../is_odd}\n"
        } else {
            ""
        };
        let sdk = if name == "is_even" {
            "^3.12.0"
        } else {
            "^3.0.0"
        };
        fs::write(
            package.join("pubspec.yaml"),
            format!("name: {name}\nversion: 1.0.1\nenvironment:\n  sdk: '{sdk}'\n{deps}"),
        )
        .unwrap();
    }
    fs::write(
        root.join("deps/is_even/lib/is_even.dart"),
        "library is_even;\nexport 'src/math.dart';\n",
    )
    .unwrap();
    fs::write(
        root.join("deps/is_even/lib/src/math.dart"),
        "import 'package:is_odd/is_odd.dart';\nbool isEven(int n) => !isOdd(n);\n",
    )
    .unwrap();
    fs::write(
        root.join("deps/is_odd/lib/is_odd.dart"),
        "library;\nexport 'src/math.dart';\n",
    )
    .unwrap();
    fs::write(
        root.join("deps/is_odd/lib/src/math.dart"),
        "bool isOdd(int n) => n % 2 != 0;\n",
    )
    .unwrap();
    fs::write(
        root.join("lib/calculator.dart"),
        include_str!("fixtures/hosted_test/lib/calculator.dart"),
    )
    .unwrap();
    fs::write(
        root.join("test/nested/calculator_test.dart"),
        include_str!("fixtures/hosted_test/test/calculator_test.dart"),
    )
    .unwrap();
    let get = |version: &str, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_flux"))
            .arg("-C")
            .arg(root)
            .args(["get", "--dart-version", version])
            .args(args)
            .env_clear()
            .env("PATH", root.join("no-sdk-on-path"))
            .env("PUB_CACHE", root.join("cache"))
            .env("XDG_CACHE_HOME", root.join("flux-cache"))
            .output()
            .unwrap()
    };
    let installed = get("3.12.0", &[]);
    assert!(installed.status.success(), "{installed:?}");
    for args in [&[][..], &["--offline"][..]] {
        let incompatible = get("3.11.0", args);
        assert!(!incompatible.status.success(), "{incompatible:?}");
        let error = String::from_utf8_lossy(&incompatible.stderr);
        let expected = if args.is_empty() {
            "is_even"
        } else {
            "out of date"
        };
        assert!(error.contains(expected), "{incompatible:?}");
        let incompatible = get("3.10.0", args);
        assert!(!incompatible.status.success(), "{incompatible:?}");
        assert!(
            String::from_utf8_lossy(&incompatible.stderr).contains("requires Dart"),
            "{incompatible:?}"
        );
    }
    let offline = get("3.12.0", &["--offline"]);
    assert!(offline.status.success(), "{offline:?}");
    let output = flux(root, &[]);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("[PASS] adds up to an even number"));
}

#[test]
fn modulo_uses_euclidean_remainders_and_reports_division_by_zero() {
    let dir = project();
    let root = dir.path();
    let suite = root.join("test/nested/calculator_test.dart");
    fs::write(&suite, SUITE.replace("expect(result, 5);", "expect(-result % -3, 1);\n    expect(!(-result % 2 == 0), true);\n    expect(-9223372036854775808 % -1, 0);")).unwrap();
    let output = flux(root, &[]);
    assert!(output.status.success(), "{output:?}");
    for (expression, line) in [("result % 0", 7), ("result\n      % 0", 8)] {
        fs::write(
            &suite,
            SUITE.replace("result, 5", &format!("{expression}, 5")),
        )
        .unwrap();
        let output = flux(root, &[]);
        assert!(!output.status.success(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains(&format!("calculator_test.dart:{line}:"))
                && error.contains("modulo by zero"),
            "{error}"
        );
    }
}

#[test]
fn negating_a_computed_minimum_integer_still_overflows() {
    let result =
        run_suite("test('overflow', () { final min = -9223372036854775808; expect(-min, 0); });");
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("integer overflow"));
}

#[test]
fn local_functions_shadow_re_exports_at_each_library_boundary() {
    let dir = project();
    let root = dir.path();
    for (name, source) in [
        ("calculator", "export 'facade.dart';\nexport 'shared.dart';"),
        (
            "facade",
            "export 'base.dart';\nint add(int a, int b) => a + b;",
        ),
        (
            "base",
            "export 'facade.dart';\nexport 'shared.dart';\nint add(int a, int b) => a - b;",
        ),
        ("shared", "int total() => 5;"),
    ] {
        fs::write(root.join(format!("lib/{name}.dart")), source).unwrap();
    }
    fs::write(
        root.join("test/nested/calculator_test.dart"),
        SUITE.replace("expect(result, 5)", "expect(result, total())"),
    )
    .unwrap();

    let result = flux(root, &[]);
    assert!(result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stdout).contains("[PASS] adds two numbers"));
}

#[test]
fn rejects_ambiguous_re_exports_and_does_not_import_private_functions() {
    let dir = project();
    let root = dir.path();
    fs::write(
        root.join("lib/calculator.dart"),
        "export 'one.dart';\nexport 'two.dart';\n",
    )
    .unwrap();
    fs::write(
        root.join("lib/one.dart"),
        "int add(int a, int b) => a + b;\nint _private() => 5;\n",
    )
    .unwrap();
    fs::write(
        root.join("lib/two.dart"),
        "int add(int a, int b) => a - b;\n",
    )
    .unwrap();
    let ambiguous = flux(root, &[]);
    let error = String::from_utf8_lossy(&ambiguous.stderr);
    assert!(
        !ambiguous.status.success()
            && error.contains("calculator.dart:")
            && error.contains("ambiguous"),
        "{ambiguous:?}"
    );
    fs::write(root.join("lib/calculator.dart"), "export 'one.dart';\n").unwrap();
    fs::write(
        root.join("test/nested/calculator_test.dart"),
        SUITE.replace("add(2, 3)", "_private()"),
    )
    .unwrap();
    let private = flux(root, &[]);
    let error = String::from_utf8_lossy(&private.stderr);
    assert!(
        !private.status.success()
            && error.contains("calculator_test.dart:6:")
            && error.contains("_private"),
        "{private:?}"
    );
}
