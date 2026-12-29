# 09: Decide how to obtain direct hook evidence on Flutter 3.47.9

Type: grilling

Status: open

Blocked by: 01, 05

Inputs: [Verify stock hook-data support on the pinned SDKs](01-verify-stock-hook-data.md#answer) and [Decide what counts as stock hook-data parity](05-decide-stock-hook-data.md#answer).

## Question

How can an operator obtain an independent Flux `direct` comparison for the public hook fixture on Flutter 3.47.9 without bypassing SDK admission? The expected result on this pin is a passing assertion that hook data is unavailable, not a positive asset load. Which reproducible dependency graph, preparation steps and route evidence would establish that result for the delegated reviewer before a candidate is selected?

The observed Flutter Fallback is separate from the stock data capability. Identify any fixture, dependency, SDK or probe change that would require separate approval and requalification. If there is no acceptable direct path, record the blocker and the condition for revisiting it. Do not count a delegated comparison as direct or change any gate here.
