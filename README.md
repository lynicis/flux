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

### Agent Skills

The [Flux agent skill](skills/flux-cli/) teaches coding agents how to use the
CLI. Install it with [skills.sh](https://skills.sh):

```sh
npx skills add lynicis/flux
```

## Benchmark

![Terminal replay of dependency and dashboard widget test benchmarks on garage-app](assets/benchmark.gif)

Measured on `garage-app` at `bcb58941007` using an Apple M5 (16 GB RAM, macOS
27.3), a Flux 0.2.1 release build (`2a87290`), Flutter 3.50.3, and Dart 3.14.3.
Each command ran five times after an untimed warmup, with the order reversed
on alternating rounds.

### Benchmarking `flux get`

The app's lockfile contains 210 direct and transitive dependencies: 202 from
pub.dev and 8 bundled with the Flutter SDK. An empty pub cache would mean
downloading about 200 packages. These benchmarks used a populated pub cache,
so they don't measure that download. For the “no `.dart_tool`” rows, the
directory was removed before timing each run; the lockfile and pub cache
were kept.

| Command                             |     Median |       Best | Flutter / Flux median |
| ----------------------------------- | ---------: | ---------: | --------------------: |
| `flutter pub get`                   | 1032.46 ms |  941.86 ms |              baseline |
| `flux get`                          |    6.74 ms |    6.45 ms |                  153× |
| `flutter pub get` (no `.dart_tool`)  |  993.09 ms |  938.07 ms |              baseline |
| `flux get` (no `.dart_tool`)         |    5.90 ms |    5.58 ms |                  168× |
| `flutter pub get --offline`         | 1444.07 ms | 1404.48 ms |              baseline |
| `flux get --offline`                |    6.59 ms |    5.53 ms |                  219× |

Each ratio uses the matching Flutter command as its baseline. These are
end-to-end timings: Flux can reuse locked packages without solving again,
while `flutter pub get` also does Flutter-specific work such as generating
plugin metadata. This benchmark does not measure a fresh install or an
unlocked dependency solve.

### Benchmarking `flux test`

Both commands ran the 67 tests in `test/ui/features/dashboard/widgets/`
after dependencies had been installed. All 67 passed on every run.

| Command                |  Median |    Best |
| ---------------------- | ------: | ------: |
| `flutter test --no-pub` | 12.86 s |  9.62 s |
| `flux test`            | 15.93 s | 10.51 s |

`flux test` delegates to the same Flutter runner. Individual runs ranged
from 9.62 s to 21.57 s, so the median difference does not isolate the
wrapper's overhead.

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
| `flux test [OPTIONS] [FILE\|DIRECTORY ...]` | Run [Flutter or standalone Dart tests](#running-tests). |
| `flux init [--name NAME]` | Create `flux.yaml` with default scripts. |
| `flux run --list` | List available [scripts](#scripts). |
| `flux run <script> [args...]` | Run a named script and forward its arguments. |
| `flux clean [--all]` | Remove build artifacts and generated files. |

Use `-C <PATH>` (`--directory`) to start in another directory or `-v` (`--verbose`)
for extra diagnostics. Run `flux help <command>` for Flux's command help.

`flux clean` removes `build/`, `.dart_tool/`, `.flutter-plugins`,
`.flutter-plugins-dependencies`, and `.packages`. Add `--all` to also delete
`pubspec.lock`. It refuses to delete anything while Flutter tests are active
and leaves the root `.flux-test.lock` in place. Add that file to your ignore rules.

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
`FLUTTER_ROOT` or `flutter` on `PATH`. It accepts valid package metadata from
Flux or the SDK. If the metadata is missing or outdated, run `flux get` to
repair it; testing never rewrites the package graph or configuration.
Flutter receives options and targets in order, relative to the project root.
Flux controls (`--flutter`, `--no-cache`, `--no-daemon`, `-v`/`--verbose`,
and `-C`/`--directory`) are not forwarded. `--flutter` explicitly selects
the default Flutter runner; the cache and daemon controls have no effect
on delegated runs. Use `--option=value` for a Flutter value that looks like a
Flux control. Dependency installation stays off even if `--pub` is supplied.
Flutter's output and exit status pass through unchanged. Press Ctrl+C to cancel.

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

### Reproducing the benchmarks

For the app results above, build Flux with `cargo build --locked --release`
and use disposable copies of the stated `garage-app` revision. Use the same
populated `PUB_CACHE` for both tools and keep the original `pubspec.lock`.
Warm each command before collecting samples. Prepare the test copy with
`flutter pub get` in the app root and in `widgetbook/`, then pass
`test/ui/features/dashboard/widgets/` to both test commands.

For a self-contained comparison, run the separate [dependency fixture](tests/benchmark.rs)
and [test-runner fixtures](tests/test_benchmark.rs) with Flutter on `PATH` and
access to pub.dev:

```sh
cargo test --locked --release --test benchmark --test test_benchmark -- --ignored --nocapture
```

Set `FLUX_BENCHMARK_RUNS=20` for more fixture samples. The
[asciinema replay](assets/benchmark.cast) shows the saved `garage-app`
measurements from the tables above.

## Limitations

- Pub workspaces (`workspace:` pubspecs) aren't supported.
- Flux doesn't publish packages.
- `flux outdated` only reports direct hosted dependencies.

## License

MIT — see [LICENSE](LICENSE).
