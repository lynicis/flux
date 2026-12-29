# Qualify the Flutter test runner for release

Label: wayfinder:map

## Destination

An approved path to closing [Qualify the runner for release](../flutter-test-runner/issues/13-qualify-runner-release.md), with named operators, hosts, reviewers and decision authority, required receipts and an explicit go/no-go rule for one clean candidate. Approving the path does **not** qualify the release.

## Notes

- **Current verdict: no-go.** [Qualification tooling](../../.superpowers/sdd/spec/progress.md) landed at `2221a71`. The [clean candidate](../../.superpowers/sdd/spec/13-final-live.CNuUFp/candidate.txt) passed [two macOS live checks](../../.superpowers/sdd/spec/13-final-live.CNuUFp/live.log) and a [six-scenario race smoke](../../.superpowers/sdd/spec/13-final-live.CNuUFp/race-smoke/races.json). The [earlier receipts](../../.superpowers/sdd/spec/evidence/runner-13/13-report.md) include a failed stock hook-data check on Flutter 3.50.4, not a pass on either stable pin. No local investigation, smoke or cross-build substitutes for native release evidence.
- [Define cross-platform runner checks and benchmark validity](../../docs/wayfinder/flutter-test-runner/tickets/design-runner-ci-and-benchmarks.md) and the [full validator](../../.github/scripts/flutter_runner_qualification.py) remain in force. The approved hook-data plan below is not yet implemented; it waives no check. Production delegates to `flutter test --no-pub`. [Enable direct execution for eligible requests](../flutter-test-runner/issues/14-enable-direct-execution.md) stays blocked until the full verdict is `qualified: true` and qualification closes.
- **Parallel work:** Public and quiet-host access inform native placement; quiet-host and private access inform the reference comparison. Access planning can proceed alongside the direct execution compatibility decision. Reconcile direct execution and host coverage for both stable pins before final approval.
- **Ownership:** `lynicis` is the proposed coordinator and approval contact, not a confirmed operator or a claim on any ticket. Record actual names and accepted responsibilities before approving the path. An approval to plan is not permission to dispatch, provision, access private data or publish.
- Use the [local tracker](../../docs/agents/issue-tracker.md#wayfinding-operations). Scan [child tickets](issues/) in number order; take only open, unclaimed work whose blockers are resolved. Use `grilling` and `domain-modeling` for decisions, `research` for investigations. Keep findings local. Write Markdown in English and present findings in Turkish in chat. Ask the user for decisions; never infer consent from a receipt.

## Decisions so far

- [Verify stock hook-data support on the pinned SDKs](issues/01-verify-stock-hook-data.md#answer): Both stable pins requested only code on macOS arm64. Flux also delegated on 3.47.9. Neither pin passed the positive stock check.
- [Decide what counts as stock hook-data parity](issues/05-decide-stock-hook-data.md#answer): Match each stable pin directly. Verify absence when data assets are unavailable and require positive loading as soon as that pin supports them.

## Not yet specified

<!-- The observed SDK compatibility constraint is tracked as a child decision. -->

## Out of scope

- [Verify a reproducible positive stock hook-data reference](issues/10-verify-positive-stock-reference.md#answer): A separate SDK is unnecessary for parity with the pinned stable releases.
- [Approve the positive stock SDK and configuration](issues/11-approve-positive-stock-reference.md#answer): No experimental SDK or opt-in is required to qualify stable behavior.
- Reopening [Speed up Flutter flux test runner](../../docs/wayfinder/flutter-test-runner/MAP.md) or the resolved implementation tickets 01–12.
- Changing code, gates or workflows; collecting release results, closing implementation tickets or enabling direct execution. No hosted jobs, private workload access, pushes or uploads as part of charting.
