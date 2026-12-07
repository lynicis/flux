# Contributing to flux

Thanks for your interest. flux is a Rust implementation of a Flutter/Dart package
manager and script runner; it talks to pub.dev directly rather than shelling out
to `flutter pub`.

## Getting started

Requirements:

- Rust 1.92 or newer (edition 2024).
- A Flutter SDK for exercising dependency resolution against real apps
  (`FLUTTER_ROOT` or `flutter` on `PATH`).

```sh
git clone https://github.com/lynicis/flux
cd flux
cargo build
cargo test --all-targets --locked
```

## Before you open a pull request

Run the same checks as CI:

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets --locked
```

- Keep changes focused; avoid unrelated reformatting or renames.
- Add or update tests for behaviour changes. Prefer unit tests in the module and
  command helpers over network-dependent tests.
- Match existing patterns for error handling (`anyhow`), logging, and command
  structure rather than introducing new ones.
- Never weaken a check or test to make it pass.

## Design constraints

- No `flutter pub` or `dart pub` subprocess for dependency work; implement
  behaviour against the pub.dev API and the pub cache format.
- Keep `pubspec.lock` and `.dart_tool/package_config.json` byte-compatible with
  pub where practical.
- Downloads must be verified against pub.dev's SHA-256 before extraction.
- Configuration and lockfile writes must stay atomic.

## Commit messages

Use [Conventional Commits](https://www.conventionalcommits.org/), matching the
existing history, e.g.:

```text
fix(resolver): reject prerelease bounds above the constraint
feat(commands): add flux outdated --json
docs(readme): document offline mode
```

## Reporting bugs and requesting features

Open an issue at <https://github.com/lynicis/flux/issues>. Include the flux
version (`flux --version`), platform, and a minimal reproduction.

For security issues, follow [SECURITY.md](SECURITY.md) instead — do not open a
public issue.

## Code of conduct

Participation is governed by [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
