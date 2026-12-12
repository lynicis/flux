---
name: flux-cli
description: Use when working in a Flutter or Dart project with flux, including resolving or inspecting dependencies, running Flutter tests or SDK-free Dart tests, running project scripts, or cleaning build artifacts.
---

# flux CLI

flux is a native Rust CLI for Flutter and Dart dependency management, tests, and scripts. It writes pub-compatible dependency files such as `pubspec.lock` and `.dart_tool/package_config.json`.

## Global Options

| Flag | Short | Description |
|------|-------|-------------|
| `--directory <PATH>` | `-C` | Operate in this directory instead of CWD |
| `--verbose` | `-v` | Print diagnostics (version, SDK, paths). Stack `-vv` for more |

## Commands at a Glance

| Command | Purpose |
|---------|---------|
| `flux get [--dart-version VERSION]` | Resolve and install dependencies; specify a target Dart version for SDK-free pure-Dart projects |
| `flux add <pkgs>` | Add dependencies to pubspec.yaml |
| `flux remove <pkgs>` | Remove dependencies from pubspec.yaml |
| `flux upgrade [pkgs]` | Upgrade to compatible versions without downgrading locked hosted packages |
| `flux outdated` | Show dependencies with newer versions available |
| `flux deps` | Print the resolved dependency tree |
| `flux search <query>` | Search pub.dev |
| `flux info <package>` | Show package details |
| `flux test [FILE]` | Run Flutter tests or supported pure-Dart tests |
| `flux run [script]` | Run a configured shell script, not the built-in test runner |
| `flux init` | Create a flux.yaml with default scripts |
| `flux clean` | Remove build artifacts |

## Key Behaviors

- **Drop-in replacement**: `flux get` = `flutter pub get`, `flux add` = `flutter pub add`, etc.
- **Lock-preserving**: `flux get` keeps locked versions when they still satisfy constraints.
- **Warm cache**: Repeat `flux get` skips resolution entirely when pubspec+lock are unchanged.
- **Atomic writes**: All file writes use temp-file-then-rename to prevent corruption.
- **Shared pub cache**: Uses `$PUB_CACHE` (default `~/.pub-cache`) — same cache as the Dart SDK.
- **JSON output**: `outdated`, `deps`, `search`, `info` all support `--json` for machine-readable output.
- **Dry runs**: `get`, `add`, `remove`, `upgrade` support `--dry-run` to resolve without writing.

## Common Patterns

```bash
# Install dependencies (replaces flutter pub get)
flux get

# Add a package (latest version, caret constraint)
flux add dio
flux add dio@^5.0.0
flux add json_serializable --dev

# Remove a package
flux remove dio

# Upgrade specific packages or all
flux upgrade dio
flux upgrade

# Check for outdated packages
flux outdated
flux outdated --json

# View dependency tree
flux deps
flux deps --dev --json

# Search and inspect packages
flux search state management --limit 20
flux info provider

# Run tests; add a project-relative file to select just that suite
flux test test/calculator_test.dart

# Run project scripts
flux run test
flux run build -- --release

# Clean build artifacts
flux clean
flux clean --all   # also removes pubspec.lock
```

## Script Configuration (flux.yaml)

Scripts are defined in `flux.yaml` (preferred) or under `flux:` in `pubspec.yaml`:

```yaml
scripts:
  test: flutter test
  analyze:
    run: dart analyze
    description: Static analysis
    env:
      CI: "1"
```

Scripts run via `sh -c` (Unix) or `cmd /C` (Windows). Environment variables `FLUX_ROOT` and `FLUX_SCRIPT` are set automatically. Use `flux init` to scaffold a default `flux.yaml`.

## Full Command Reference

For detailed flags and behavior of every command, see [references/command-reference.md](references/command-reference.md).
