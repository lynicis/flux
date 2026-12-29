# 05: Decide what counts as stock hook-data parity

Type: grilling

Status: resolved

Blocked by: 01

## Question

Given [Verify stock hook-data support on the pinned SDKs](01-verify-stock-hook-data.md#answer), what evidence establishes parity when stock Flutter does not request Dart data assets? When should a positive data-asset test become mandatory?

## Answer

**The user approved parity with the pinned stable SDKs only.** This supersedes the previously approved split gate. Flux must match the SDK a user runs, not implement an unavailable feature. A separate data-capable SDK, experimental opt-in or positive result on another channel is not a release prerequisite.

### Required comparisons

Run Flutter **3.50.4 and 3.47.9** on Linux, macOS and Windows: six native comparisons. Determine the expected behavior for each pin from the unmodified SDK's effective stable configuration and actual stock hook input. Do not force the feature on or off. Recheck support whenever a pin changes.

| Verified stock behavior | Required result on both stock Flutter and direct Flux |
| --- | --- |
| Data assets unavailable | Each runner requests only `code_assets/code` in this fixture. The hook runs and returns successfully without emitting data. The Test Suite verifies the key is absent from the manifest and `rootBundle.loadString` fails because that asset is missing. The test asserting absence must **pass**. |
| Data assets supported | The hook receives `data_assets/data`, produces the file and the runner includes it in the Test Bundle. The Test Suite verifies the exact contents and the single manifest variant. This positive test becomes mandatory for that stable pin as soon as it supports data assets, even if the other pin still does not. |
| Missing, ambiguous or conflicting evidence | The cell is unverified and blocks qualification. A failed positive test never reclassifies a feature as unavailable. |

The [public fixture](../../../tests/fixtures/flutter_runner/qualification_hooks.rs) uses `packages/qualification_data/qualified.txt`. When supported, `rootBundle.loadString` must return exactly `data from a root dev dependency` and the sole variant must have that same key.

### Evidence and review

Use one clean release candidate across all cells. For each comparison, use separate clean project copies with the same SDK, settings, fixture and lockfile. Independent `flutter test --no-pub` and Flux `route=direct` runs must both exit zero. Compare selected Test Suites and the multiset of case names and outcomes, including duplicates. Flutter Fallback, two failures or a direct-only result cannot establish parity. Keep the separate `hook_data_direct_only` check without requiring experimental support on stable.

Retain the candidate SHA, binary and fixture identities, OS and architecture, Flutter channel and version, framework and engine revisions, Dart version, settings, commands, lockfile, hook input and output, manifest and lookup results, complete Flutter JSON reference, stdout, stderr, exit codes, and Flux route and launch evidence.

**Reviewer:** The user delegated hook-data evidence review to this assistant (OpenAI Codex), not host operation, infrastructure access or final release approval.

**Current review — no-go.** [Local research](../research/stock-hook-data.md) confirms that both pins disable data assets on macOS. That limitation is not a blocker. The original hook threw before the Test Suite started, and the separate diagnostics failed rather than asserting absence successfully. Flux also delegated on 3.47.9; [Decide how to obtain direct hook evidence on Flutter 3.47.9](09-decide-previous-sdk-hook-compatibility.md) remains open. None of these research runs qualifies a release cell.

### Implementation requires separate authorization

The [current collector and validator](../../../.github/scripts/flutter_runner_qualification.py) still require positive `stock_hook_data` on every stable cell. Before selecting a candidate, separately authorize and review changes to the fixture and evidence checks so each existing stable cell verifies its expected behavior. Preserve both pins and all three native OSes. No extra SDK job is needed. Reject missing or delegated results rather than skipping an unavailable feature.

After integration, rerun full qualification on one clean candidate. All other release requirements, the full validator's `qualified: true` verdict and final human approval remain mandatory. This planning decision does not change executable checks or enable direct execution in production.
