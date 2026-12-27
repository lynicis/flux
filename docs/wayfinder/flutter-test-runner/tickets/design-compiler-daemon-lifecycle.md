---
id: design-compiler-daemon-lifecycle
title: Design per-project Compiler Daemon lifecycle, IPC, and recovery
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

Informed by [Choose compilation and engine orchestration architecture](choose-orchestration-architecture.md) and empirical findings from [Prototype core Rust driver against garage-app](prototype-rust-driver.md), define the exact design for the per-project **Compiler Daemon**:

- Cross-platform local IPC transport (Unix domain socket on macOS/Linux; named pipe or loopback TCP on Windows) and request/response framing.
- Race-free auto-spawn, PID/socket lockfiles, concurrent `flux test` request serialization or fallback, and idle timeout / memory bounds.
- Restart/invalidation triggers (SDK revision, `package_config.json`, `--dart-define`/flavor changes, compiler crashes) and transparent stateless fallback (`--no-daemon`, CI auto-detection, IPC failure).
- How will admission, idle shutdown and version-mismatch restarts enforce the [active-run and cleanup contract](design-cache-layout-and-invalidation.md) without serializing independent test execution?

## Resolution

Keep one **Compiler Daemon** per canonical project root, with at most one resident `frontend_server` and no resident test workers. Stop it after **10 minutes idle** with no active or queued compilation. Start the timer after the last compilation finishes (or at readiness if unused). Health checks and disk hits do not extend it. No configurable timeout or hard memory cap in v1. Measure resident memory before setting a ceiling.

### Admission and ownership

1. Use a persistent, gitignored `.flux-test.lock` at the project root. Take an OS-managed shared lock before preparation and retain it through the last worker or delegated Flutter process exiting. Never unlink the guard, even on `flux clean --all`: replacing it would let two callers lock different files.
2. Validate and pin [cached generations](design-cache-layout-and-invalidation.md) before queueing. Hits bypass the compiler. Serialize compilation across daemon and stateless callers with a project compilation lock under `.dart_tool/flux_test/`. The process doing the compilation holds it. Recheck the generation after waiting so two simultaneous misses need not compile twice. Keep the cache index lock short; never hold it while waiting for compilation or IPC.
3. On a daemon miss, take a separate exclusive startup lock in that directory, recheck the endpoint, then spawn only if no daemon owns the project. The daemon holds an OS lock for its lifetime, acquired before publishing readiness and released only after stopping its compiler and retiring its endpoint. Only remove stale endpoint metadata after proving the owner is gone. A PID is diagnostic, never authority to kill a process.
4. Keep the startup lock through readiness, not compilation. The daemon must acquire shared project access before accepting work and retain it through queued or active work, including cancellation cleanup. An idle daemon holds no shared project guard. Make admission and the transition to draining mutually exclusive: a racing request is either admitted or told to reconnect, never silently dropped.
5. Pin the completed generation or hand off private output before releasing compilation ownership. The invoking CLI owns its workers. Independent invocations can run Test Suites concurrently while another compilation proceeds.

### Local protocol and recovery

Use a user-private Unix domain socket on macOS/Linux and a local-only, current-user named pipe on Windows. Scope the endpoint to the user and canonical project. Frame each UTF-8 JSON message with a four-byte big-endian payload length. Bound frame sizes before allocation, reject malformed frames and correlate replies by request ID. Exchange project identity, Flux build identity and protocol version before sending compiler inputs. Send compilation requests, health checks, cancellation and shutdown over this channel; return status, diagnostics and a generation or private output reference, not kernel bytes. Never log raw defines.

- Allow **500 ms** to connect to an existing daemon, **3 s** for a spawned daemon to become ready and **3 s** for graceful shutdown. These are initial defaults, not measured thresholds. Service periodic health checks independently of compilation. Queueing and active compilation have no fixed wall-clock deadline.
- On a Flux binary or protocol mismatch, serialize replacement under the startup lock. Stop new admissions, drain accepted work, then stop the old daemon. Never interrupt another invocation or start a second owner. If safe replacement cannot be confirmed, compile statelessly under the same compilation lock.
- On failed startup, lost IPC or compiler crash, discard uncertain state and recover once without the daemon before test execution. Recheck for a valid published generation first. Never publish abandoned output. Surface a failed recovery. Report recovery only with `-v`. This is not [Flutter Fallback](define-sdk-probing-and-fallback.md); never replay a started Test Suite.
- Ctrl+C removes only that invocation's queued request, stops its workers and discards any interrupted compiler state before admitting the next compilation. A disconnected client cannot leave an unowned request running indefinitely. Do not retry cancellation or ordinary compiler diagnostics. Respawn the compiler after a compile error and preserve [compile-error isolation](choose-orchestration-architecture.md).

### Reuse and invalidation

| Input or mode | Compiler behavior |
| --- | --- |
| Dart source or Test Suite contents changed | Recompile changed URIs only against the exact validated base; otherwise rebuild. |
| Selection or nearest `flutter_test_config.dart` mapping changed | Switch to the matching generation or rebuild. Keep only one warm compiler; use the existing disk cache for other selections. |
| SDK identity, package configuration, `pubspec.yaml`, defines, flavor or other compiler options changed | Restart `frontend_server` before compiling with the new inputs. |
| Reporter, concurrency or name filter changed | Reuse unchanged compiler state. |
| `--no-cache` | Rebuild from scratch. Reject stale resident state on subsequent requests, including after a stateless refresh. |
| `--no-daemon`, truthy `CI` or a CI-provider marker such as `GITHUB_ACTIONS`, `GITLAB_CI` or `TF_BUILD` | Bypass the daemon; retain validated disk reuse unless `--no-cache` also applies. No force-enable flag in v1. |

### Cleanup

`flux clean` must acquire the root guard exclusively without waiting, before deleting anything. If busy, tell the user to retry after active runs finish. While holding it, exclude startup, request idle shutdown and confirm the lifetime lock is free before removing state. If shutdown cannot be confirmed, fail without deleting anything. Keep the guard through all [normal cleanup](design-cache-layout-and-invalidation.md), then release it.

[Define cross-platform runner checks and benchmark validity](design-runner-ci-and-benchmarks.md) owns validation of the lifecycle defaults and resource costs. The [prototype](../research/garage-app-rust-driver.md) measured a resident compiler, not production IPC.
