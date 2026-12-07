# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0] - Unreleased

Initial pre-release. Expect breaking changes before 1.0.

### Added

- `flux init`, `get`, `add`, `remove`, `upgrade`, `outdated`, `deps`, `search`,
  `info`, and `run` commands, with `-C/--directory` and `-v/--verbose` global
  options.
- PubGrub dependency resolution against pub.dev, honouring pub's SDK and Flutter
  upper-bound rules.
- Pub-compatible `pubspec.lock` and `.dart_tool/package_config.json` output.
- Dependency sources: hosted (including custom `hosted:` URLs), `path:`, `git:`,
  SDK packages, and `dependency_overrides`.
- Verified archive downloads (pub.dev SHA-256) extracted into the shared
  `$PUB_CACHE`.
- `flux get --offline` rebuilds the package config from an existing lockfile
  using only cached packages.
- `--dry-run` for `get`, `add`, `remove`, and `upgrade`.
- Named scripts from `flux.yaml`, run via `sh -c` with `FLUX_ROOT`,
  `FLUX_SCRIPT`, declared `env`, and positional arguments.
- Homebrew, Scoop, and Chocolatey packaging templates and a Debian package.

### Security

- Package names and git subdirectories are validated, YAML output is quoted, and
  lockfile/config writes are atomic.
