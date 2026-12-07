# flux — Flutter package & script manager (design)

## Intent

`flux` is a Rust CLI for a single Flutter/Dart project that (a) manages pub
dependencies natively, without shelling out to `flutter pub`, and (b) runs named
project scripts. It must be a drop-in enough replacement that the normal Flutter
toolchain (`flutter run`, `flutter test`, `dart analyze`) works against what flux
writes.

## Goals

- `flux get` resolves the dependency graph, downloads hosted archives, and writes
  a pub-compatible `pubspec.lock` and `.dart_tool/package_config.json`.
- `flux add`, `flux remove`, `flux upgrade`, `flux outdated`, `flux deps` manage
  `pubspec.yaml` + lockfile.
- `flux search` / `flux info` query pub.dev.
- `flux run <script>` runs scripts declared in `flux.yaml`; `flux init` creates it.
- Real version solver: caret/range/exact constraints, transitive resolution,
  dev dependencies, `dependency_overrides`, SDK constraints.
- Sources: hosted pub.dev (default and custom hosted URL), `path`, `sdk`
  (`flutter`), and `git`.
- Uses the standard pub cache (`$PUB_CACHE` or `~/.pub-cache`), so caches are
  shared with the Dart SDK tooling and checksums match pub's.

## Non-goals

- Flutter SDK version management (fvm-like).
- Monorepo/workspace tooling (`workspace:`, `resolution: workspace`, melos-like
  bootstrap). Clear error if the root pubspec uses workspaces.
- Publishing to pub.dev (`flux publish`).
- Perfect PubGrub error diagnostics. The solver reports the failing constraints
  and candidate counts; message quality is best-effort.

## Anti-goals

- Shelling out to `flutter pub` / `dart pub` to do package work (scripts may
  invoke any command, including `flutter`).
- Writing to the pub cache in a layout pub cannot read back.

## Approaches considered

1. **Thin wrapper over `flutter pub`** — reliable, but explicitly rejected; the
   request was a native implementation.
2. **Native client with a naive backtracking solver** — simple, but it explodes
   exponentially on real graphs (`test` did not resolve in five minutes).
   Rejected after measurement.
3. **Native client using the `pubgrub` crate** — the conflict-driven algorithm
   pub itself uses, with strong explanations and fast resolution on real app
   graphs. Chosen; our `Version`/constraints convert to `Ranges<Version>`.

## Design

### CLI surface

```
flux init [--name NAME]
flux get [--offline] [--dry-run]
flux add <pkg[@constraint]>... [--dev] [--dry-run]
flux remove <pkg>... [--dry-run]
flux upgrade [pkg]... [--dry-run]
flux outdated
flux deps [--dev]
flux search <query>
flux info <pkg>
flux run [--list] <script> [args...]
```

Global: `-C/--directory`, `-v/--verbose`, `--json` where meaningful
(`search`, `info`, `outdated`, `deps`).

### Modules

| File | Responsibility |
|---|---|
| `main.rs` | clap parsing + dispatch |
| `version.rs` | `Version`, `VersionConstraint` (caret, ranges, exact, `any`), ordering, intersection, matching |
| `pubspec.rs` | parse `pubspec.yaml` into a model; line-preserving add/remove of dependency entries |
| `sources.rs` | dependency source enum (hosted/path/sdk/git) |
| `pubdev.rs` | HTTP client: package metadata, version lists, search |
| `resolver.rs` | PubGrub resolution, SDK filtering, overrides |
| `sdk.rs` | locate Flutter/Dart SDK; enumerate SDK packages |
| `cache.rs` | pub cache paths, download+sha256 verify+extract, git checkouts |
| `lockfile.rs` | read/write `pubspec.lock` in pub's exact YAML shape |
| `package_config.rs` | write `.dart_tool/package_config.json` (configVersion 2) |
| `scripts.rs` | `flux.yaml` config + process execution |
| `commands.rs` | command implementations |

### Resolution semantics

- Root `dependencies` + `dev_dependencies` are direct constraints; transitive
  `dev_dependencies` are ignored (pub semantics).
- Each package's candidate list comes from pub.dev, filtered by:
  - all accumulated constraints;
  - the candidate's `environment.sdk` containing the local Dart version;
  - for candidates with `environment.flutter`, containing the local Flutter
    version.
- Packages are selected most-constrained-first (fewest viable candidates) to
  keep backtracking small; candidate order is: locked version first (unless
  upgrading), then descending version.
- `dependency_overrides` from the root replace both the constraint and the
  source for that package.
- `pub get` preserves valid locked versions; `pub upgrade` ignores the lock.

### Materialization

- Hosted archive downloaded from `archive_url`, SHA-256 checked against
  `archive_sha256`, extracted to `$PUB_CACHE/hosted/pub.dev/<name>-<ver>/`, and
  the hash stored at `$PUB_CACHE/hosted-hashes/pub.dev/<name>-<ver>.sha256`.
- Existing cache directories are reused when present.
- `pubspec.lock` is emitted in pub's format (`packages`, `sdks`), with
  `dependency: direct main|direct dev|transitive`.
- `.dart_tool/package_config.json` includes every resolved package plus the
  Flutter SDK packages used by the graph, sorted by name. Paths are file URLs.

### Scripts

`flux.yaml`:

```yaml
scripts:
  test: flutter test
  analyze:
    run: dart analyze
    description: Static analysis
    env: {CI: "1"}
```

`flux run <name> [args...]` executes through `sh -c` with positional args at
`$@`, in the project root, inheriting stdio and environment; `FLUX_ROOT` is set.

### Failure behavior

- Network, checksum, YAML, and solver failures exit 1 with an actionable message.
- `--dry-run` never writes pubspec/lock/config and never extracts archives.
- Never partially rewrite `pubspec.yaml`: it is edited only after resolution
  succeeds.

## Verification

- Unit tests: version parsing/ordering/intersection, constraint matching,
  pubspec parsing and editing, lockfile round-trip, package_config shape, script
  config parsing.
- End-to-end: `flux get` on a freshly created Flutter app, then compare the
  resolved version set with `flutter pub get`, and run `flutter analyze --no-pub`
  against flux's outputs. `flux add`/`remove` round-trip on a real package.
- Script runner e2e in a temp project.
