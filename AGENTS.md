# Repository Guidelines

## Project Overview

flux is a single Rust CLI for Flutter/Dart dependency management and project scripts. It uses the pub API and the shared pub cache directly; do not delegate dependency work to `flutter pub` or `dart pub`. Workspace pubspecs and publishing are out of scope today.

## Architecture & Data Flow

- `src/main.rs` parses CLI flags and dispatches to `src/commands/`. `Project` in `src/commands/mod.rs` holds the project root, parsed and raw pubspec, SDK, cache, registry client, and optional lockfile. `install.rs` owns dependency changes; `inspect.rs` owns reporting and registry queries.
- `src/pubspec.rs` parses manifests and `src/version.rs` handles pub constraints. `src/resolver.rs` runs PubGrub against a `Provider`; `src/provider.rs` connects it to registry metadata (`src/pubdev.rs`), package storage (`src/cache.rs`), and local sources. Installation materializes missing packages, then writes `pubspec.lock` and `.dart_tool/` outputs through `src/lockfile.rs` and `src/package_config.rs`.
- `get` checks the warm cache (`src/warm.rs`) and compatible lockfile before solving. `--offline` needs a valid lock and cached packages; `upgrade` unlocks selected packages (or all) without downgrading same-registry hosted packages. Preserve these distinct paths when changing resolution.
- `src/scripts.rs` is separate from dependency resolution. It looks up `flux.yaml` before `pubspec.yaml`’s `flux:` section and runs in the directory that supplied the config, with `sh -c` on Unix or `cmd /C` on Windows. Preserve argument forwarding and the child exit status.

## Key Directories

- `src/commands/` — command orchestration; keep solver rules and file formats in their domain modules under `src/`.
- `tests/` — CLI integration and opt-in benchmark; `tests/fixtures/benchmark/` holds the benchmark pubspec and lockfile.
- `.github/` and `packaging/` — CI, release automation, and distribution templates. `skills/flux-cli/` documents using the CLI, not developing it.

## Development Commands

```sh
cargo build --locked
cargo run --locked -- --help
cargo run --locked -- -C /path/to/app get --dry-run
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets --locked
```

`--dry-run` skips project writes and hosted archive installation; resolution can still contact registries and touch caches. Use a disposable app and cache for smoke tests.

## Code Conventions & Common Patterns

- Use rustfmt, `snake_case` Rust names, and descriptive behavior-based test names. Keep changes focused; preserve comments and unrelated YAML when editing manifests.
- Return `anyhow::Result`, add `.context(...)` at I/O boundaries, and use `bail!` for actionable failures. Keep exit handling in `main` and verbose diagnostics on stderr.
- Keep I/O synchronous. Use the existing bounded thread helpers for concurrent work and inject test doubles through `Provider`, not global state.
- Plan before applying changes. Preserve pub-compatible output, reuse atomic writes, verify supplied archive hashes before moving staged packages into the shared cache, and avoid rewriting unchanged package config. The warm cache is derived state, not a source of truth.

## Important Files

- `Cargo.toml`, `Cargo.lock`, `.cargo/config.toml` — targets, minimum Rust version, dependency pins, and vendor override.
- `CONTRIBUTING.md` — local checks and design constraints; `README.md` — public CLI behavior. Check the implementation when they differ.
- `.github/workflows/ci.yml` — actual check matrix; `.github/workflows/release.yml` and `deny.toml` — release automation and dependency policy.

## Runtime/Tooling Preferences

- Use Cargo and Rust 1.92+ (edition 2024). No Node or Bun is needed. Cargo uses checked-in `vendor/` via `.cargo/config.toml`; CI also exercises an offline release build.
- Real dependency runs need an SDK: `src/sdk.rs` checks `FLUTTER_ROOT`, then `flutter` on `PATH`, then standalone `dart` for Dart-only projects. `git` dependencies need `git`. Use `PUB_CACHE` and `XDG_CACHE_HOME` to isolate caches.

## Testing & QA

- Add inline `#[cfg(test)]` regressions for behavior changes. Prefer `FakeProvider`, temporary directories, and loopback HTTP over live pub.dev. Run `cargo test --locked resolver::tests` or `cargo test --locked --test upgrade` for focused checks.
- Follow `tests/upgrade.rs` for end-to-end coverage: run Cargo’s built `flux` with a fake SDK and isolated caches; keep loopback requests out of proxies. CI tests Linux, macOS, and Windows and has no configured coverage threshold.
- The advisory benchmark needs `flutter` on `PATH` and pub.dev access: `cargo test --release --test benchmark -- --ignored --nocapture`. It is skipped by the normal test run.

## Agent skills

### Issue tracker

Local markdown files under `.scratch/<feature>/`. See `docs/agents/issue-tracker.md`.

### Triage labels

Default canonical labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context layout (`GLOSSARY.md` and `docs/adr/` at the repo root). See `docs/agents/domain.md`.
