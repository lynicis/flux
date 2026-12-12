use std::fs;
use std::path::Path;
use std::process::Command;

fn flux(root: &Path) -> Command {
    fs::create_dir_all(root.join("test")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_flux"));
    command
        .env_clear()
        .env("PATH", root.join("no-sdk-on-path"))
        .arg("-C")
        .arg(root.join("test"))
        .arg("test");
    command
}

fn fake_flutter(bin: &Path) {
    fs::create_dir_all(bin).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let path = bin.join("flutter");
        fs::write(
            &path,
            "#!/bin/sh\n[ -f pubspec.yaml ] || exit 91\nprintf '%s\\n' \"$@\"\necho 'flutter output' >&2\nexit 7\n",
        )
        .unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(windows)]
    fs::write(
        bin.join("flutter.bat"),
        "@echo off\r\nif not exist pubspec.yaml exit /b 91\r\necho %~1\r\necho %~2\r\nif not \"%~3\"==\"\" echo %~3\r\necho flutter output 1>&2\r\nexit /b 7\r\n",
    )
    .unwrap();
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
        ["test", "--no-pub", root.join(&file).to_str().unwrap()]
    );
    assert_eq!(
        String::from_utf8_lossy(&result.stderr).trim(),
        "flutter output"
    );
}

#[test]
fn discovers_flutter_on_path_and_leaves_test_discovery_to_flutter() {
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
    assert_eq!(result.status.code(), Some(7), "{result:?}");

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

    let result = flux(root).output().unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("FLUTTER_ROOT") && stderr.contains("PATH"),
        "{stderr}"
    );
}
