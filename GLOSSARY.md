# Flux

Domain vocabulary for Flux, a Rust CLI for Flutter and Dart dependency management, project scripts, and test execution.

## Test Execution

**Test Suite**:
A single `*_test.dart` file executed as one isolated unit containing one or more test cases.
_Avoid_: test file, test script

**Test Bootstrap**:
The generated Dart entrypoint that wraps selected **Test Suites** and dispatches each `flutter_tester` OS process to one **Test Suite** with its nearest `flutter_test_config.dart`, golden file comparator, and `RemoteListener` channel.
_Avoid_: listener script, wrapper, harness, test dispatcher

**Test Bundle**:
The assets, fonts, compiled shaders and native asset manifest shared by the **Test Suites** in a Flutter test run. The manifest identifies native libraries that the suites can load.
_Avoid_: asset cache, test build

**Compiler Daemon**:
An auto-managed, per-project background process that keeps `frontend_server` warm in memory across `flux test` invocations.
_Avoid_: resident server, test daemon, build server

**Flutter Fallback**:
Delegation of an entire Flutter test invocation to the installed Flutter runner before Flux launches any project build hook or real **Test Bootstrap**. Running without the **Compiler Daemon** is still direct execution by Flux.
_Avoid_: retry, daemon fallback
