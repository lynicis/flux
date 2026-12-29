# 04: Run real Flutter test selections

**What to build:** Run selected cases across isolated Test Suites with Flutter-compatible selection and reporting.

**Blocked by:** 03: Run one Flutter Test Suite directly in a development build

**Status:** resolved

- [ ] Discover default and explicit targets, deduplicate overlaps, compile one shared Test Bootstrap, and run each Test Suite in a fresh process with its nearest configuration and golden comparator.
- [ ] Honor golden updates, defines, effective flavor, literal and regex case filters, worker limits, and compact/expanded reporting. Delegate machine output intact.
- [ ] Match empty, unmatched, success, failure and skip outcomes. Report worker crashes or protocol loss without replay or stopping independent suites.

Source: [Flutter test runner architecture and rollout](../../../docs/wayfinder/flutter-test-runner/spec.md).

## Answer

`fcb1238` runs deduplicated selections from one bootstrap with separate suite processes. Flutter 3.50.4 on macOS matched stock case outcomes and exit statuses in the selection fixtures; focused tests also covered nearest configuration, goldens, case filters, retries, and continuation after a worker crash. Machine output still delegates. [Evidence](../../../.superpowers/sdd/spec/04-report.md).
