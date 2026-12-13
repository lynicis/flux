<p align="center">
  <img src="assets/logo.png" width="240" alt="flux logo: an orange crab in a mechanic apron running a package conveyor belt">
</p>

A Flutter/Dart package manager and script runner in a single Rust binary.

flux talks to pub.dev directly (no `flutter pub` subprocess), writes a
pub-compatible `pubspec.lock` and `.dart_tool/package_config.json`, and runs
named scripts from `flux.yaml` or `pubspec.yaml`.

> **Status: early.** Version 0.1.3, pre-1.0, expect breaking changes between
> releases. The dependency path is exercised against real Flutter apps; the
> corners listed under [Limitations](#limitations) are not implemented yet.

**Use `flutter pub` instead if** you need workspaces (`workspace:` pubspecs) or
`publish`. flux supports neither yet.

## Benchmark

![Terminal recording of the flux get and flux test benchmarks](assets/benchmark.gif)

Local results on Apple Silicon with Flux 0.2.0, Flutter 3.50.3, and Dart 3.14.3.
Each command was measured five times after warmup.

### Benchmarking `flux get`

Both commands use the same app with 77 dependencies and a warm pub cache.

| Command                             |    Median |      Best | vs `flutter pub get` |
| ----------------------------------- | --------: | --------: | -------------------: |
| `flutter pub get`                   | 773.89 ms | 718.65 ms |             baseline |
| `flux get`                          |   4.07 ms |   3.34 ms |          190x faster |
| `flutter pub get` (no `.dart_tool`) | 769.74 ms | 726.31 ms |             baseline |
| `flux get` (no `.dart_tool`)        |   5.29 ms |   4.56 ms |          145x faster |
| `flux get --offline`                |   3.05 ms |   2.80 ms |          254x faster |

The `get` gap comes from doing less work, not from a cache trick:

- `flux` is one native binary, so there is no Dart VM start-up.
- An up-to-date `pubspec.lock` is hydrated from the local cache without
  resolving or contacting pub.dev.
- A warm-resolution cache keyed by the exact `pubspec.yaml` + `pubspec.lock`
  bytes skips re-parsing every cached package pubspec on repeat runs.
- `.dart_tool/package_config.json` is only rewritten when its package list
  changes, so file watchers stay quiet.
- SDK package discovery is lazy, and pub.dev metadata is served from disk while
  the server's `cache-control: max-age` is still valid.

### Benchmarking `flux test`

The benchmark uses a small calculator suite in two temporary projects. It
resolves dependencies before timing and alternates which runner goes first.

| Project         | Command                 |     Median |       Best |   vs SDK runner |
| --------------- | ----------------------- | ---------: | ---------: | --------------: |
| Standalone Dart | `dart test`             |  295.08 ms |  292.58 ms |        baseline |
| Standalone Dart | `flux test`             |    2.72 ms |    2.26 ms |  108.5× as fast |
| Flutter         | `flutter test --no-pub` | 1282.94 ms | 1243.27 ms |        baseline |
| Flutter         | `flux test`             | 1277.32 ms | 1260.31 ms | 0.44% less time |

The Dart comparison includes runner startup; it does not predict speed on
larger suites. The Flutter comparison measures delegation overhead, not a
different test runner. Neither comparison has a pass/fail timing threshold.

### Recording and reproduction

Recorded with asciinema ([download the cast](assets/benchmark.cast)). With
Flutter and access to pub.dev, run both benchmarks:

```sh
cargo test --locked --release --test benchmark --test test_benchmark -- --ignored --nocapture
```

Set `FLUX_BENCHMARK_RUNS=20` for more samples. Numbers vary with hardware, SDK,
and cache state.

## Install

| Platform           | Command                                                                                  |
| ------------------ | ---------------------------------------------------------------------------------------- |
| Homebrew           | `brew install lynicis/tap/flux-cli`                                                      |
| Scoop              | `scoop bucket add lynicis https://github.com/lynicis/scoop-bucket && scoop install flux` |
| Chocolatey         | `choco install flux-cli`                                                                 |
| Ubuntu (PPA)       | `sudo add-apt-repository ppa:lynicis/flux && sudo apt install flux`                      |
| Cargo (Rust 1.92+) | `cargo install flux-pm`                                                                  |

Check it works, from a Flutter project directory:

```sh
flux --version
flux get --dry-run
```

flux finds the Flutter SDK via `FLUTTER_ROOT` or `flutter` on `PATH`, and uses
`$PUB_CACHE` (default `~/.pub-cache`), so caches are shared with the Dart SDK
tooling.

## Agent Skills

flux ships an [agent skill](skills/flux-cli/) that teaches AI coding agents how
to use the CLI. Install it with [skills.sh](https://skills.sh):

```sh
npx skills add lynicis/flux
```

Works with Claude Code, Codex, Cursor, Qoder, and [75+ other
agents](https://github.com/vercel-labs/skills/blob/main/docs/agents.md).

## Commands

```text
flux init [--name NAME]            create flux.yaml with default scripts (optional if scripts are in pubspec.yaml)
flux get [--offline] [--dry-run] [--dart-version VERSION]
flux add <pkg[@constraint]>... [--dev] [--dry-run]
flux remove <pkg>... [--dry-run]
flux upgrade [pkg]... [--dry-run]  upgrade to compatible versions
flux outdated [--json]
flux deps [--dev] [--json]
flux search <query> [--limit N] [--json]
flux info <package> [--json]
flux test [FILE]                  run Flutter tests or interpret standalone Dart tests
flux run [--list] <script> [args...]
flux clean [--all]             remove build artifacts and generated files
```

Global options: `-C/--directory <PATH>`, `-v/--verbose`.

`get` keeps versions already in `pubspec.lock` when they still satisfy the
constraints; `upgrade` unlocks all dependencies, or only the named ones, and
skips versions that would downgrade a locked package from the same package
registry. Use `flux get` if a manifest or SDK change requires a downgrade.
`--dry-run` resolves and prints changes without writing or downloading anything.
`clean` removes `build/`, `.dart_tool/`, `.flutter-plugins`,
`.flutter-plugins-dependencies`, and `.packages`; pass `--all` to also remove
`pubspec.lock`.

## Running tests

Flux recognizes Flutter projects by their Flutter SDK dependencies, Flutter
environment constraint, or `flutter:` section in `pubspec.yaml`. It also
checks transitive Flutter requirements in `pubspec.lock` and local path
dependencies. It runs `flutter test --no-pub` from the project root using
`FLUTTER_ROOT` or `flutter` on `PATH`. Run `flux get` first if dependencies
are not ready. An optional `FILE` is resolved from the project root and
passed to Flutter. Flutter's output and exit status pass through unchanged.

### Standalone Dart tests

In pure-Dart projects, `flux -C path/to/project test` runs `test/**/*_test.dart`
recursively, in sorted file order, without following symlinked directories. Use
`flux -C path/to/project test test/example_test.dart` to run just one `.dart`
file. `-C` can point to a directory inside the project; relative file selectors
start at the `pubspec.yaml` directory. Flux reports each test by name and exits
nonzero on a failed test, a suite it cannot run, or when no tests are found.
`flux run test` still runs the configured shell script, not this interpreter.

Copy the native Flux binary, your sources, `.dart_tool/package_config.json`
(version 2), and any **imported** dependency sources needed by that config.
`package:` imports use its `rootUri` and `packageUri` entries. Paths must still
resolve on the destination machine; copying a config does not relocate
absolute paths. Flux does not load a Dart or Flutter SDK, fetch packages, or
write project files.

To start from an unprepared pure-Dart project **without an installed SDK**,
resolve and download packages explicitly with Flux, then run the tests:

```sh
flux -C path/to/project get --dart-version 3.11.0
flux -C path/to/project test
```

Set `--dart-version` to the exact Dart version targeted by the project. It is
used to check and resolve package constraints; it does not install an SDK,
enable Flutter dependencies, or make the interpreter compatible with that
Dart release. Without the flag, `flux get` still detects the installed SDK.
The [offline verification](docs/standalone-dart-verification.md) runs both
unchanged tests from the published `is_even` 1.0.1 release and shows how an
application-only mutation fails one of them by name.

The Rust interpreter validates each suite and its transitive imports before
running its `void main()`. This is **not** general Dart or `package:test`
compatibility. The current subset is:

- **Libraries:** optional `library;` or `library name;` (including dotted names),
  unprefixed imports, and unconditional `export 'uri';` of source libraries.
  `package:` paths and relative paths in the same directory or a subdirectory
  are supported.
  Public top-level functions are available through direct imports and
  transitive re-exports; `_private` functions stay local. Ambiguous exports
  fail. No explicit `dart:` libraries, import prefixes, combinators,
  conditional directives, parts, or language version overrides.
- **Functions and statements:** synchronous top-level functions with explicit
  return types and typed required positional parameters. Return and parameter
  types are `int`, `bool`, and `String`, plus `void` for block-bodied functions.
  Value-returning functions can also use `=>`. Blocks allow initialized
  `var`, `final`, and explicitly typed locals, expression statements, and a
  final `return` (`return;` for `void`). A typed mutable `late` local can be
  declared without an initializer; reading it before assignment fails.
  `name = value;` assigns to a mutable local or parameter with type checking.
  No `late final`, lazy initializers, compound assignments, or assignment
  expressions. Local shadowing is limited.
- **Expressions:** decimal signed-64-bit-range integers, `true`/`false`,
  single-line strings (including raw strings and escapes for quotes, `\`,
  and `$`), local and parameter reads, named calls with positional arguments,
  and parentheses. Operators are integer `+`,
  `-`, `*`, `%` (Euclidean modulo), unary `-`, Boolean `!`, and scalar `==`
  and `!=`. Integer overflow and modulo by zero are errors.
  Line and nested block comments are accepted. No other string escapes,
  interpolation, collections, nullable types, floating point, generics,
  classes, member access, branches, loops, exceptions, or async code.
- **Testing APIs:** importing `package:test/test.dart` enables Rust
  implementations of `test`, `group`, `setUp`, `expect`, `equals`, `isTrue`,
  and `isFalse`; Flux resolves the `test` package entry but does not execute
  its Dart source. Register tests and nested groups from `main` or a `group`
  callback. `setUp` runs before each test in its scope, outermost first and in
  registration order within each scope. Synchronous `() { ... }` callbacks
  share captured bindings, including mutable locals. `expect` checks scalar
  equality in tests, setup callbacks, and helpers they call. It supports
  `equals(value)`, `isTrue`, and `isFalse` as its second argument. Other
  matchers and hooks, async tests, skips, named arguments,
  reporters, `dart_test.yaml`, and Flutter widget tests are unsupported.

Unsupported syntax, calls, types, or imports produce a source file and line
diagnostic instead of being skipped. The interpreter also bounds library count,
expression nesting and length, call depth, and the instructions run by `main`
or any one test, including its setup. Flux is not a replacement for the Dart
analyzer; in particular, it checks late initialization at runtime.

## Scripts

Scripts can be defined in `flux.yaml` or directly in `pubspec.yaml` under a
`flux:` key. `flux.yaml` takes precedence when both exist.

**`flux.yaml`:**

```yaml
name: my_app
scripts:
  test: flutter test
  analyze:
    run: dart analyze
    description: Static analysis
    env:
      CI: "1"
```

**`pubspec.yaml`:**

```yaml
name: my_app
dependencies:
  flutter:
    sdk: flutter

flux:
  scripts:
    test: flutter test
    analyze:
      run: dart analyze
      description: Static analysis
      env:
        CI: "1"
```

```sh
flux run test --coverage
```

Scripts run through `sh -c` in the project root. `FLUX_ROOT`, `FLUX_SCRIPT`, and
any declared `env` values are set. Arguments are available as `$@`/`$1…$9`; if
the command does not reference positional parameters, arguments are appended to
the command.

## Dependency sources

- Hosted packages from pub.dev (and custom `hosted:` URLs using the pub API).
- `path:` dependencies, including transitive ones.
- `git:` dependencies (`url`, optional `ref`, optional `path`), cloned into the
  standard pub cache.
- `sdk:` packages from the Flutter SDK (`flutter`, `flutter_test`, …).
- `dependency_overrides` for all of the above.

Resolution uses the PubGrub algorithm with pub's SDK rules: null-safe packages
with `<3.0.0` bounds are compatible with Dart 3, and Flutter upper bounds are
ignored for dependencies. Archive downloads are verified against pub.dev's
SHA-256 and extracted under `hosted/pub.dev/<name>-<version>`.

## Offline

`flux get --offline` rebuilds `.dart_tool/package_config.json` from the existing
`pubspec.lock` using only packages already present in the pub cache. It fails if
the lockfile is missing or stale relative to `pubspec.yaml`.

## Limitations

- Workspace/monorepo pubspecs (`workspace:`) are not supported.
- `flux publish` is not implemented.
- `outdated` reports hosted direct dependencies only.

## License

MIT — see [LICENSE](LICENSE).
