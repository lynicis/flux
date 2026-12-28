use super::*;

#[test]
#[ignore = "release-only positive stock Flutter data-asset parity check"]
fn release_live_stock_bundle_data_matches_direct() {
    let (project, sdk) = direct_live_project();
    let root = project.path();
    let dependency = root.join("qualification_data");
    fs::create_dir_all(dependency.join("hook")).unwrap();
    fs::write(
        dependency.join("pubspec.yaml"),
        "name: qualification_data\nenvironment:\n  sdk: '>=3.4.0 <4.0.0'\ndependencies:\n  hooks: 2.2.0\n  data_assets: 0.20.0\n",
    ).unwrap();
    fs::write(
        dependency.join("hook/build.dart"),
        r#"import 'dart:io';
import 'package:data_assets/data_assets.dart';
import 'package:hooks/hooks.dart';

Future<void> main(List<String> args) => build(args, (input, output) async {
  Directory('.dart_tool').createSync();
  File('.dart_tool/hook-entry').writeAsStringSync('ran\n', mode: FileMode.append, flush: true);
  if (!input.config.buildDataAssets) {
    throw StateError('SDK did not request Dart data assets');
  }
  final data = File.fromUri(input.outputDirectory.resolve('qualified.txt'));
  data.writeAsStringSync('data from a root dev dependency');
  output.assets.data.add(DataAsset(package: input.packageName, name: 'qualified.txt', file: data.uri));
});
"#,
    ).unwrap();
    fs::write(
        root.join("pubspec.yaml"),
        "name: example\nenvironment:\n  sdk: '>=3.4.0 <4.0.0'\n\
         dependencies:\n  flutter:\n    sdk: flutter\n\
         dev_dependencies:\n  flutter_test:\n    sdk: flutter\n  qualification_data:\n    path: qualification_data\n",
    ).unwrap();
    let launcher = sdk.join(if cfg!(windows) {
        "bin/flutter.bat"
    } else {
        "bin/flutter"
    });
    let setup = Command::new(launcher)
        .current_dir(root)
        .args(["pub", "get", "--offline"])
        .output()
        .unwrap();
    assert!(setup.status.success(), "{setup:?}");
    fs::write(
        root.join("test/widget_test.dart"),
        r#"
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  test('uses bundled data from a Dart build hook', () async {
    const key = 'packages/qualification_data/qualified.txt';
    expect(await rootBundle.loadString(key), 'data from a root dev dependency');
    final assets = await AssetManifest.loadFromAssetBundle(rootBundle);
    expect(assets.getAssetVariants(key)!.single.key, key);
  });
}
"#,
    )
    .unwrap();
    let compared = parity::compare(
        root,
        &sdk,
        "release-stock-hook-data",
        &["test/widget_test.dart"],
        Execution::COLD_HOOKS,
        |_, _| {},
    );
    assert!(
        compared.oracle.status.success(),
        "stock Flutter did not pass the data-asset fixture: {:?}",
        compared.oracle
    );
    assert_eq!(
        compared.proof["hook_launches"],
        json!(["qualification_data"])
    );
    for copy in [root, compared.reference.path()] {
        assert_eq!(
            fs::read(copy.join("qualification_data/.dart_tool/hook-entry")).unwrap(),
            b"ran\n"
        );
    }
}
