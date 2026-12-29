# 01: Repair package graphs in `flux get`

**What to build:** Install and restore Flutter-compatible package graphs without pulling transitive dev-only dependencies into the reachable closure.

**Blocked by:** None (can start immediately)

**Status:** resolved

- [ ] Fresh, locked, and offline installs write identical root `dependencies` and `devDependencies` through one serializer.
- [ ] A warm hit restores a deleted or stale project graph; old, missing, and invalid cache entries are rebuilt under `flux-warm-2`.
- [ ] A root dev dependency reaches a regular dependency with an asset and a build hook; a transitive dev-only dependency is excluded.

Source: [Flutter test runner architecture and rollout](../../../docs/wayfinder/flutter-test-runner/spec.md).

## Answer

`ad1774f` unifies fresh, locked and offline graph writes and repairs missing, stale or incomplete warm entries with `flux-warm-2`. Focused CLI checks and the macOS Flutter 3.50.4 fixture verified that the root dev dependency reaches the asset and native hook while the transitive dev-only package is excluded. [Evidence](../../../.superpowers/sdd/spec/01-report.md).
