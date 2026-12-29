# 08: Approve the release decision and evidence handoff

Type: grilling

Status: open

Blocked by: 05, 06, 07, 09

Inputs: [Decide what counts as stock hook-data parity](05-decide-stock-hook-data.md#answer), [Choose native qualification hosts and owners](06-assign-native-qualification.md), [Approve the controlled garage-app comparison](07-approve-garage-comparison.md) and [Decide how to obtain direct hook evidence on Flutter 3.47.9](09-decide-previous-sdk-hook-compatibility.md).

## Question

Who accepts the evidence, runs the full validator and authorizes closing [Qualify the runner for release](../../flutter-test-runner/issues/13-qualify-runner-release.md)? Approve the following decision procedure with the user, **not** a release verdict.

- **Name the people.** Propose `lynicis` as release decision owner and local validator operator, subject to confirmation or named delegation. Record accepted names for candidate selection, public correctness/race review, each OS's lifecycle and leak review, private parity/speed and redaction review, full validation and final sign-off. Record who owns failed evidence and reruns. No unnamed handoffs.
- **Freeze the contract.** Require a viable direct comparison for each stable pin on every native OS. Confirm the fixture, collector and validator enforce the approved behavior for each pin, including a passing absence check where data assets are unavailable. Confirm the reference machine matches a controlled host. Require accepted access and owners for every cell. Any necessary change must be separately approved, integrated and reviewed before freezing **one clean candidate SHA**. `2221a71` identifies integrated tooling, not automatic approval of a candidate.
- **Preserve provenance.** Collect release-profile receipts for that SHA only. Match Flutter/Dart, framework and engine revisions, native hardware, fixture revisions and binary identities where required. Assemble downloaded public directories, three controlled directories with signed-off memory reviews and the private benchmark under one restricted local evidence root. Retain raw evidence; no duplicate, missing, mixed-commit, smoke or substituted results.

### Future go/no-go check

The authorized operator runs the [full validator](../../../.github/scripts/flutter_runner_qualification.py) from that clean checkout, locally, **without** `--public-only`:

```sh
python .github/scripts/flutter_runner_qualification.py validate "$EVIDENCE_ROOT" \
  --commit "$(git rev-parse HEAD)" --summary "$REPORT_DIR/release-report.md"
```

**Go:** reviewers accept every mandatory receipt and the operator records the matching SHA, exit **0**, sanitized Markdown and JSON with **`qualified: true`**, and the decision owner's sign-off. Only then may qualification close. [Enable direct execution for eligible requests](../../flutter-test-runner/issues/14-enable-direct-execution.md) is a separate change, never automatic.

**No-go:** any missing approval, failed or unverifiable gate, unresolved leak, public-only report, nonzero exit or absent/false verdict keeps qualification open and direct execution blocked. Preserve the failed receipts and assign the gap; a changed candidate needs its own complete evidence. Production keeps delegating to `flutter test --no-pub`.
