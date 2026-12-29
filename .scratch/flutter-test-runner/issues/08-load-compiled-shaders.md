# 08: Run suites that use compiled shaders

**What to build:** Load SDK-compiled framework, project, and package shaders at the correct bundle keys.

**Blocked by:** 07: Run suites that load assets and fonts

**Status:** resolved

- [ ] Match Flutter on framework and custom shaders; detect transitive include edits and newly shadowing includes.
- [ ] Retry once without `--sksl`, warn with the original diagnostic on success, and report a second failure without substituting raw source.

Source: [Flutter test runner architecture and rollout](../../../docs/wayfinder/flutter-test-runner/spec.md).

## Answer

`b20fe06` admits and compiles framework, project and package shaders with SDK `impellerc`. The macOS live fixture matched stock shader bytes and keys; focused checks covered transitive and shadowing includes, a single Vulkan-only retry with the original warning, and failure without raw-source substitution. [Evidence](../../../.superpowers/sdd/spec/08-report.md).
