# 04: Confirm private benchmark access and custody

Type: task

Status: open

Blocked by:

## Question

Can a named operator use `garage-app` revision `8bb755f7f1e` on an approved local reference host without exposing source or raw results?

**Have:** [prior profiling](../../../docs/wayfinder/flutter-test-runner/tickets/profile-garage-app-flutter-test.md) identifies the Apple M5 as a reference candidate, not continuing access. The [qualification handoff](../../../.superpowers/sdd/spec/evidence/runner-13/13-report.md) reports no private run.

**Need:** ask `lynicis`, the proposed local custodian, to confirm or name the authorized custodian and operator. Obtain permission before inspecting any private checkout, export or manifest.

- [ ] Establish whether the pinned Git object, read-only export rights, matching SDK and package cache, isolated scratch space and a quiet window are available. Record who can supply missing access, not private paths or credentials.
- [ ] Confirm who may prepare and review observable edits, inspect raw results and run the full validator locally. Agree restricted local storage outside the tracked tree, retention and disposal for exports, the edits manifest, raw logs, references and reports. No hosted artifact store or cloud sync for private material.

Return authorization boundaries, named custodians and host candidates only. Do not open the workload, create exports or publish artifacts as part of this access check.
