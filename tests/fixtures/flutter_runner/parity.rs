use super::oracle::{oracle, oracle_defines};
use super::*;
use std::path::PathBuf;
use std::process::Output;

pub(super) fn evidence(command: &mut Command, path: &Path) -> (Output, Value) {
    let output = command.env("FLUX_TEST_EVIDENCE", path).output().unwrap();
    let bytes = fs::read(path)
        .unwrap_or_else(|error| panic!("missing execution evidence: {error}: {output:?}"));
    (output, serde_json::from_slice(&bytes).unwrap())
}

#[test]
fn direct_evidence_tracks_actual_work_without_exporting_defines() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let test_case =
        json!({"suite":"test/widget_test.dart", "name":"fixture case", "outcome":"passed"});
    let selected = json!([{"path":"test/widget_test.dart", "configuration":null}]);
    let mut file = PathBuf::from(&sdk.record);
    for (label, execution) in [
        ("cold", Execution::COLD),
        ("warm", Execution::WARM),
        (
            "refresh",
            Execution {
                sdk_probe: "refresh",
                kernel: &["refresh"],
                bundle: "refresh",
                native: "refresh",
                ..Execution::COLD
            },
        ),
    ] {
        file.set_extension(label);
        let mut command = sdk.command();
        command.args(["--no-daemon", "--dart-define=PRIVATE=super-secret-define"]);
        if label == "refresh" {
            command.arg("--no-cache");
        }
        let (output, proof) = evidence(&mut command, &file);
        assert!(output.status.success(), "{output:?}");
        assert_execution(&proof, execution, 0, label);
        assert_eq!(proof["selected"], selected);
        assert_eq!(proof["cases"], json!([test_case]));
        assert_eq!(proof["worker_launches"], json!(["test/widget_test.dart"]));
        assert!(
            !fs::read_to_string(&file)
                .unwrap()
                .contains("super-secret-define")
        );
        assert!(!String::from_utf8_lossy(&output.stdout).contains("\"route\""));
    }
    let (output, fallback) = evidence(
        sdk.command().arg("--flutter"),
        &file.with_extension("fallback"),
    );
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(fallback["route"], "flutter_fallback");
    assert_eq!(fallback["exit_code"], 7);
    assert_eq!(fallback["worker_launches"], json!([]));
    assert_eq!(fallback["compiler"], Value::Null);
    assert!(fallback["phases_us"]["delegation"].is_u64());
    assert_eq!(
        sdk.launches()
            .lines()
            .filter(|line| *line == "suite-compiler")
            .count(),
        2
    );
    assert_eq!(
        sdk.launches()
            .lines()
            .filter(|line| *line == "suite-worker")
            .count(),
        3
    );
    assert_eq!(sdk.delegations(), 1);

    let (output, redacted) = evidence(
        sdk.command()
            .args([
                "--reporter=expanded",
                "--dart-define=PRIVATE=prefix-v1.",
                "--dart-define=ALSO_PRIVATE=v1.secret-tail",
            ])
            .env("FAKE_SDK_CASE_NAME", "test name with prefix-v1.secret-tail"),
        &file.with_extension("redaction"),
    );
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("test name with prefix-v1.secret-tail")
    );
    let name = redacted["cases"][0]["name"].to_string();
    for sensitive in ["prefix-v1.", "secret-tail"] {
        assert!(!name.contains(sensitive), "evidence leaked {name}");
    }
}

#[test]
fn direct_parity_rejects_incorrect_cache_evidence() {
    if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        return;
    }
    let sdk = DirectSdk::new();
    let (output, proof) = evidence(
        sdk.command().arg("--no-daemon"),
        &sdk.record.with_extension("cold.json"),
    );
    assert!(output.status.success(), "{output:?}");
    assert_execution(&proof, Execution::COLD, 0, "cold");
    for (stage, decision) in [
        ("sdk_probe", json!(["hit"])),
        ("sdk_probe", Value::Null),
        ("kernel", json!(["miss", "miss"])),
        ("bundle", json!([false])),
        ("bundle_storage", json!(["hit"])),
        ("kernel_storage", json!(["hit"])),
        ("native", json!(["refresh"])),
        ("hooks", json!(["miss"])),
    ] {
        let mut invalid = proof.clone();
        invalid["cache"][stage] = decision;
        assert!(
            std::panic::catch_unwind(|| assert_execution(&invalid, Execution::COLD, 0, "cold"))
                .is_err(),
            "accepted incorrect {stage} cache evidence"
        );
    }
}

pub(super) struct Compared {
    pub direct: Output,
    pub proof: Value,
    pub reference: tempfile::TempDir,
    pub oracle: Output,
}

pub(super) fn compare(
    root: &Path,
    sdk: &Path,
    label: &str,
    args: &[&str],
    execution: Execution,
    configure: impl FnOnce(&mut Command, &mut Command),
) -> Compared {
    let reference = tempfile::Builder::new()
        .prefix("separate Flutter reference ")
        .tempdir_in(root.parent().unwrap())
        .unwrap();
    copy_project(root, reference.path(), root);

    let launcher = sdk.join(if cfg!(windows) {
        "bin/flutter.bat"
    } else {
        "bin/flutter"
    });
    let setup = Command::new(&launcher)
        .current_dir(reference.path())
        .args(["pub", "get", "--offline"])
        .output()
        .unwrap();
    assert!(setup.status.success(), "{setup:?}");
    let mut flutter = Command::new(launcher);
    flutter
        .current_dir(reference.path())
        .args(["test", "--no-pub", "--reporter", "json"])
        .args(args);

    let mut flux = Command::new(env!("CARGO_BIN_EXE_flux"));
    flux.env("FLUTTER_ROOT", sdk)
        .env("CI", "true")
        .env("XDG_CACHE_HOME", root.join("flux-cache"))
        .arg("-C")
        .arg(root)
        .args(["-v", "test"])
        .args(args);
    configure(&mut flux, &mut flutter);

    let scratch = tempfile::tempdir().unwrap();
    let artifacts = std::env::var_os("FLUX_PARITY_ARTIFACT_DIR")
        .map_or_else(|| scratch.path().to_owned(), PathBuf::from);
    fs::create_dir_all(&artifacts).unwrap();
    let file = |extension: &str| artifacts.join(format!("{label}.{extension}"));
    let reference_output = flutter.output().unwrap();
    fs::write(file("flutter.jsonl"), &reference_output.stdout).unwrap();
    fs::write(file("flutter.stderr"), &reference_output.stderr).unwrap();
    fs::write(
        file("flutter.exit"),
        format!("{:?}\n", reference_output.status.code()),
    )
    .unwrap();
    let (defines, flavor) = oracle_defines(root, &flutter);
    let (direct, proof) = evidence(&mut flux, &file("flux.json"));
    fs::write(file("flux.stdout"), &direct.stdout).unwrap();
    fs::write(file("flux.stderr"), &direct.stderr).unwrap();
    assert_eq!(
        direct.status.code(),
        reference_output.status.code(),
        "{label}: {direct:?}, oracle: {reference_output:?}"
    );
    let values = defines.into_iter().chain(flavor.as_deref());
    let expected = oracle(reference.path(), &reference_output.stdout, values);
    assert_execution(&proof, execution, direct.status.code().unwrap(), label);
    expected
        .compare(&proof)
        .unwrap_or_else(|error| panic!("{label}: {error:#}"));
    Compared {
        direct,
        proof,
        reference,
        oracle: reference_output,
    }
}

#[derive(Clone, Copy)]
pub(super) struct Execution {
    pub compiler: &'static str,
    pub sdk_probe: &'static str,
    pub kernel: &'static [&'static str],
    pub bundle: &'static str,
    pub native: &'static str,
    pub hooks: &'static str,
}

impl Execution {
    pub const COLD: Self = Self {
        compiler: "stateless",
        sdk_probe: "miss",
        kernel: &["miss"],
        bundle: "miss",
        native: "miss",
        hooks: "not_required",
    };

    pub const WARM: Self = Self {
        compiler: "disk",
        sdk_probe: "hit",
        kernel: &["hit"],
        bundle: "hit",
        native: "hit",
        hooks: "not_required",
    };

    pub const COLD_HOOKS: Self = Self {
        hooks: "miss",
        ..Self::COLD
    };
}

pub(super) fn assert_execution(proof: &Value, expected: Execution, code: i32, label: &str) {
    assert_eq!(proof["version"], 1, "{label}");
    assert_eq!(proof["route"], "direct", "{label}: {proof}");
    assert_eq!(proof["compiler"], expected.compiler, "{label}: {proof}");
    assert_eq!(proof["recoveries"], 0, "{label}: {proof}");
    assert_eq!(proof["exit_code"], code, "{label}");
    for phase in [
        "admission",
        "probe",
        "compiler",
        "bundle",
        "hooks",
        "native",
        "assembly",
        "workers",
        "total",
    ] {
        assert!(
            proof["phases_us"][phase].is_u64(),
            "{label}: missing phase {phase}"
        );
    }
    let cache = &proof["cache"];
    for (stage, decision) in [
        ("sdk_probe", expected.sdk_probe),
        ("bundle", expected.bundle),
        ("bundle_storage", "pinned"),
        ("native", expected.native),
        ("hooks", expected.hooks),
    ] {
        assert_eq!(cache[stage], json!([decision]), "{label}: {stage}");
    }
    assert_eq!(cache["kernel"], json!(expected.kernel), "{label}: kernel");
    let storage = &cache["kernel_storage"];
    assert!(
        *storage == json!(["pinned"])
            || expected.compiler != "disk" && *storage == json!(["private"]),
        "{label}: invalid kernel storage: {storage}"
    );
}

fn copy_project(source: &Path, destination: &Path, root: &Path) {
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let relative = path.strip_prefix(root).unwrap();
        if ["build", "flux-cache", ".flux-test.lock", ".dart_tool"]
            .iter()
            .any(|excluded| relative == Path::new(excluded))
        {
            continue;
        }
        let copy = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            fs::create_dir(&copy).unwrap();
            copy_project(&path, &copy, root);
        } else {
            fs::copy(path, copy).unwrap();
        }
    }
}
