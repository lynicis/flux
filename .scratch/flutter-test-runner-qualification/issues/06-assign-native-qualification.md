# 06: Choose native qualification hosts and owners

Type: grilling

Status: open

Blocked by: 02, 03

Inputs: [Confirm access to public native runners](02-confirm-public-runner-access.md) and [Confirm quiet native hosts and memory reviewers](03-confirm-quiet-hosts.md).

## Question

Which named operators, hosts and reviewers does the user accept for each Linux, macOS and Windows evidence set? Approve a per-OS roster with collection windows, receipt destinations and handoff owners. A runner label alone is not an owner.

Use the [approved checks](../../../docs/wayfinder/flutter-test-runner/tickets/design-runner-ci-and-benchmarks.md#run-qualification) to size each reservation:

| Lane per native OS | Required evidence |
| --- | --- |
| Public correctness | One release hermetic run and live runs for **3.50.4 and 3.47.9**. Apply [Decide what counts as stock hook-data parity](05-decide-stock-hook-data.md#answer) within each stable run. Keep correctness JSON, passing logs, independent Flutter references, Flux diagnostics and distinct stock and direct-only hook results. |
| Public comparison | Full 3.50.4 public release CLI benchmark, every workload, mode and concurrency, raw pairs and per-invocation parity. Speeds advisory; no smoke substitution. |
| Races | **100 distinct seeded iterations per OS**, all six families (at least 16 each): identical/distinct startup, eviction, client cancellation, version replacement and idle shutdown/cleanup. Retain `races.json`, `seeds.jsonl`, raw results and PID logs. No replay, deadlock, orphan, redundant identical compile or unsafe publication/deletion. |
| Controlled Compiler Daemon | Dedicated quiet host, matching current SDK and one release binary. At least 100 observations **per operation**: connect p95 ≤500 ms, spawn-to-ready and graceful shutdown each ≤3 s, excluding compilation/queue time. Count every timeout; no failures or timeouts. Real ten-minute expiry, not a shortened clock; health checks and disk hits must not renew it. |
| Controlled memory | Combined daemon and `frontend_server` peak/idle RSS, checkpoints across 100 transitive edits and 20 selection changes, turnovers and surviving PIDs. Keep `lifecycle.json`, raw operation proofs, `idle.json` and `memory-review.json` with OS, lifecycle SHA-256, named reviewer, notes and `no_confirmed_leak` only after review. RSS totals advisory; survivors, confirmed leaks or unresolved growth block. |

Confirm actual host identities and current SDK agreement across lanes. Reconcile access to both stable pins on all three native OSes before approving the final matrix; never count a cross-build or shared timing as controlled evidence.
