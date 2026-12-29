# 02: Confirm access to public native runners

Type: task

Status: open

Blocked by:

## Question

Which native runners and operators can actually collect and retrieve public receipts for the same clean candidate?

**Have:** the [public qualification workflow](../../../.github/workflows/flutter-runner-qualification.yml) and [reusable correctness jobs](../../../.github/workflows/flutter-runner.yml) specify `ubuntu-latest`, `macos-latest` and `windows-latest`. Configuration proves neither access nor a passing run. Local macOS smoke and Linux/Windows cross-checks do not cover the matrix.

**Need from `lynicis` or a named delegate for each OS:**

- [ ] Confirm who can make an approved candidate revision available, dispatch the workflow, and retrieve and retain all `flutter-qualification-*` directories, including failed-run logs. Record authorization, runner capacity, artifact access and retention, not credentials.
- [ ] Confirm native access to both stable pins, dependencies and release tooling for correctness, including [hook-data parity on each pin](05-decide-stock-hook-data.md#answer), plus capacity for full public comparisons and 100 seeded races per OS. If hosted access is unavailable, identify an equivalent native host, operator and evidence transfer path, or mark the gap explicitly.

Return one row per OS with host, operator, confirmed access, missing access and who can grant it. Do not push a ref or start jobs to check permissions.
