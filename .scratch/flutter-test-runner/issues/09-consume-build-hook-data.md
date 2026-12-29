# 09: Run suites that consume build-hook data

**What to build:** Run build hooks for reachable packages and expose their outputs to Test Suites.

**Blocked by:** 07: Run suites that load assets and fonts

**Status:** resolved

- [ ] Run compatible hooks dependency-first with routed inputs and tester settings; exercise a root dev dependency and transitive dev-only negative control. Never run link hooks.
- [ ] Validate hook inputs and outputs independently of assembly; detect new sources and missing data, and refresh on `--no-cache`.
- [ ] Race hook launch against delegation and cancellation: after the launch cutoff, incompatibility requires explicit `--flutter`; fatal preparation cancels and drains its sibling without replay.

Source: [Flutter test runner architecture and rollout](../../../docs/wayfinder/flutter-test-runner/spec.md).

## Answer

`15be8e0` joins dependency-first build hooks with shader admission and the no-replay launch cutoff. Focused checks covered root dev reachability, exclusion of transitive dev and link hooks, input and output invalidation, and cancellation. The final positive data-capability check is hermetic and feature-gated, not positive stock Flutter stable parity; that remains open in [13](13-qualify-runner-release.md). [Implementation evidence](../../../.superpowers/sdd/spec/09-report.md).
