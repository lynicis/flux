# 11: Accelerate edits with the Compiler Daemon

**What to build:** Keep one compiler warm per project while keeping Test Suites independently isolated.

**Blocked by:** 05: Keep healthy suites running after compile errors; 06: Reuse validated kernels and schedule slow suites first

**Status:** resolved

- [ ] Use private versioned local IPC and serialize compilation, not execution; validate the resident base, apply URI deltas, and reject stale state after a stateless refresh. CI and `--no-daemon` retain disk reuse.
- [ ] On lost IPC, startup failure or a compiler crash, recheck publication and recover at most once statelessly. Cancellation and disconnect retire only the affected request.
- [ ] Verify concurrent startup, safe version replacement, 10-minute idle expiry, and exclusive cleanup that deletes nothing if ownership cannot be confirmed.

Source: [Flutter test runner architecture and rollout](../../../docs/wayfinder/flutter-test-runner/spec.md).

## Answer

`4c0920a` joins private compiler IPC, validated resident reuse and bounded stateless recovery with hook cancellation. macOS Flutter 3.50.4 runs confirmed incremental recompilation after both suite and transitive library edits. Focused tests covered startup, replacement, cancellation, orphan ownership, cleanup and controlled-clock expiry; wall-clock release qualification remains open. [Evidence](../../../.superpowers/sdd/spec/11-report.md).
