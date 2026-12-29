# 14: Enable direct execution for eligible requests

**What to build:** Use direct execution on eligible Flutter requests only after every mandatory release gate passes.

**Blocked by:** 13: Qualify the runner for release

**Status:** ready-for-agent

- [ ] Verify an eligible invocation runs directly and forced or unsupported requests delegate with the graph prerequisite intact.
- [ ] Document explicit `--flutter` and patch-release rollback for new invocations. Missing or failing evidence keeps Flutter as the default.

Source: [Flutter test runner architecture and rollout](../../../docs/wayfinder/flutter-test-runner/spec.md).
