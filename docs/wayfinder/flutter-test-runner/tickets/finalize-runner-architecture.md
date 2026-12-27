---
id: finalize-runner-architecture
title: Finalize the Flutter test runner architecture and rollout
labels:
  - wayfinder:grilling
status: closed
assignee: lynicis
parent: ../MAP.md
blocked_by:
  - design-assets-shaders-and-native-hooks
blocks: []
---

## Question

What Rust module boundaries, handoffs and rollout gates make the [agreed Flutter test runner design](../MAP.md#decisions-so-far) ready for implementation?

- Trace one invocation from CLI dispatch through graph validation, eligibility, preparation, compilation, scheduling, reporting and cleanup. Which modules under `src/` own each transition, resource lifetime and failure decision? Resolve conflicts between the individual decisions, including cancellation and when delegation is still safe.
- Which phases can ship independently, what evidence enables direct execution by default, and how can a regression return users to Flutter without replaying work?
- Reconcile the [phase profile](../research/garage-app-profiling.md) and [prototype measurements](../research/garage-app-rust-driver.md) with the [release criteria](design-runner-ci-and-benchmarks.md). Distinguish measured results from unverified end-to-end costs and required parity checks.

Record the approved design as the map's implementation-ready spec, linking the decisions and evidence it relies on. Stop at the handoff, before production implementation.

## Resolution

Approved the [Flutter `flux test` architecture and rollout spec](../spec.md). The Flutter coordinator owns one invocation and closes automatic delegation at the first project build hook or real Test Bootstrap launch. Fatal preparation failures cancel sibling work; isolated suite failures do not. Cancellation never replays work.

Ship graph repair and guarded delegation independently. Validate stateless and resident execution in internal builds. Keep Flutter as the production default until every mandatory gate passes; a shortfall calls for profiling, not weaker criteria. Rollback affects new invocations only.

The [phase profile](../research/garage-app-profiling.md) and [throwaway driver](../research/garage-app-rust-driver.md) support the architecture, not a production speed claim. The handoff completes the map; implementation and release qualification are separate work.
