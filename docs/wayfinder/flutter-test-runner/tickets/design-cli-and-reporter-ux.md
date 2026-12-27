---
id: design-cli-and-reporter-ux
title: Design CLI targeting, flags, and reporter UX
labels:
  - wayfinder:grilling
status: closed
assignee: lynicis
parent: ../MAP.md
blocked_by:
  - choose-orchestration-architecture
  - define-sdk-probing-and-fallback
blocks: []
---

## Question

Informed by [Choose compilation and engine orchestration architecture](choose-orchestration-architecture.md) and [Define SDK capability probing and fallback boundaries](define-sdk-probing-and-fallback.md), define the `flux test` CLI surface and output UX:

- Positional targets (multiple files/directories, default `test/`).
- Essential flags (`-n/--name`, `--plain-name`, `-j/--concurrency`, `--reporter`, cache/fallback/daemon control flags if any, unknown-flag fallback behavior).
- Live progress and failure reporting format, plus exit code parity with `flutter test`.

## Resolution

### Selection and execution

For Flutter projects, accept `flux test [options] [FILE|DIRECTORY ...]`. With no targets, discover Test Suites recursively under `test/`. Resolve relative paths from the project root, including when `-C` points inside the project. On direct runs, expand directories recursively and run each selected Test Suite once even when targets overlap. Leave standalone Dart selection unchanged.

- Match test names with `-n/--name` (regular expression) or `--plain-name` (literal substring), using Flutter's matching semantics. Apply filters to test cases, not paths.
- Accept `-j/--concurrency` to override the [default worker limit](choose-orchestration-architecture.md). Run every selected test on every invocation; never reuse test results.
- Preserve the original Flutter arguments and their order for [Flutter Fallback](define-sdk-probing-and-fallback.md). Unsupported options or reporters delegate the whole invocation before any real Test Bootstrap starts. Do not reject unknown Flutter flags in Flux's argument parser or silently drop them.

| Flux control | Effect |
| --- | --- |
| `--no-daemon` | Compile without the Compiler Daemon; retain disk cache reuse. |
| `--no-cache` | Compile and prepare assets from scratch, without reusing warm compiler state or cached build outputs. |
| `--flutter` | Force `flutter test --no-pub` instead of direct execution. |
| `-v/--verbose` | Report phase timings, cache decisions and any fallback reason on stderr. Never print define values. |

Strip Flux controls before delegation. Flutter owns caching and reporting on delegated runs; pass through its streams and exit status.

### Reporting and failures

Default to Flux's compact reporter. Support `--reporter compact` and `--reporter expanded` directly. Show live progress in interactive terminals, completed Test Suite paths with status and duration, and a final summary of passed, failed and skipped cases, suite count and elapsed time. Expanded output names individual cases. In CI and redirected output, emit completed records without progress redraws.

Report failures immediately with the suite path, test name, diagnostic, captured output and stack trace when available. Continue healthy suites after test failures. Preserve [compile-error isolation](choose-orchestration-architecture.md) and never replay a started suite, even after a crash.

Use Flutter Fallback for `--reporter json`, `--machine` and other unsupported reporters until protocol parity is verified. Keep Flux diagnostics out of machine-readable stdout. Match `flutter test --no-pub` exit statuses for success, failures, empty selections (including unmatched filters) and invalid arguments.
