# flux CLI Command Reference

## flux init

Create a `flux.yaml` with default scripts (`get`, `test`, `analyze`, `build`).

| Arg | Type | Required | Description |
|-----|------|----------|-------------|
| `--name <NAME>` | String | No | Name to record in flux.yaml. Defaults to directory basename. |

Fails if `flux.yaml` already exists.

## flux get

Resolve dependencies and install them into the pub cache. Drop-in replacement for `flutter pub get`.

| Arg | Type | Description |
|-----|------|-------------|
| `--offline` | flag | Use only cached packages. No network. |
| `--dry-run` | flag | Resolve without writing files or downloading. |
| `--dart-version <VERSION>` | version | Resolve for an explicit target Dart version without detecting an installed SDK. Pure-Dart projects only. |

Use the exact Dart version the project targets. This flag does not install an SDK, enable Flutter dependencies, or change which Dart syntax `flux test` supports.

Resolution order:
1. Warm cache hit (keyed by pubspec+lock bytes, SDK versions, flux version) → writes `.dart_tool/package_config.json` only.
2. Lock fast path (existing lock satisfies pubspec) → hydrates from cache, downloads only missing archives.
3. Full PubGrub resolution against pub.dev.

Writes: `pubspec.lock`, `.dart_tool/package_config.json`, `.dart_tool/package_graph.json`, `.dart_tool/version`.

## flux add

Add dependencies to `pubspec.yaml`.

| Arg | Type | Required | Description |
|-----|------|----------|-------------|
| `<packages>...` | String(s) | Yes | `name`, `name@constraint`, or `name:constraint` |
| `--dev` | flag | No | Add to `dev_dependencies` |
| `--dry-run` | flag | No | Resolve without writing |

Without a constraint, fetches the latest version from pub.dev and uses `^<latest>`. Removes the package from the opposite section (main/dev) if present. Then resolves and applies.

## flux remove

Remove direct dependencies from `pubspec.yaml`.

| Arg | Type | Required | Description |
|-----|------|----------|-------------|
| `<packages>...` | String(s) | Yes | Package names to remove |
| `--dry-run` | flag | No | Resolve without writing |

Removes from both `dependencies` and `dev_dependencies`. Fails if the package is not a direct dependency. Re-resolves after removal.

## flux upgrade

Resolve compatible upgrades without downgrading locked hosted packages.

| Arg | Type | Required | Description |
|-----|------|----------|-------------|
| `[packages]...` | String(s) | No | If empty, unlocks all. Otherwise prefers keeping existing versions for other packages. |
| `--dry-run` | flag | No | Resolve without writing |

Clears version preferences and Git ref pins for the named packages (or all).
For packages from the same registry, locked versions are still treated as
minimums. Use `flux get` if a manifest or SDK change requires a downgrade.

## flux outdated

Show direct dependencies with newer available versions.

| Arg | Type | Description |
|-----|------|-------------|
| `--json` | flag | Output as JSON array |

Output columns: Package, Current, Upgradable, Latest.
- "Upgradable" = best version satisfying current constraint and SDK.
- "Latest" = newest non-retracted, non-prerelease version.

JSON format: `[{name, current, upgradable, latest}]`

## flux deps

Print the resolved dependency tree from `pubspec.lock`.

| Arg | Type | Description |
|-----|------|-------------|
| `--dev` | flag | Include dev dependencies |
| `--json` | flag | Output as JSON tree |

Text format uses indentation with `(circular)` and `(not installed)` annotations.

JSON format uses nested `dependencies` objects with `version` and `circular` fields.

## flux search

Search pub.dev for packages.

| Arg | Type | Required | Description |
|-----|------|----------|-------------|
| `<query>...` | String(s) | Yes | Search terms (joined with spaces) |
| `--limit <N>` | usize | No | Max results (default: 10) |
| `--json` | flag | No | Output as JSON array |

Text format: `name version -- description`
JSON format: `[{name, version, description}]`

## flux info

Show information about a package.

| Arg | Type | Required | Description |
|-----|------|----------|-------------|
| `<package>` | String | Yes | Package name |
| `--json` | flag | No | Output as JSON object |

Shows: name, latest version, description, homepage, repository, Dart SDK constraint, Flutter SDK constraint, and up to 10 recent versions. JSON includes all versions.

JSON format: `{name, latest, description, homepage, repository, versions[], environment{sdk, flutter}}`

## flux test

Run project tests. Pass `flux test [FILE]` to select one Dart test file; relative paths start at the project root (`pubspec.yaml`), including when `-C` points to a subdirectory. `flux run test` instead runs the configured shell script.

- **Flutter:** If the manifest, local dependencies, or lockfile indicate a Flutter project, Flux uses `FLUTTER_ROOT` or `flutter` on `PATH` to run `flutter test --no-pub` from the project root. Run `flux get` first if dependencies are not ready. Flutter discovers tests when `FILE` is omitted; Flux passes through Flutter's output and exit status.
- **Pure Dart:** Flux discovers `test/**/*_test.dart` recursively in sorted order without following symlinked directories, or runs the selected `.dart` file. It requires a version 2 `.dart_tool/package_config.json` and the imported source files at their configured paths. The test command itself needs no SDK, does not fetch packages, and does not write project files.

For an unprepared pure-Dart project on a machine without an SDK, substitute the project's target version and run:

```sh
flux get --dart-version 3.11.0
flux test test/calculator_test.dart
```

The standalone runner supports a small, synchronous Dart subset and the testing APIs `test`, `group`, `setUp`, `expect`, `equals`, `isTrue`, and `isFalse`. It does not execute `package:test`'s Dart source and is not a general Dart runtime. Unsupported syntax or options (including async tests, classes, and `dart_test.yaml`) fail rather than being skipped. Failed tests, unsupported suites, and no tests produce a nonzero exit status.

## flux run

Run a script from `flux.yaml` (or `pubspec.yaml` under `flux:` key).

| Arg | Type | Required | Description |
|-----|------|----------|-------------|
| `--list` | flag | No | List available scripts |
| `[script]` | String | No | Script name (required unless `--list`) |
| `[args]...` | String(s) | No | Trailing arguments passed to the script |

Scripts run via `sh -c` (Unix) or `cmd /C` (Windows) in the project root.

Environment variables set automatically:
- `FLUX_ROOT` — project root directory
- `FLUX_SCRIPT` — script name being run
- Any `env:` declared in the script definition

If the command does not reference `$@`, `$1`...`$9`, arguments are appended automatically.

## flux clean

Remove build artifacts and generated files.

| Arg | Type | Description |
|-----|------|-------------|
| `--all` | flag | Also remove `pubspec.lock` |

Removes: `build/`, `.dart_tool/`, `.flutter-plugins`, `.flutter-plugins-dependencies`, `.packages`.

Reports items removed and space freed.

## Output Conventions

State-modifying commands (`get`, `add`, `remove`, `upgrade`) print change diffs:
- `+ name version` — added
- `> name version (was old_version)` — changed
- `- name version` — removed
- `Got dependencies!` — success
- `Dry run: no files were changed.` — with `--dry-run`

Verbose mode (`-v`) prints diagnostics to stderr: flux version, project path/name/version, Dart/Flutter versions, pub cache path.
