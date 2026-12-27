---
id: define-test-package-graph-compatibility
title: Define package graph compatibility for Flutter tests
labels:
  - wayfinder:grilling
status: closed
assignee: lynicis
parent: ../MAP.md
blocked_by:
  - research-native-assets-and-bundle-format
blocks: []
---

## Question

[Research Dart native-assets hooks and test bundle format](research-native-assets-and-bundle-format.md) identified a [graph compatibility gap](../research/native-assets-and-bundle-format.md#compatibility-gap-in-flux-generated-graphs). How should Flutter `flux test` handle existing project metadata that omits dev-only packages from Flutter's view, without resolving dependencies during a test run?

- What must fresh and warm `flux get` outputs guarantee, and how should previously serialized graphs be retired?
- For an existing legacy, missing or inconsistent graph, when should Flux require a fresh `flux get` versus use a validated graph without modifying project metadata? How can direct execution and Flutter Fallback see the same dependency closure?
- What evidence should a fixture with an asset and a build hook reachable **only** via a root dev dependency provide on each path?

## Resolution

`flux get` owns graph generation and repair. Flutter `flux test` checks the same on-disk metadata before direct execution and [Flutter Fallback](define-sdk-probing-and-fallback.md), including explicit `--flutter`. It never resolves dependencies, rewrites project metadata or substitutes a private graph. Flutter would still read the original graph and could silently omit the same packages.

### Fresh and warm installs

- Use one serializer for `.dart_tool/package_graph.json` on fresh, locked and offline installs and when recording warm entries. Emit the root's regular `dependencies` and nonempty `devDependencies` under those exact keys. Follow only regular dependencies of other packages. Keep `dev_dependencies` as the YAML spelling only.
- Bump the warm cache format from `flux-warm-1` to `flux-warm-2`. Treat old, missing or invalid cached graph data as a miss, not a successful partial restore. Rebuild through the normal install path, reusing a valid lock and cached packages. A warm hit must restore the same graph as a fresh write, even if the project copy is missing or stale.

### Before running Flutter tests

Accept compatible Flux, Dart or Flutter output without requiring a particular generator or a new `flux get`. Check the project root and its regular and dev edges against the pubspec. Traverse both sets from the root, then only regular edges transitively. Each reachable package must have an unambiguous graph entry and matching package-config location. A package's presence in `package_config.json` alone does not make it reachable. Use this same closure for automatic package assets and build hooks.

If the metadata is missing, malformed, inconsistent or uses the legacy `dev_dependencies` graph key, stop before running hooks, launching a Test Suite or delegating. Report on stderr:

```text
error: Package graph is outdated. Run `flux get` before testing.
```

This prerequisite takes precedence over the [CLI delegation rules](design-cli-and-reporter-ux.md). Once it passes, preserve Flutter's arguments, streams and exit status on delegated runs. Standalone Dart tests are unchanged.

### Required CI evidence

Extend the [three-OS parity gate](design-runner-ci-and-benchmarks.md) with a root dev dependency whose regular dependency supplies both an asset and a build hook. Give the intermediate package a dev-only dependency as a negative control.

- After fresh, locked, offline and warm installs, verify the same reachable packages. Delete the project graph before warm restore. Seed prior-format and missing-graph cache entries and verify `flux get` repairs rather than replays them.
- On direct runs, automatic Flutter Fallback and `--flutter`, have a Test Suite load the expected asset bytes and use the hook's output. Verify the negative control contributes neither assets nor hooks. Isolate build outputs between paths so a previous run cannot mask missing discovery. Also exercise valid SDK-generated metadata without running `flux get` first.
- For legacy, missing and inconsistent graphs, assert failure with the repair instruction, unchanged project metadata and no hook, suite or Flutter launch. Run `flux get` and repeat successfully.
