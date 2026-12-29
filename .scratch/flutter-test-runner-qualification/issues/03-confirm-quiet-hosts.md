# 03: Confirm quiet native hosts and memory reviewers

Type: task

Status: open

Blocked by:

## Question

Who can reserve a quiet Linux, macOS and Windows host, run the controlled checks, and review process and memory evidence on each?

**Have:** [scaled macOS lifecycle evidence](../../../.superpowers/sdd/spec/evidence/runner-13/qualification/ticket13-controls.og3tZY/lifecycle.json) identifies an Apple M5, 10 cores, 16 GB, macOS arm64. That earlier smoke proves neither a reservation nor real idle expiry. No quiet Linux or Windows host is established by the receipts. Shared CI is not a controlled host.

**Need:** `lynicis` to confirm the Mac's availability and identify or obtain commitments from Linux and Windows host owners.

- [ ] Record each machine's stable identity, OS release, architecture, CPU, RAM and parallelism; name its custodian, operator, RSS reviewer and an exclusive window. Confirm power, sleep and load controls; exclude concurrent builds and benchmarks.
- [ ] Confirm the current pinned SDK, dependencies, native process inspection/profiling, local evidence storage and capacity for the full lifecycle workload and uninterrupted ten-minute idle check using the same release binary. Identify which host, if any, may also serve as the private reference in a separate window.

Return a confirmed/needed inventory per OS, including who can unblock each missing permission or reservation. Do not treat a proposed host as booked or run measurements here.
