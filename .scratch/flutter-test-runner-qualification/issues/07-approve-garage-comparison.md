# 07: Approve the controlled garage-app comparison

Type: grilling

Status: open

Blocked by: 03, 04

Inputs: [Confirm quiet native hosts and memory reviewers](03-confirm-quiet-hosts.md) and [Confirm private benchmark access and custody](04-confirm-private-custody.md).

## Question

Which approved reference host, operator, observable edits and local evidence handoff will make the private comparison reproducible? Prefer the previously profiled Apple M5 **only if confirmed**. The [validator](../../../.github/scripts/flutter_runner_qualification.py) requires the private host identity to match one controlled daemon host. Reserve separate quiet windows and match that OS's current live SDK.

### What the user must approve

- Name the authorized operator, edit reviewer and local evidence custodian. Use the full Git revision beginning `8bb755f7f1e`. Separate disposable Flutter and Flux exports, plus independent reference copies; never edit or seed dependencies in the original checkout. Keep setup, cache seeding and applying edits outside timing.
- Agree on a local-only `suite`/`library` manifest with exact `path`, `before` and `after` lines. Alternate a one-line case-title edit in `vehicle_header_test.dart` and, separately, a one-line change in a genuinely transitive `lib/` dependency. Require two passing, distinguishable Flutter JSON references **per edit** so a stale kernel fails. If needed, prepare all exports identically to expose a library constant in an existing case title. Preserve every case and the real dashboard wait. No private lines in this tracker.
- Keep the manifest, exports, raw references, diagnostics, logs and `private/` results in restricted local storage. Only reviewed, sanitized Markdown/JSON summaries may leave it, with separate publication approval. No private source, paths or individual cases.

### Evidence the plan must preserve

Follow the [approved comparison protocol](../../../docs/wayfinder/flutter-test-runner/tickets/design-runner-ci-and-benchmarks.md#release-benchmark). Time fresh release `flux test` and `flutter test --no-pub` processes, spawn through exit, normal reporters, alternating which runs first. Separate developer and stateless modes, default versus default and equal workers. Discard one warmup pair then time ten pairs per warm/edit row; three fresh pairs per cold row, no project outputs or daemon, populated SDK/package caches.

For **every** sample, including advisory rows, compare selection, exit and the multiset of relative Test Suite path, full case name and outcome (duplicates preserved) against the independent reference for that revision. Check launch evidence, direct route, correct compiler mode, no fallback or recovery. Never drop a bad sample. Record raw pairs, medians, p95 and Flutter median / Flux median per row.

| Default concurrency | Independent minimum |
| --- | --- |
| Warm single Test Suite | ≥2× |
| Resident Test Suite edit | ≥2× |
| Resident transitive library edit | ≥2× |
| Warm full `test/` (145 Test Suites) | ≥1.25× |

Warm repeat gates apply in both modes; only developer edits can satisfy resident gates. Report stateless edits, equal workers, the complete 12-suite dashboard and cold single/dashboard speeds separately as advisory. Parity is never advisory.
