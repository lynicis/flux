# 07: Run suites that load assets and fonts

**What to build:** Load project and reachable package assets and fonts from a pinned Test Bundle.

**Blocked by:** 04: Run real Flutter test selections

**Status:** resolved

- [ ] Match Flutter’s asset and font manifests, logical keys, wildcard and variant ordering, flavors, Material icons and notice precedence.
- [ ] Rediscover membership on each run, refresh only affected outputs, repair corruption and honor `--no-cache`; readers retain a complete bundle during refresh.
- [ ] Overlap preparation with compilation; no worker starts until both outputs are ready. Effective unsupported transformers delegate before project code starts; invalid inputs fail.

Source: [Flutter test runner architecture and rollout](../../../docs/wayfinder/flutter-test-runner/spec.md).

## Answer

`4dfcd47` prepares pinned Test Bundles alongside compilation. The macOS Flutter 3.50.4 fixture matched stock asset and font manifests and notices, including package variants. Focused CLI checks covered incremental repair, active-reader pins, transformer fallback, and the two-output worker gate. [Evidence](../../../.superpowers/sdd/spec/07-report.md).
