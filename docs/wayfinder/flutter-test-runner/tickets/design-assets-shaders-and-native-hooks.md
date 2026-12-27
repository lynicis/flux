---
id: design-assets-shaders-and-native-hooks
title: Design Rust asset, shader, and native-assets hook pipeline
labels:
  - wayfinder:grilling
status: closed
assignee: lynicis
parent: ../MAP.md
blocked_by:
  - research-native-assets-and-bundle-format
blocks:
  - finalize-runner-architecture
---

## Question

Informed by [Research Dart native-assets hooks and test bundle format](research-native-assets-and-bundle-format.md) and [Choose compilation and engine orchestration architecture](choose-orchestration-architecture.md), lock the pre-test asset, font, shader, and native-assets build pipeline for `flux test`:

- How should Flux construct and validate its private equivalent of `unit_test_assets/` (`AssetManifest.bin`, `FontManifest.json`, Material icons, project, package and hook data assets, compiled shaders and `NOTICES.Z`)? Account for wildcard membership, variant order and shader include precedence; the wildcard trace alone does not prove a bundle rewrite.
- Which cold preparation path can produce tester-specific hook outputs without starting a Test Suite or relying on Flutter-owned build directories? `flutter build bundle` does not accept `flutter-tester`.
- When can Flux independently skip Dart hook execution and native library installation on macOS, Linux and Windows? Cover undeclared inputs, absolute library paths, macOS toolchain checks and Windows `PATH` on hits.
- Explicit fallback triggers (e.g., custom `AssetTransformer`s or unsupported hook protocols).

## Resolution

Rust prepares a private **Test Bundle** using the installed SDK's Dart binary for package hooks and `impellerc` for shaders. No runtime bridge into `flutter_tools`, preliminary test run, `flutter build bundle` or reuse of Flutter-owned build directories. Follow the [tester formats and tool arguments](../research/native-assets-and-bundle-format.md) for compatible SDKs.

### Admission and execution

1. Validate the [on-disk package graph](define-test-package-graph-compatibility.md) and check [SDK and request eligibility](define-sdk-probing-and-fallback.md). Resolve effective project and package entries, including inherited transformers and flavor filters. Use **Flutter Fallback** for any effective nonempty transformer chain, unsupported hook protocol or missing required capability. An unused transformer declaration alone does not disqualify the run.
2. Check compatibility before running project hooks wherever possible. If only a hook's output reveals an unsupported requirement after project hooks have run, stop with a diagnostic explaining how to run `flux test --flutter` explicitly. Do not automatically rerun side-effecting hooks. Invalid configuration, missing required assets, hook failures and failed native tools are build errors, not reasons to delegate.
3. After shared checks, overlap preparation with **Test Bootstrap** compilation. Respect dependencies within preparation: hook code assets feed native installation, hook data assets feed ordinary asset assembly, and the bundle needs the final native manifest. Launch workers only once both the compiled kernel and complete bundle are ready. Point `--flutter-assets-dir` and `UNIT_TEST_ASSETS` at the same pinned bundle.

### Three independent reuse decisions

Store outputs under `.dart_tool/flux_test/bundles/`. A miss in one stage does not invalidate another unless its inputs change. Use versioned manifests, SHA-256 content checks and the [existing publication and cleanup rules](design-cache-layout-and-invalidation.md). Never rely on timestamps alone. `--no-cache` rebuilds all three stages and refreshes successful outputs. Rebuild corrupt entries once; surface a failed refresh without replacing valid generations.

Keep only the latest successful generation per active configuration at each stage, with no separate configurable byte limit in v1. Serialize conflicting writers, recheck after waiting, and publish complete generations atomically. Pin all referenced generations, including native libraries, through worker exit. Reclaim superseded or obsolete generations only after their last reference is gone.

#### 1. Dart build hooks

- Discover `hook/build.dart` across the validated closure, including root dev dependencies. Support compatible packages by protocol, not name. Execute dependency-first, passing direct dependencies' `assets_for_build`. Request tester-enabled code and data assets for the host OS/ABI, debug mode, dynamic preference and no linking. Never run `hook/link.dart`.
- Compile hook kernels with SDK `dart compile kernel` using the project package config and depfile. Execute with SDK `dart` in the hook package root using private input/output paths and the [runner's environment allowlist](../research/native-assets-and-bundle-format.md#cache-algorithm-and-failure-behavior). Validate status, routing, asset types, IDs, paths, duplicate destinations and actual emitted files before reuse or publication.
- Check SDK and protocol identity, graph and plan, package config, transitive Dart sources, full hook input including defines and routed assets, permitted environment, selected compiler and SDK, declared dependencies, recursive hook package source-tree membership and output integrity. Detect new sources as well as edits to existing files. Exclude Flux's generated state from source discovery. Digest sensitive inputs rather than logging them.
- Trust hooks to declare external inputs beyond these checks. No sandbox or filesystem tracing in v1. An undeclared external change may require `--no-cache`.

#### 2. Native installation

Validate installation separately even on a hook hit. Key it by host ABI, SDK and installer identity, ordered staging plan, raw file digests, loader mappings and canonical final absolute destinations. Validate installed contents and `NativeAssetsManifest.json` independently. Preserve absolute, system, process and executable lookup modes and the empty manifest. Repair a missing bundle copy from a valid installation without rerunning hooks.

- **macOS:** Fingerprint the selected developer directory, SDK, tools and signing policy. On a miss, stage the whole linked batch with `xcrun lipo`, collect IDs with `otool -D`, apply the complete install-name mapping with `install_name_tool`, then ad-hoc sign with `codesign`. Use final generation paths from the start; publish the reference, never rename a directory after embedding its paths.
- **Linux and Windows:** Copy bundled libraries by basename, without binary rewriting. Prepend the pinned native directory to every Windows worker's `PATH`, even on hits. Do not inject a Linux `LD_LIBRARY_PATH`.

#### 3. Assets, fonts and shaders

- Rediscover membership every run; discovery alone is not a rewrite. Compare the effective inventory and content fingerprints, reusing unchanged entries and regenerating only affected outputs. Include immediate directory members, sibling resolution variants, package and hook data assets, fonts, licenses and framework additions. Apply explicit flavor before app default; the tester ignores platform filters.
- Keep disk paths, escaped bundle filenames and decoded logical keys distinct. Encode `AssetManifest.bin` with Flutter's `StandardMessageCodec`, sorting escaped main keys before decoding. Keep the base first when present, then variants in discovery order, including equal DPRs and variant-only keys. Preserve `FontManifest.json` family and face order, package prefixes and app-controlled Material icons. Do not invent manifest rows for implicit framework files.
- For `NOTICES.Z`, track `NOTICES` taking precedence over `LICENSE` across all file-backed package-config entries, plus declared licenses. Match decoded text and attribution, not gzip headers.
- Compile declared and implicit shaders at their distinct keys, including package shaders. Validate compiler identity, arguments, working directory, source path and bytes, and all transitive includes. Recheck lookup precedence (working directory, source parent, SDK shader library) for newly shadowing files. Recompile if coverage is uncertain. On compiler failure retry once without `--sksl`, warning with the original diagnostic on success. A second failure is fatal; never substitute raw source.

### Required evidence

Extend the [cross-platform checks](design-runner-ci-and-benchmarks.md) with fresh Flutter comparisons for wildcard additions/removals, equal-DPR variants, flavor changes, package fonts and shaders, include shadowing and license precedence. Load hook data and exercise SQLite. Add an Objective-C source, change the selected toolchain, delete hook data and remove a staged library with its manifest intact. Verify which stages rerun, Windows DLL lookup on hits, pinned readers during refresh and no hook replay on late incompatibility. Include all validation costs in end-to-end timings; the prototype did not establish these costs.
