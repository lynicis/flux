# 11: Approve the positive stock SDK and configuration

Type: grilling

Status: resolved

Blocked by: 10

Inputs: [Decide what counts as stock hook-data parity](05-decide-stock-hook-data.md#answer) and [Verify a reproducible positive stock hook-data reference](10-verify-positive-stock-reference.md).

## Question

After the user sees the concrete stock result, which exact Flutter SDK and configuration, if any, do they approve for the positive comparison on Linux, macOS and Windows?

The user deferred whether a supported experimental opt-in counts. Present the default and any opt-in separately, with source, build identity, raw stock behavior, Flux route and remaining host gaps. Ask the user explicitly before accepting an opt-in. Record the exact SDK, immutable revisions, per-host acquisition and integrity checks, effective channel and identical settings for stock and Flux. An SDK selection is not permission to provision or dispatch it.

If no build has demonstrated a positive stock result, record the blocker and what evidence would allow reconsideration. No branch name, patch, direct-only success or skipped host can satisfy the positive requirement. This decision does not change the stable pins, implement a gate or qualify a release.

## Answer

Closed as out of scope under [Decide what counts as stock hook-data parity](05-decide-stock-hook-data.md#answer). The release plan covers only the pinned stable SDKs. No additional SDK or experimental setting was selected or approved.
