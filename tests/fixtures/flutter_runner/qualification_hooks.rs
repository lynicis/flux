use super::*;
use sha2::{Digest, Sha256};

const LABEL: &str = "release-stock-hook-data";

#[test]
#[ignore = "release-only stock Flutter data-asset parity check"]
fn release_live_stock_bundle_data_matches_direct() {
    let (project, sdk) = direct_live_project();
    let root = project.path();
    let dependency = root.join("qualification_data");
    fs::create_dir_all(dependency.join("hook")).unwrap();
    let pins = live::dependencies(&sdk, &["hooks", "data_assets"]);
    fs::write(
        dependency.join("pubspec.yaml"),
        format!(
            "name: qualification_data\nenvironment:\n  sdk: '>=3.4.0 <4.0.0'\ndependencies:\n{pins}"
        ),
    )
    .unwrap();
    fs::write(
        dependency.join("hook/build.dart"),
        r#"import 'dart:io';
import 'package:data_assets/data_assets.dart';
import 'package:hooks/hooks.dart';

Future<void> main(List<String> args) async {
  Directory('.dart_tool').createSync();
  File('.dart_tool/hook-entry').writeAsStringSync('ran\n', mode: FileMode.append, flush: true);
  File(args.single.substring('--config='.length)).copySync('.dart_tool/input.json');
  late Uri result;
  await build(args, (input, output) async {
    result = input.outputFile;
    if (!input.config.buildDataAssets) return;
    final data = File.fromUri(input.outputDirectory.resolve('qualified.txt'));
    data.writeAsStringSync('data from a root dev dependency');
    output.assets.data.add(DataAsset(package: input.packageName, name: 'qualified.txt', file: data.uri));
  });
  File.fromUri(result).copySync('.dart_tool/output.json');
}
"#,
    )
    .unwrap();
    let manifest = root.join("pubspec.yaml");
    let spec = fs::read_to_string(&manifest).unwrap().replace(
        "dev_dependencies:\n",
        "dev_dependencies:\n  qualification_data:\n    path: qualification_data\n",
    );
    fs::write(manifest, spec).unwrap();
    let launcher = sdk.join(if cfg!(windows) {
        "bin/flutter.bat"
    } else {
        "bin/flutter"
    });
    let setup = Command::new(&launcher)
        .current_dir(root)
        .args(["pub", "get", "--offline"])
        .output()
        .unwrap();
    assert!(setup.status.success(), "{setup:?}");
    let version: Value = serde_json::from_reader(
        fs::File::open(sdk.join("bin/cache/flutter.version.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(version["channel"], "stable");
    for flag in ["FLUTTER_NATIVE_ASSETS", "FLUTTER_DART_DATA_ASSETS"] {
        assert!(std::env::var_os(flag).is_none(), "unset {flag}");
    }
    let config = Command::new(&launcher)
        .current_dir(root)
        .args(["config", "--list"])
        .output()
        .unwrap();
    assert!(config.status.success());
    let text = String::from_utf8(config.stdout).unwrap();
    let mut settings = BTreeMap::new();
    for (key, value) in text.lines().filter_map(|line| line.trim().split_once(": ")) {
        if matches!(key, "enable-native-assets" | "enable-dart-data-assets") {
            assert!(settings.insert(key, value).is_none());
        }
    }
    assert_eq!(settings["enable-native-assets"], "(Not set)");
    let enabled = match settings["enable-dart-data-assets"] {
        "(Not set) (Unavailable)" => false,
        "(Not set)" => true,
        other => panic!("unexpected data asset setting: {other}"),
    };
    fs::write(
        root.join("test/widget_test.dart"),
        r#"
import 'dart:convert';
import 'dart:io';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  test('matches stock hook data availability', () async {
    const key = 'packages/qualification_data/qualified.txt';
    final assets = await AssetManifest.loadFromAssetBundle(rootBundle);
    final listed = assets.listAssets().contains(key);
    final variants = assets.getAssetVariants(key)?.map((v) => v.key).toList();
    String? contents, error;
    try {
      contents = await rootBundle.loadString(key);
    } on FlutterError catch (e) {
      error = e.toString();
    }
    File('.dart_tool/lookup.json').writeAsStringSync(jsonEncode({
      'key': key, 'listed': listed, 'variants': variants, 'contents': contents, 'error': error,
    }));
    if (__DATA_ENABLED__) {
      expect(listed, isTrue);
      expect(variants, [key]);
      expect(contents, 'data from a root dev dependency');
    } else {
      expect(listed, isFalse);
      expect(variants, isNull);
      expect(error, startsWith('Unable to load asset: "$key".\nThe asset does not exist'));
    }
  });
}
"#
        .replace("__DATA_ENABLED__", if enabled { "true" } else { "false" }),
    )
    .unwrap();
    let mut commands = Value::Null;
    let compared = parity::compare(
        root,
        &sdk,
        LABEL,
        &["test/widget_test.dart"],
        Execution::COLD_HOOKS,
        |flux, flutter| {
            let args = |cmd: &Command| {
                cmd.get_args()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            };
            commands = json!({"flutter": args(flutter), "flux": args(flux)});
        },
    );
    assert!(compared.oracle.status.success(), "{:?}", compared.oracle);
    assert_eq!(
        compared.proof["hook_launches"],
        json!(["qualification_data"])
    );
    assert_eq!(compared.proof["cases"][0]["outcome"], "passed");
    let lock = fs::read(root.join("pubspec.lock")).unwrap();
    let mut evidence = json!({"settings": settings, "commands": commands, "sdk": version});
    for (runner, copy) in [("flutter", compared.reference.path()), ("flux", root)] {
        assert_eq!(fs::read(copy.join("pubspec.lock")).unwrap(), lock);
        let hooks = copy.join("qualification_data/.dart_tool");
        assert_eq!(fs::read(hooks.join("hook-entry")).unwrap(), b"ran\n");
        let read =
            |path| -> Value { serde_json::from_reader(fs::File::open(path).unwrap()).unwrap() };
        let input = read(hooks.join("input.json"));
        let types = &input["config"]["build_asset_types"];
        let expected = if enabled {
            json!(["code_assets/code", "data_assets/data"])
        } else {
            json!(["code_assets/code"])
        };
        assert_eq!(*types, expected, "{runner} hook input");
        evidence[runner] = json!({"input": input, "output": read(hooks.join("output.json")),
            "lookup": read(copy.join(".dart_tool/lookup.json"))});
    }
    if let Some(directory) = std::env::var_os("FLUX_PARITY_ARTIFACT_DIR") {
        let file = |ext: &str| Path::new(&directory).join(format!("{LABEL}.{ext}"));
        let mut digest = Sha256::new();
        let mut binary = fs::File::open(env!("CARGO_BIN_EXE_flux")).unwrap();
        std::io::copy(&mut binary, &mut digest).unwrap();
        evidence["flux_binary_sha256"] = json!(format!("{:x}", digest.finalize()));
        evidence["fixture_sha256"] = json!(flux::cache::sha256_hex(include_bytes!(
            "qualification_hooks.rs"
        )));
        fs::write(file("pubspec.lock"), lock).unwrap();
        fs::write(file("json"), serde_json::to_vec_pretty(&evidence).unwrap()).unwrap();
    }
}
