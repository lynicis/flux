# 10: Run suites that load native libraries

**What to build:** Load libraries produced by build hooks across all three operating systems.

**Blocked by:** 09: Run suites that consume build-hook data

**Status:** resolved

- [ ] Match the native manifest and loader modes; exercise SQLite and macOS Objective-C builds, toolchain changes and installed absolute paths. Preserve Windows DLL lookup on hits.
- [ ] Validate installation separately from hooks and bundle assembly. Repair missing libraries without rerunning valid hooks and retain pinned generations through worker exit.

Source: [Flutter test runner architecture and rollout](../../../docs/wayfinder/flutter-test-runner/spec.md).

## Answer

`29f4e70` independently validates, installs and pins native libraries. Focused checks covered manifest modes, repair without hook replay, and tester ABI admission. Live macOS fixtures exercised linked libraries, SQLite, Objective-C and Command Line Tools; Linux and Windows were cross-checked, not run natively. [Evidence](../../../.superpowers/sdd/spec/10-report.md).
