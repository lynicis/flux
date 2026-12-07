# Security Policy

## Supported versions

flux is pre-1.0. Only the latest release receives security fixes.

| Version | Supported |
| ------- | --------- |
| 0.1.x   | ✅        |
| < 0.1   | ❌        |

## Reporting a vulnerability

**Do not open a public issue for a security problem.**

Report it privately through GitHub's private vulnerability reporting:
<https://github.com/lynicis/flux/security/advisories/new>

Alternatively, email the maintainer at **lynicis@protonmail.com**.

Please include:

- The affected version or commit.
- A description of the issue and its impact.
- Steps to reproduce, and any proof-of-concept.
- Any known mitigations.

You can expect an initial acknowledgement within 7 days. Confirmed issues will be
fixed in a patch release, and you will be credited in the advisory unless you ask
otherwise.

## Scope

Security-relevant areas of flux include, but are not limited to:

- Archive download and extraction (SHA-256 verification, path traversal).
- Package name, constraint, and git dependency validation.
- Parsing of untrusted `pubspec.yaml`, `flux.yaml`, pub.dev metadata, and
  lockfiles.
- Atomic and safe writes to `pubspec.lock` and `.dart_tool/package_config.json`.
- Script execution and environment handling in `flux run`.

Vulnerabilities in Flutter, Dart, pub.dev, or third-party crates should be
reported to their respective maintainers.
