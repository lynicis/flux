---
id: research-native-assets-and-bundle-format
title: Research Dart native-assets hooks and test bundle format
labels:
  - wayfinder:research
status: closed
assignee: lynicis
parent: ../MAP.md
blocked_by: []
blocks:
  - design-assets-shaders-and-native-hooks
  - define-test-package-graph-compatibility
---

## Question

Inspect Flutter SDK `flutter_tools` (`native_assets/`, `asset.dart`, `bundle_builder.dart`, `shader_compiler.dart`) and Dart's `hooks` / `code_assets` protocol (verified against `garage-app`'s `sqlite3-3.9.3` and `objective_c-9.6.4` hooks) to document:

- How `flutter test` discovers `hook/build.dart` packages, executes or caches build hooks, runs macOS `xcrun lipo`/`otool`/`install_name_tool`/`codesign` (and Linux/Windows equivalents, including Windows `PATH`), and produces `NativeAssetsManifest.json`.
- Exact invalidation inputs for safely skipping native-assets hooks and `xcrun` relinking on warm runs (dependencies file, hook sources, `package_config.json`, target OS/arch, SDK version).
- Exact inputs, binary schema, and edge cases for Rust-native `AssetManifest.bin` (`StandardMessageCodec` alignment/variant rules), `FontManifest.json`, transitive package assets & shaders (e.g., `packages/material_ui/shaders/ink_sparkle.frag`), `impellerc` flags, `AssetTransformer` detection, and `NOTICES.Z`.

## Resolution

[Primary-source report: Dart build hooks and Flutter test bundles](../research/native-assets-and-bundle-format.md). Inspected Flutter 3.50.4, Dart 3.14.4 and the locked `sqlite3` and `objective_c` hook sources against the existing macOS profile. Linux and Windows findings are source-based.

- The tester requests debug build hooks, not Dart link hooks. Compilation, hook execution and host installation have different inputs. Flutter still stages bundled libraries on hook cache hits. On macOS every rewrite depends on the full set of install names and final absolute paths. Windows needs its native directory on `PATH` even on a hit.
- Hook dependency files do not prove freshness for arbitrary packages. For example, `objective_c` records existing source files, not the directory membership it enumerated. The report distinguishes SDK cache checks from the additional evidence needed to skip work safely.
- The wildcard message concerns a depfile sentinel, not the test command's rewrite predicate. Asset discovery, physical bundle keys, binary manifest rows and shader compilation are separate steps. The report includes a worked binary fixture, platform and flavor rules, transformer detection and license encoding.
- [Design Rust asset, shader, and native-assets hook pipeline](design-assets-shaders-and-native-hooks.md) owns the implementation trade-offs. [Define package graph compatibility for Flutter tests](define-test-package-graph-compatibility.md) owns the newly identified mismatch between Flux's `dev_dependencies` and the SDK readers' `devDependencies`.
