# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Added repository agent guidance, Rust best-practices references, and Flutter test-runner planning materials

### Changed
- Updated Flutter runner workflows to newer setup-python and artifact upload actions
## [0.3.0] - 2026-12-29

### Added

- `flux test` now runs eligible Flutter suites through Flux's own test runner
  with a resident compiler daemon, warm kernel cache, and verified native build
  hooks, falling back to `flutter test --no-pub` before any test executes
  whenever the project, SDK, or request is not supported. Pass `--flutter` to
  force delegation.
- Host Dart plugins are admitted on verified stable Flutter SDKs by matching
  each SDK's stock test behavior.

### Changed

- Hardware-accelerated SHA-256 for SDK probes and build-hook validation on
  supported CPUs.

### Fixed

- Windows: launch the Dart frontend and hook kernels with paths Dart accepts,
  and stop the compiler daemon from holding redirected client output open.
- Cache validation no longer treats shared-directory churn or same-tick file
  edits as publishable compiler inputs.

## [0.2.1] - 2026-12-13

### Changed

- Speed up standalone Dart test runs by reusing parsed imports across suites while keeping validation, compilation, and runtime state isolated.
- Add test-runner benchmarks and reorganize the README around installation and everyday commands.

## [0.2.0] - 2026-12-12

### Added

- `flux test [FILE]` runs Flutter suites with `flutter test --no-pub` or interprets a supported subset of pure-Dart tests without a Dart or Flutter SDK.
- `flux get --dart-version VERSION` resolves dependencies for pure-Dart projects without an installed SDK.

### Fixed

- Publish GitHub release assets before updating Homebrew, Scoop, and Chocolatey manifests that download them.

## [0.1.8] - 2026-12-11

### Fixed
- Prevented `flux upgrade` from downgrading locked hosted packages; use `flux get` when a downgrade is required
## [0.1.7] - 2026-12-10

### Fixed

- `flux get` now writes `package_graph.json` and `version` to `.dart_tool/`
  alongside `package_config.json`. Flutter 3.50.2 requires these files;
  after `flux clean` the build failed with `PathNotFoundException` for
  `package_graph.json`.

## [0.1.6] - 2026-12-10

### Added

- `flux clean` command to remove build artifacts (`.dart_tool`, `build/`, etc.).

### Changed

- Chocolatey package metadata: pinned icon to v0.1.4 and added copyright.

### Fixed

- Lint cleanups.

## [0.1.5] - 2026-12-09

### Changed

- Chocolatey package metadata: added iconUrl, summary, releaseNotes,
  packageSourceUrl, projectSourceUrl, bugTrackerUrl, and docsUrl to
  address Chocolatey review guidelines.

## [0.1.4] - 2026-12-09

### Fixed

- Debian/Ubuntu packaging now includes vendored dependencies and `.cargo/config.toml`
  in the source tarball, fixing Launchpad builds that failed with
  `failed to open file vendor/anyhow/Cargo.toml.orig`.

## [0.1.3] - 2026-12-08

### Added

- A reproducible Rust benchmark test (`tests/benchmark.rs`) comparing
  `flutter pub get` with `flux get`, and an asciinema recording in the README.

### Performance

- `flux get` records a warm-resolution cache keyed by the exact `pubspec.yaml`
  and `pubspec.lock` bytes, the SDK versions, and the pub-cache root. Repeat runs
  skip parsing every cached package pubspec.
- `.dart_tool/package_config.json` is left alone when flux already wrote an
  identical package list, so watchers no longer reload on every `get`.
- Flutter SDK package scanning is deferred until a package is actually needed.
- `info` serves package metadata from the on-disk cache and skips the request
  while pub.dev's `cache-control: max-age` is still valid. Commands that
  resolve dependencies always revalidate.

### Fixed

- Warm-cache recording snapshots root inputs before loading them, skips
  recording if they change, and verifies mutable package pubspecs still match
  the resolved dependency graph.
- Metadata caching honors `cache-control: no-cache` even with `max-age`; a 304
  response clears an obsolete freshness window, and `no-store` invalidates the
  previous cached response.
- The benchmark compares the clean flux row against the matching clean Flutter
  baseline.

## [0.1.2] - 2026-12-08

### Fixed

- Extract pub.dev archives correctly. Their headers use the POSIX `ustar\0`
  magic with a non-standard `"0 "` version, which the `tar` crate rejected, so
  the ustar `prefix` and GNU long-name extensions were ignored and paths longer
  than 100 bytes were truncated. Packages with long paths (for example
  `flutter_local_notifications`) failed to unpack with `EEXIST`. Header versions
  are now normalized before unpacking.

## [0.1.1] - 2026-12-08

### Fixed

- Chocolatey package: replace the unsupported `<license>` nuspec element with
  `<licenseUrl>` so `choco pack` succeeds.

### Performance

- `flux get` takes a lockfile fast path: a complete `pubspec.lock` that
  satisfies `pubspec.yaml` (including transitive constraints, sources, SDK
  support, and `path:` pubspecs) is hydrated from the cache without resolving
  or contacting pub.dev, and only missing archives are downloaded.
- Package metadata is fetched concurrently: the lockfile's packages are
  prefetched up front and each resolution wave prefetches its newly discovered
  hosted dependencies.
- Metadata is cached on disk (`$XDG_CACHE_HOME/flux` or the platform cache dir)
  and revalidated with `ETag` / `If-None-Match`.
- Hosted pubspecs are parsed lazily and only for selected versions, SDK
  compatibility is computed once per candidate, and archives stream through
  SHA-256 into gunzip instead of buffering in memory.
- HTTP/2 and Brotli are enabled, decompression uses the `zlib-rs` backend, and
  up to 16 requests run concurrently.
- Git dependencies resolve their ref via `git ls-remote` to reuse cached
  checkouts, shallow-clone branches and tags, and clone a monorepo once.
- Flutter SDK packages are discovered without parsing every pubspec up front,
  cached lockfile pubspecs are read in parallel, and unchanged `pubspec.lock`
  files are no longer rewritten.

## [0.1.0] - 2026-12-07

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
