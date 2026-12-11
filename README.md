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

`flutter pub get` vs `flux get` on the same app: 77 dependencies, Flutter
3.50.2 / Dart 3.14.2 on Apple Silicon, warm pub cache, median of 5 runs.

| Command | Median | vs `flutter pub get` |
| --- | ---: | ---: |
| `flutter pub get` | 793 ms | baseline |
| `flux get` | 4.0 ms | 198x faster |
| `flutter pub get` (no `.dart_tool`) | 794 ms | baseline |
| `flux get` (no `.dart_tool`) | 4.8 ms | 164x faster |
| `flux get --offline` | 2.7 ms | 293x faster |

![flutter pub get vs flux get](assets/benchmark.gif)

Recorded with asciinema ([`assets/benchmark.cast`](assets/benchmark.cast)).
Reproduce it with the [Rust benchmark test](tests/benchmark.rs):

```sh
cargo test --release --test benchmark -- --ignored --nocapture
```

Set `FLUX_BENCHMARK_RUNS=20` for more samples. Numbers vary with hardware, SDK,
and cache state.

The gap comes from doing less work, not from a cache trick:

- `flux` is one native binary, so there is no Dart VM start-up.
- An up-to-date `pubspec.lock` is hydrated from the local cache without
  resolving or contacting pub.dev.
- A warm-resolution cache keyed by the exact `pubspec.yaml` + `pubspec.lock`
  bytes skips re-parsing every cached package pubspec on repeat runs.
- `.dart_tool/package_config.json` is only rewritten when its package list
  changes, so file watchers stay quiet.
- SDK package discovery is lazy, and pub.dev metadata is served from disk while
  the server's `cache-control: max-age` is still valid.

## Install

| Platform | Command |
| --- | --- |
| Homebrew | `brew install lynicis/tap/flux-cli` |
| Scoop | `scoop bucket add lynicis https://github.com/lynicis/scoop-bucket && scoop install flux` |
| Chocolatey | `choco install flux-cli` |
| Ubuntu (PPA) | `sudo add-apt-repository ppa:lynicis/flux && sudo apt install flux` |
| Cargo (Rust 1.92+) | `cargo install flux-pm` |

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
flux get [--offline] [--dry-run]   resolve and install dependencies
flux add <pkg[@constraint]>... [--dev] [--dry-run]
flux remove <pkg>... [--dry-run]
flux upgrade [pkg]... [--dry-run]  upgrade to compatible versions
flux outdated [--json]
flux deps [--dev] [--json]
flux search <query> [--limit N] [--json]
flux info <package> [--json]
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
