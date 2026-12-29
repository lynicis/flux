# 03: Run one Flutter Test Suite directly in a development build

**What to build:** Run an asset-free Flutter Test Suite through the SDK compiler and isolated tester, without changing the production default.

**Blocked by:** 02: Ship guarded Flutter delegation

**Status:** resolved

- [ ] Probe the same SDK used for delegation with a bounded Flux-owned bootstrap; only cache successes against the required capabilities and artifact identity.
- [ ] Compile statelessly and report a passing or failing real Test Suite over RemoteListener; cancel and reap children before releasing the project guard.
- [ ] Delegate unsupported requests once before project code starts. Never replay an invocation after a real Test Bootstrap launch. No permanent preview flag.

Source: [Flutter test runner architecture and rollout](../../../docs/wayfinder/flutter-test-runner/spec.md).

## Answer

`2622605` adds the development-only SDK probe and isolated stateless execution for a single suite. Flutter 3.50.4 on macOS ran a passing widget suite and an intentional failure; hermetic checks covered success-only probe reuse, cancellation, and delegation before launch without replay afterward. Production still delegates. [Evidence](../../../.superpowers/sdd/spec/03-report.md).
