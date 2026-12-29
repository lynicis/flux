# Hook data on the pinned Flutter SDKs

Local research for [Verify stock hook-data support on the pinned SDKs](../issues/01-verify-stock-hook-data.md). **Neither stable SDK requested Dart data assets.** Running a native code hook does not prove that the hook produced a `DataAsset` or that a Test Suite could read it.

## Experiment and results

I used two unmodified Flutter SDKs on [macOS 27.3.1, Apple M5, arm64](../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/host.json). I checked the [official macOS release index](https://storage.googleapis.com/flutter_infra_release/releases/releases_macos.json) against the [source tags and pinned engines](../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/pins.json). Flutter 3.50.4 was already installed. With the user's permission, I downloaded 3.47.9 into a temporary directory and [verified its SHA-256](../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/3.47.9/verification.txt) before extraction. I removed the temporary SDK, archive, build, package cache and project copies after the investigation.

| Flutter stable / Dart | Framework / engine | Stock `flutter test --no-pub` | Flux on the same fixture |
|---|---|---|---|
| [3.50.4 / 3.14.4][sdk50] | `fd84ba6db81a704a5cc59ea539c3ecc244c930b3` / `9cd60c2018612c4602571f959abc20236181c996` | [Only `code_assets/code`][input50], [exit 1][error50] | [`direct`, exit 1][flux50]. [Same requested asset type][direct50]. The Test Suite never started. |
| [3.47.9 / 3.13.7][sdk47] | `c197ca5199e9ee5661e865596c9c07294dfab51c` / `89c39edfdfae2949f6806e4a315c0c08522238b7` | [Only `code_assets/code`][input47], [exit 1][error47] | [`flutter_fallback`, exit 1][flux47]. Flux delegated before launching its own hook or Test Suite. No direct comparison. |

The [original fixture](../../../tests/fixtures/flutter_runner/qualification_hooks.rs) uses `hooks: 2.2.0` and `data_assets: 0.20.0` in a root dev dependency. On each SDK, Flutter and Flux ran in [separate clean project copies](../../../tests/fixtures/flutter_runner/parity.rs) with identical sources and lockfiles. Across SDKs, the [fixture sources matched](../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/fixture-comparison.json) but the [3.50.4 lockfile](../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/positive/pubspec.lock) and [3.47.9 lockfile](../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/3.47.9/positive/pubspec.lock) differed. Setup used `flutter pub get --offline` after seeding the older SDK's isolated cache with the public fixture dependencies.

```sh
FLUX_DEV_FLUTTER_RUNNER=1 cargo test --locked --offline --test flutter_test \
  release_hooks::release_live_stock_bundle_data_matches_direct -- --ignored --exact
```

`FLUTTER_ROOT` selected the SDK and `FLUX_PARITY_ARTIFACT_DIR` pointed to a fresh local directory for each run. The independent reference ran `flutter test --no-pub --reporter json test/widget_test.dart`. The comparison ran `CI=true flux -C <copy> -v test test/widget_test.dart`. Both used the same debug build of Flux `2221a7120442fabca2a8d26e1d7f89478e3d1457` for the Flux side. The build option [allows Flux to attempt direct execution](../../../src/flutter_test/mod.rs); it does not enable data assets. Neither `FLUTTER_NATIVE_ASSETS` nor `FLUTTER_DART_DATA_ASSETS` was set.

**Original fixture:** The hook started once per stock run. With `buildDataAssets` false, the fixture threw `SDK did not request Dart data assets` (Dart exit 255, Flutter exit 1). Neither Test Suite reached the asset lookup. The Flutter JSON references were empty. Cargo's exit 101 and `incomplete Flutter JSON reference` on [3.50.4](../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/positive/harness.log) and [3.47.9](../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/3.47.9/positive/harness.log) were consequences of the earlier hook failure.

**Separate diagnostic:** In [temporary copies](../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/lookup/diagnostic.diff), the hook returned without throwing when the SDK did not request data. The Test Suite printed the manifest lookup before the original content assertions. [Stock 3.50.4][lookup50], [direct 3.50.4][observed50], [stock 3.47.9][lookup47] and [delegated Flutter 3.47.9][observed47] all reported `listed=false`, `variants=null` for `packages/qualification_data/qualified.txt`. `rootBundle.loadString` failed with `Unable to load asset`, exit 1. This diagnostic shows the missing file; it is not a passing acceptance test.

## Why neither SDK requests data

- Both versions enable native code assets by default on stable. Only the `master` channel setting makes Dart data assets available. For the [3.50.4 flags][features50] and [3.47.9 flags][features47], the [3.50.4 channel check][gate50] and [3.47.9 channel check][gate47] return `false` before reading user settings. `flutter config --list` reported `enable-dart-data-assets: (Not set) (Unavailable)` on [3.50.4][config50] and [3.47.9][config47]. This is not a default a user can override on stable.
- `--no-pub` does not skip the hook. The test builder passes `buildDataAssets: true`, but [3.50.4][types50] and [3.47.9][types47] add the data type only if its feature is enabled. The actual hook inputs contain `linking_enabled: false` and `build_asset_types: ["code_assets/code"]`, not `data_assets/data`.
- **3.50.4:** The [host builder][host50] forwards the hook result to the [test bundle builder][bundle50]. When present, data can [supply a package key and manifest variant][asset50]. That code path alone does not establish that stable requested data.
- **3.47.9:** The [host builder][host47] returns only the native manifest URI. The [test command][test47] copies `NativeAssetsManifest.json` but the [test bundle call][bundle47] does not pass `flutterHookResult`. The [data asset loop][asset47] therefore receives no hook data. This is independent of the channel restriction.

## A second blocker on 3.47.9: Flux delegates

The [Flux compatibility probe](../../../src/flutter_test/direct/probe.rs) compares the locations of protocol packages and their transitive dependencies with the SDK. In the [first run][fallback47], the project used `stack_trace 1.12.2` and the [SDK][tools47] used `1.12.1`. Keeping only `1.12.1` in the temporary offline cache changed only that package in the [lockfile](../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/3.47.9/stack-trace-1.12.1/pubspec.lock). A `meta` mismatch then triggered delegation in the [second run][meta47]. Neither the SDK nor the fixture source changed.

[The SDK pins `meta 1.18.3`][tools47]. The [fixture's `hooks 2.2.0` package](https://pub.dev/api/packages/hooks/versions/2.2.0) requires `record_use ^1.0.0`. [All published 1.x versions examined](https://pub.dev/api/packages/record_use) (`1.0.0`, `1.1.0`, `1.1.1`) require `meta ^1.19.0`; see the [local dependency record](../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/3.47.9/dependencies.json). Matching `stack_trace` alone cannot resolve this mismatch. It explains why Flux delegated, not why independent stock Flutter failed to request data.

## Limits of the evidence

Only Flux passed in the [earlier comparison](../../../.superpowers/sdd/spec/evidence/runner-13/qualification/ticket13-stock-final.0NWp7f/check.log). At revision `91047d9`, `src/flutter_test/direct/hooks.rs:459` unconditionally requested both types. [Current Flux](../../../src/flutter_test/direct/hooks.rs) excludes data on stable and beta. Neither that earlier result, two failures nor a delegated comparison satisfies the [positive stock check](../../../.github/scripts/flutter_runner_qualification.py).

No other exact SDK demonstrated a positive stock result in this investigation. No replacement pin is proposed. These macOS observations are not Linux or Windows runs or release evidence. [Local receipt checksums](../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/SHA256SUMS). Subsequent decision: [Decide what counts as stock hook-data parity](../issues/05-decide-stock-hook-data.md#answer).

[sdk50]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/sdk.json
[sdk47]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/3.47.9/sdk.json
[input50]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/positive/flutter.input.json
[input47]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/3.47.9/positive/flutter.input.json
[error50]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/positive/release-stock-hook-data.flutter.stderr
[error47]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/3.47.9/positive/release-stock-hook-data.flutter.stderr
[flux50]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/positive/release-stock-hook-data.flux.json
[direct50]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/positive/flux.input.json
[flux47]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/3.47.9/positive/release-stock-hook-data.flux.json
[lookup50]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/lookup/flutter.jsonl
[lookup47]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/3.47.9/lookup/flutter.jsonl
[observed50]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/lookup/flux.stderr
[observed47]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/3.47.9/lookup/flux.stdout
[config50]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/flutter-config-filtered.txt
[config47]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/3.47.9/flutter-config-filtered.txt
[fallback47]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/3.47.9/positive/release-stock-hook-data.flux.stderr
[meta47]: ../../../.superpowers/sdd/spec/hook-data-macos.jb5up98r/3.47.9/stack-trace-1.12.1/release-stock-hook-data.flux.stderr
[features50]: https://github.com/flutter/flutter/blob/fd84ba6db81a704a5cc59ea539c3ecc244c930b3/packages/flutter_tools/lib/src/features.dart#L208-L224
[features47]: https://github.com/flutter/flutter/blob/c197ca5199e9ee5661e865596c9c07294dfab51c/packages/flutter_tools/lib/src/features.dart#L204-L220
[gate50]: https://github.com/flutter/flutter/blob/fd84ba6db81a704a5cc59ea539c3ecc244c930b3/packages/flutter_tools/lib/src/flutter_features.dart#L100-L112
[gate47]: https://github.com/flutter/flutter/blob/c197ca5199e9ee5661e865596c9c07294dfab51c/packages/flutter_tools/lib/src/flutter_features.dart#L98-L110
[types50]: https://github.com/flutter/flutter/blob/fd84ba6db81a704a5cc59ea539c3ecc244c930b3/packages/flutter_tools/lib/src/isolated/native_assets/native_assets.dart#L228-L232
[types47]: https://github.com/flutter/flutter/blob/c197ca5199e9ee5661e865596c9c07294dfab51c/packages/flutter_tools/lib/src/isolated/native_assets/native_assets.dart#L223-L227
[host50]: https://github.com/flutter/flutter/blob/fd84ba6db81a704a5cc59ea539c3ecc244c930b3/packages/flutter_tools/lib/src/isolated/native_assets/test/native_assets.dart#L115-L145
[bundle50]: https://github.com/flutter/flutter/blob/fd84ba6db81a704a5cc59ea539c3ecc244c930b3/packages/flutter_tools/lib/src/commands/test.dart#L872-L894
[asset50]: https://github.com/flutter/flutter/blob/fd84ba6db81a704a5cc59ea539c3ecc244c930b3/packages/flutter_tools/lib/src/asset.dart#L529-L548
[host47]: https://github.com/flutter/flutter/blob/c197ca5199e9ee5661e865596c9c07294dfab51c/packages/flutter_tools/lib/src/isolated/native_assets/test/native_assets.dart#L106-L133
[test47]: https://github.com/flutter/flutter/blob/c197ca5199e9ee5661e865596c9c07294dfab51c/packages/flutter_tools/lib/src/commands/test.dart#L502-L528
[bundle47]: https://github.com/flutter/flutter/blob/c197ca5199e9ee5661e865596c9c07294dfab51c/packages/flutter_tools/lib/src/commands/test.dart#L794-L806
[asset47]: https://github.com/flutter/flutter/blob/c197ca5199e9ee5661e865596c9c07294dfab51c/packages/flutter_tools/lib/src/asset.dart#L510-L528
[tools47]: https://github.com/flutter/flutter/blob/c197ca5199e9ee5661e865596c9c07294dfab51c/packages/flutter_tools/pubspec.yaml#L29-L35
