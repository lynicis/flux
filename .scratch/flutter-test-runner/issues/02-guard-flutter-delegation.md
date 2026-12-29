# 02: Ship guarded Flutter delegation

**What to build:** Keep Flutter as the default while validating its inputs and protecting active runs from cleanup.

**Blocked by:** 01: Repair package graphs in `flux get`

**Status:** resolved

- [ ] Accept compatible SDK-generated metadata; reject legacy, missing, or inconsistent graphs before launch, even with `--flutter`, and tell users to run `flux get`. Testing never rewrites metadata.
- [ ] Forward original Flutter arguments in order, stripping only Flux controls; preserve streams and exit status, paths with spaces, project-root resolution, and standalone Dart routing.
- [ ] Ctrl+C cancels the delegated child. `flux clean` refuses before any deletion during an active run, preserves the root guard, and removes the lockfile only with `--all`.

Source: [Flutter test runner architecture and rollout](../../../docs/wayfinder/flutter-test-runner/spec.md).

## Answer

`5d24e66` keeps Flutter as the default and rejects incompatible graphs before launch without rewriting them. Focused CLI and macOS PTY checks covered ordered arguments and streams, Ctrl+C with descendant cleanup, and cleanup refusal while active. Live macOS checks accepted both SDK and warm-restored metadata. [Evidence](../../../.superpowers/sdd/spec/02-report.md).
