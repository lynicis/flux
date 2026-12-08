<p align="center">
  <img src="assets/logo.png" width="240" alt="flux logo: an orange crab in a mechanic apron running a package conveyor belt">
</p>

A Flutter/Dart package manager and script runner in a single Rust binary.

flux talks to pub.dev directly (no `flutter pub` subprocess), writes a
pub-compatible `pubspec.lock` and `.dart_tool/package_config.json`, and runs
named scripts from `flux.yaml`.

> **Status: early.** Version 0.1.2, pre-1.0, expect breaking changes between
> releases. The dependency path is exercised against real Flutter apps; the
> corners listed under [Limitations](#limitations) are not implemented yet.

**Use `flutter pub` instead if** you need workspaces (`workspace:` pubspecs) or
`publish`. flux supports neither yet.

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

## Commands

```text
flux init [--name NAME]            create flux.yaml with default scripts
flux get [--offline] [--dry-run]   resolve and install dependencies
flux add <pkg[@constraint]>... [--dev] [--dry-run]
flux remove <pkg>... [--dry-run]
flux upgrade [pkg]... [--dry-run]  re-resolve, ignoring locked versions
flux outdated [--json]
flux deps [--dev] [--json]
flux search <query> [--limit N] [--json]
flux info <package> [--json]
flux run [--list] <script> [args...]
```

Global options: `-C/--directory <PATH>`, `-v/--verbose`.

`get` keeps versions already in `pubspec.lock` when they still satisfy the
constraints; `upgrade` unlocks all dependencies, or only the named ones.
`--dry-run` resolves and prints changes without writing or downloading anything.

## Scripts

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
