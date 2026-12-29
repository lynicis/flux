# 01: Verify stock hook-data support on the pinned SDKs

Type: research

Status: resolved

Blocked by:

## Question

What does unmodified `flutter test --no-pub` actually request, bundle and expose to a Test Suite on Flutter **3.50.4** and **3.47.9**? Can either satisfy the positive stock check? If not, is there a reproducible, exact data-capable stock SDK to propose?

Start with the [3.50.4 stock error](../../../.superpowers/sdd/spec/evidence/runner-13/qualification/ticket13-stock-final.0NWp7f/release-stock-hook-data.flutter.stderr) and [exit status](../../../.superpowers/sdd/spec/evidence/runner-13/qualification/ticket13-stock-final.0NWp7f/release-stock-hook-data.flutter.exit). The hook said `SDK did not request Dart data assets`. This is one macOS observation, not evidence about 3.47.9 or all platforms.

- Check each exact SDK's feature configuration and test hook path against its source and an independent public-fixture stock run. Distinguish native code hooks from Dart data assets and a disabled feature from a fixture, setup or runner failure.
- Record host, Flutter channel/version, framework and engine revisions, Dart version, flags, hook input, asset lookup, exit status, diagnostics and reference output. Compare with the same fixture on Flux, recording the route and whether a feature override was used. Keep raw receipts local; identify missing SDK access rather than extrapolating.
- Report supported, disabled or unverified per pin, with evidence. If proposing another SDK, identify the exact build and demonstrate **stock** positive behavior; a floating channel, patched SDK or direct-only fixture is not proof. If none is verified, say so.

Return facts and limits to the user, not a gate change. No hosted run, private fixture or SDK provisioning without permission.

## Answer

[Source analysis and local receipts](../research/stock-hook-data.md) show that **Dart data assets are unavailable on Flutter 3.50.4 and 3.47.9 stable**. On macOS arm64, both independent stock runs requested only `code_assets/code` and exited 1 before the Test Suite started. Separate diagnostic runs found no manifest entry and `rootBundle.loadString` failed. No other stock SDK has demonstrated a positive result in this investigation.

Flux ran `direct` on 3.50.4. On 3.47.9 it delegated because `stack_trace` differed from the SDK, then because `meta` differed after matching `stack_trace`. This is a separate blocker for [Decide how to obtain direct hook evidence on Flutter 3.47.9](09-decide-previous-sdk-hook-compatibility.md). The user authorized only a temporary 3.47.9 installation for this investigation. It was removed. Subsequent decision: [Decide what counts as stock hook-data parity](05-decide-stock-hook-data.md#answer).
