use super::{direct_live_project, parity};
use parity::Execution;
use std::{fs, process::Command};

#[test]
#[ignore = "requires the installed Flutter SDK and populated pub cache; build with FLUX_DEV_FLUTTER_RUNNER=1"]
fn direct_live_host_dart_plugin_matches_stock() {
    const REGISTRANT: &str = ".dart_tool/flutter_build/dart_plugin_registrant.dart";
    let (dir, sdk) = direct_live_project();
    let root = dir.path();
    let app_facing = root.join("host_plugin");
    let desktop = root.join("host_plugin_desktop");
    fs::create_dir_all(app_facing.join("lib")).unwrap();
    fs::create_dir_all(desktop.join("lib/src")).unwrap();
    fs::write(
        app_facing.join("pubspec.yaml"),
        "name: host_plugin
publish_to: none
environment:
  sdk: '>=3.4.0 <4.0.0'
  flutter: '>=2.11.0'
dependencies:
  flutter:
    sdk: flutter
  host_plugin_desktop:
    path: ../host_plugin_desktop
flutter:
  plugin:
    platforms:
      linux:
        default_package: host_plugin_desktop
      macos:
        default_package: host_plugin_desktop
      windows:
        default_package: host_plugin_desktop
",
    )
    .unwrap();
    fs::write(
        app_facing.join("lib/host_plugin.dart"),
        "export 'package:host_plugin_desktop/src/registrant.dart' show registrationCount;\n",
    )
    .unwrap();
    fs::write(
        desktop.join("pubspec.yaml"),
        "name: host_plugin_desktop
publish_to: none
environment:
  sdk: '>=3.4.0 <4.0.0'
  flutter: '>=2.11.0'
dependencies:
  flutter:
    sdk: flutter
flutter:
  plugin:
    implements: host_plugin
    platforms:
      linux:
        dartPluginClass: HostPlugin
        dartFileName: src/registrant.dart
      macos:
        dartPluginClass: HostPlugin
        dartFileName: src/registrant.dart
      windows:
        dartPluginClass: HostPlugin
        dartFileName: src/registrant.dart
",
    )
    .unwrap();
    fs::write(
        desktop.join("lib/src/registrant.dart"),
        "int _registrationCount = 0;
int get registrationCount => _registrationCount;

class HostPlugin {
  static void registerWith() {
    _registrationCount++;
  }
}
",
    )
    .unwrap();

    let manifest = root.join("pubspec.yaml");
    let source = fs::read_to_string(&manifest).unwrap();
    fs::write(
        manifest,
        source.replace(
            "dev_dependencies:\n",
            "  host_plugin:\n    path: host_plugin\ndev_dependencies:\n",
        ),
    )
    .unwrap();
    fs::write(
        root.join("test/widget_test.dart"),
        r#"
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:host_plugin/host_plugin.dart';

void main() {
  final startupCount = registrationCount;
  testWidgets('host Dart plugin registerWith count: $startupCount', (tester) async {
    await tester.pump();
    expect(registrationCount, startupCount);

    // Save the stock file before the comparison can fail and delete its workspace.
    final path = Platform.environment['FLUX_FIXTURE_STOCK_REGISTRANT'];
    if (path != null) {
      final registrant = File(path);
      if (registrant.existsSync()) {
        registrant.copySync(Platform.environment['FLUX_FIXTURE_STOCK_REGISTRANT_OUT']!);
      }
    }
  });
}
"#,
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
    assert!(!root.join(REGISTRANT).exists());

    let run = parity::compare(
        root,
        &sdk,
        "host-dart-plugin",
        &["test/widget_test.dart"],
        Execution::COLD,
        |_, flutter| {
            if let Some(directory) = std::env::var_os("FLUX_PARITY_ARTIFACT_DIR") {
                let registrant = flutter.get_current_dir().unwrap().join(REGISTRANT);
                let artifact = std::path::absolute(directory)
                    .unwrap()
                    .join("host-dart-plugin.flutter.registrant.dart");
                flutter
                    .env("FLUX_FIXTURE_STOCK_REGISTRANT", registrant)
                    .env("FLUX_FIXTURE_STOCK_REGISTRANT_OUT", artifact);
            }
        },
    );
    assert!(run.direct.status.success(), "{:?}", run.direct);
    let [case] = run.proof["cases"].as_array().unwrap().as_slice() else {
        panic!("expected one plugin test case: {}", run.proof);
    };
    assert_eq!(case["suite"], "test/widget_test.dart");
    assert_eq!(case["outcome"], "passed");
    assert!(
        case["name"]
            .as_str()
            .and_then(|name| name.strip_prefix("host Dart plugin registerWith count: "))
            .is_some_and(|count| count.parse::<u64>().is_ok()),
        "missing registration count: {case}"
    );

    let registrant = fs::read_to_string(run.reference.path().join(REGISTRANT)).unwrap();
    assert!(
        registrant.contains("package:host_plugin_desktop/src/registrant.dart")
            && registrant.contains("host_plugin_desktop.HostPlugin.registerWith()"),
        "stock registrant did not include the desktop implementation: {registrant}"
    );
}
