---
id: design-cache-layout-and-invalidation
title: Design cache layout, invalidation, and flux clean integration
labels:
  - wayfinder:grilling
status: closed
assignee: lynicis
parent: ../MAP.md
blocked_by:
  - prototype-rust-driver
blocks: []
---

## Question

Informed by [Choose compilation and engine orchestration architecture](choose-orchestration-architecture.md) and empirical findings from [Prototype core Rust driver against garage-app](prototype-rust-driver.md), lock the on-disk cache layout, invalidation rules, and cleanup contract:

- Storage location (`.dart_tool/flux_test/` vs `XDG_CACHE_HOME` vs split project/user caches).
- Format and eviction policy for the target-set LRU `.dill` cache, `+uri`/`-uri` transitive dependency manifests, LPT suite duration history, and generated **Test Bootstrap** files.
- Exact invalidation inputs (SDK revision, `package_config.json`, `pubspec.yaml`, `--dart-define`/flavor, Dart source `mtime`/`size`/hash) and atomic write / concurrent-run safety.
- `flux clean` behavior (including stopping the project's **Compiler Daemon** and preserving compatibility with `build/test_cache` / `build/unit_test_assets`).

## Resolution

Keep all persistent Flutter test state in `.dart_tool/flux_test/` under the project root. No user-wide cache. Direct runs neither read nor write Flutter's `build/test_cache` or `build/unit_test_assets`; Flutter owns those on delegated runs. Cache build outputs, never test results.

### Layout and retention

| Project-local path | Contents and lifetime |
| --- | --- |
| `kernels/<key>/` | Stable generated `bootstrap.dart` and immutable generations, each containing a standalone `test.dill` and versioned `manifest.json`. Retire the bootstrap with its last generation. |
| `index.json` | Published generation per key, kernel byte count and last-use order. Update on successful reuse or publication. |
| `bundles/` | Independently validated asset, shader and native-hook outputs. [Design Rust asset, shader, and native-assets hook pipeline](design-assets-shaders-and-native-hooks.md) owns their inputs and formats. |
| `probes.json` | Successful [SDK capability checks](define-sdk-probing-and-fallback.md) only, replaced when their identity changes. |
| `durations.json` | Latest successful elapsed milliseconds per project-relative Test Suite path. Merge completed updates, prune deleted suites, not merely unselected suites. Preserve across compiler and SDK changes; use path order for unknown durations and ties. |
| `tmp/` | Private staging and invocation-only outputs. Remove after use; reclaim abandoned work only when no live invocation owns it. |

Retain at most **five kernels and 512 MiB of kernel data per project**, evicting least recently used inactive generations first. Count pinned generations against the budget. If one kernel exceeds the limit or active readers prevent admission, execute from private temporary storage without caching that kernel. Never evict an active reader's files. The kernel budget does not cap bundles or temporary work.

### Reuse and invalidation

1. Rediscover the selected Test Suites and each nearest `flutter_test_config.dart` on every invocation, including newly created or removed configurations. Key the kernel by a versioned, deterministic encoding of project root, host and SDK identity (root, framework/engine/Dart revisions and compiler artifacts), `package_config.json` and `pubspec.yaml` contents, effective compiler options including defines and flavor, sorted deduplicated suite paths, configuration mapping and Test Bootstrap version/content. Digest define inputs; never record their raw values in metadata or diagnostics. Name filters, concurrency and reporter do not affect compilation.
2. Store the compiler's transitive URI set after applying `+uri` and `-uri` deltas, resolved source paths, SHA-256 content fingerprints and kernel length/digest in the generation manifest. Validate source contents for both disk and **Compiler Daemon** reuse. Size and modification time can reveal changes but cannot prove equality: an equal-length edit with a restored timestamp must take effect.
3. Reuse an intact kernel only on an exact match. For source edits, recompile the changed URIs against the matching compiler generation, then `accept` and `reset`. Rebuild from scratch when the key changes without a matching entry, dependency tracking is incomplete, or the compiler base cannot be trusted. Never publish a failed compilation or associate a kernel with inputs that changed during compilation.
4. `--no-daemon` retains disk reuse. `--no-cache` bypasses warm compiler state and cached build outputs, rebuilds kernels and bundles from scratch, then publishes successful outputs under the same admission rules. Invalidate stale resident state before subsequent reuse. A failing test does not invalidate a successful build.
5. Discard missing, malformed, truncated or inconsistent entries and rebuild once before execution. Explain the miss with `-v`; surface a failed rebuild. Never replay a started Test Suite or treat ordinary compiler or test failures as cache corruption.

### Concurrency and cleanup

Serialize conflicting compiler work and cache updates, not test execution. Stage complete generations on the same filesystem, then atomically replace the index under a short project cache lock. Pin a generation before releasing the lock to readers. Keep old generations immutable until their last worker exits. A failed refresh must not replace a valid entry or expose partial outputs.

Coordinate invocation admission and `flux clean` through a project guard that survives removal of the cache directory. Hold shared access through preparation and worker exit, including Flutter Fallback. Cleanup must acquire exclusive access without waiting: if a run is active, fail before deleting anything and tell the user to retry after it finishes. Otherwise stop the idle **Compiler Daemon**, confirm shutdown before deleting its state, and retain existing cleanup of `.dart_tool/`, `build/` and generated files. Only `--all` also removes `pubspec.lock`. [Design per-project Compiler Daemon lifecycle, IPC, and recovery](design-compiler-daemon-lifecycle.md) owns the coordination mechanism.

The [prototype measurements](../research/garage-app-rust-driver.md) do not establish the cost of full fingerprint validation. Include it in the [warm and incremental benchmarks](design-runner-ci-and-benchmarks.md); do not trade away detection of same-size, same-timestamp edits to meet the speed target.
