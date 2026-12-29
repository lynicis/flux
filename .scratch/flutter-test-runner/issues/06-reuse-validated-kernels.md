# 06: Reuse validated kernels and schedule slow suites first

**What to build:** Avoid recompilation on intact warm runs while still executing every selected test.

**Blocked by:** 04: Run real Flutter test selections

**Status:** resolved

- [ ] Key kernels by effective inputs and validate compiler-reported dependency contents and kernel integrity, including equal-size edits with restored timestamps and added or removed configuration.
- [ ] Repair corrupt output once; publish complete generations without displacing a valid generation on failure. Serialize and recheck concurrent misses, pin readers and use private output when the five-kernel or 512 MiB limit prevents admission.
- [ ] `--no-cache` rebuilds; successful durations schedule longest-first with deterministic path ties, without caching test results.

Source: [Flutter test runner architecture and rollout](../../../docs/wayfinder/flutter-test-runner/spec.md).

## Answer

`3e63f07` joins validated, pinned kernel reuse with parallel bundle preparation. Focused checks covered corruption repair, concurrent misses, private output at capacity, forced refresh, and ordering by successful durations. A macOS live fixture reran tests on a warm hit and rebuilt after a same-size dependency edit and configuration changes. [Evidence](../../../.superpowers/sdd/spec/06-report.md).
