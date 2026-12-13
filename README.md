<p align="center">
  <img src="assets/logo.png" width="240" alt="Flux mascot: an orange crab running a package conveyor belt">
</p>

# Flux

A package manager and script runner for Flutter and Dart, in a single native binary.

Flux resolves dependencies directly against pub.dev without running `flutter pub`.
It shares the pub cache and writes a pub-compatible `pubspec.lock` and
`.dart_tool/package_config.json`. It also runs named project scripts and tests.

> Flux is pre-1.0; releases may introduce breaking changes. See the
> [changelog](CHANGELOG.md). Use `flutter pub` or `dart pub` for
> [workspaces and publishing](#limitations).

## Install

| Package manager | Command |
| --- | --- |
| Homebrew | `brew install lynicis/tap/flux-cli` |
| Scoop | `scoop bucket add lynicis https://github.com/lynicis/scoop-bucket && scoop install flux` |
| Chocolatey | `choco install flux-cli` |
| Ubuntu (PPA) | `sudo add-apt-repository ppa:lynicis/flux && sudo apt install flux` |
| Cargo (Rust 1.92+) | `cargo install flux-pm` |

## Benchmark

![Terminal recording of the flux get and flux test benchmarks](assets/benchmark.gif)

Local results on Apple Silicon with Flux 0.2.0, Flutter 3.50.3, and Dart 3.14.3.
Each command was measured five times after warmup.

### Benchmarking `flux get`

All runs used the same app with 77 dependencies and a warm pub cache. For the
rows marked “no `.dart_tool`”, the directory was removed before each run.

| Command                             |    Median |      Best | vs `flutter pub get` |
| ----------------------------------- | --------: | --------: | -------------------: |
| `flutter pub get`                   | 773.89 ms | 718.65 ms |             baseline |
| `flux get`                          |   4.07 ms |   3.34 ms |          190x faster |
| `flutter pub get` (no `.dart_tool`) | 769.74 ms | 726.31 ms |             baseline |
| `flux get` (no `.dart_tool`)        |   5.29 ms |   4.56 ms |          145x faster |
| `flux get --offline`                |   3.05 ms |   2.80 ms |          254x faster |

On repeat runs, Flux can reuse the lockfile and cached packages instead of
solving again. Its warm cache also lets it skip re-parsing package manifests
when the inputs haven't changed. Flux leaves `.dart_tool/package_config.json`
alone when the package list is unchanged.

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

### Quick start

From an existing Flutter or Dart project, check the installation and install the project's dependencies:

```sh
flux --version
flux get
```

Flux looks for Flutter via `FLUTTER_ROOT` or `flutter` on `PATH`. For Dart-only
projects, it can fall back to `dart` on `PATH`. Set `PUB_CACHE` to use a specific
pub cache; Flux defaults to `~/.pub-cache`. For SDK-free Dart projects, see
[how to resolve dependencies and run tests](#standalone-dart-tests).

To preview dependency changes, run `flux get --dry-run`. Dry runs skip project
writes and hosted archive downloads, but can still contact registries and update
caches.

## Commands

| Command | What it does |
| --- | --- |
| `flux get [--offline] [--dry-run] [--dart-version VERSION]` | Resolve and install project dependencies. |
| `flux add <pkg[@constraint]>... [--dev] [--dry-run]` | Add dependencies to `pubspec.yaml`. |
| `flux remove <pkg>... [--dry-run]` | Remove direct dependencies. |
| `flux upgrade [pkg]... [--dry-run]` | Upgrade dependencies, optionally targeting named packages. |
| `flux outdated [--json]` | Check direct dependencies for newer versions. |
| `flux deps [--dev] [--json]` | Show the resolved dependency tree. |
| `flux search <query> [--limit N] [--json]` | Search pub.dev. |
| `flux info <package> [--json]` | Show package details. |
| `flux test [FILE]` | Run [Flutter or standalone Dart tests](#running-tests). |
| `flux init [--name NAME]` | Create `flux.yaml` with default scripts. |
| `flux run --list` | List available [scripts](#scripts). |
| `flux run <script> [args...]` | Run a named script and forward its arguments. |
| `flux clean [--all]` | Remove build artifacts and generated files. |

Use `-C <PATH>` (`--directory`) to start in another directory or `-v` (`--verbose`)
for extra diagnostics. Run `flux <command> --help` for command-specific options.

`flux clean` removes `build/`, `.dart_tool/`, `.flutter-plugins`,
`.flutter-plugins-dependencies`, and `.packages`. Add `--all` to also delete
`pubspec.lock`.

## Dependency sources

- Hosted packages from pub.dev or a custom `hosted:` registry that implements the pub API.
- Local `path:` dependencies, including transitive ones.
- `git:` dependencies with a `url` and optional `ref` or `path`, cloned into the pub cache. These require `git`.
- `sdk:` packages bundled with Flutter, such as `flutter_test`.
- `dependency_overrides` for any of these sources.

`flux get` prefers compatible versions already in `pubspec.lock`. `flux upgrade`
unlocks all packages by default, or just those you name. It won't downgrade a
locked hosted package from the same registry. Use `flux get` if a manifest or SDK
change requires a downgrade.

Flux resolves versions with PubGrub. It accepts `<3.0.0` as a Dart 3-compatible
upper bound for null-safe packages and ignores Flutter upper bounds on
dependencies. When a registry supplies a SHA-256 checksum, Flux verifies the
archive before installing it into the cache.

## Offline

Run `flux get --offline` to regenerate the project's `.dart_tool/` package files
without network access. The existing lockfile must still match the project and
SDK, and the required packages must already be available locally.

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

Put named commands under `scripts:` in `flux.yaml`. Use a string for a simple
command, or set `run:` and add a `description:` or `env:` as needed. `flux init`
can create a starter file.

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

Or add this block to your existing `pubspec.yaml`:

```yaml
flux:
  scripts:
    test: flutter test
```

```sh
flux run --list
flux run test --coverage
```

Flux searches the current directory and its parents for `flux.yaml` before
checking `pubspec.yaml` for `flux.scripts`. It runs the command in the directory
containing the chosen config, sets `FLUX_ROOT` and `FLUX_SCRIPT`, and applies the
script's `env` values. It returns the script's exit status.

On Unix, Flux uses `sh -c`. Use `"$@"` or positional parameters like `"$1"` to
control where arguments go. If the command doesn't reference positional
arguments, Flux appends them. On Windows, Flux passes the command and arguments
to `cmd /C`.

### Benchmark recording and reproduction

With Flutter on `PATH` and access to pub.dev, run the [dependency benchmark](tests/benchmark.rs)
and [test-runner benchmark](tests/test_benchmark.rs) from this repository:

```sh
cargo test --locked --release --test benchmark --test test_benchmark -- --ignored --nocapture
```

Set `FLUX_BENCHMARK_RUNS=20` for more samples. Results vary with the hardware, SDK,
and cache state. See the original [asciinema recording](assets/benchmark.cast).

## Limitations

- Pub workspaces (`workspace:` pubspecs) aren't supported.
- Flux doesn't publish packages.
- `flux outdated` only reports direct hosted dependencies.

## Agent Skills

The [Flux agent skill](skills/flux-cli/) teaches coding agents how to use the
CLI. Install it with [skills.sh](https://skills.sh):

```sh
npx skills add lynicis/flux
```

## License

MIT — see [LICENSE](LICENSE).
