# 10: Verify a reproducible positive stock hook-data reference

Type: research

Status: resolved

Blocked by: 05

Inputs: [Verify stock hook-data support on the pinned SDKs](01-verify-stock-hook-data.md#answer) and [Decide what counts as stock hook-data parity](05-decide-stock-hook-data.md#answer).

## Question

Which exact, unmodified Flutter SDK can run the public hook-data example successfully through **stock** `flutter test --no-pub`, and what configuration does it actually require? Identify a reproducible build for Linux, macOS and Windows, or report the precise access or capability gap. Do not replace a stable pin.

- Start with official release metadata, exact framework source and the SDK's effective channel. Record version, framework and engine revisions, Dart version, archive provenance and integrity per host. Separate support enabled by default from a documented opt-in available on that build. A branch name, edited channel file or forced direct result is not evidence.
- Use only authorized SDKs and public fixtures. Ask before downloading or provisioning another SDK, dispatching hosted work or transferring receipts. A source-only candidate is unverified; name the missing step instead of treating it as a pass.
- On an authorized native host, retain a clean stock run: config, command, resolved packages, real hook input and output, exact file content, manifest variant, successful case and completed JSON reference. If an opt-in is needed, capture the default behavior separately. Compare a separate clean copy on Flux and record the route, including any fallback. Distinguish a stock success from a successful pair.
- Keep receipts local. Write the report in English and present the observed hosts and unverified cells in Turkish in chat. This is SDK selection evidence, not acceptance of an opt-in or release qualification.

## Answer

Closed as out of scope under [Decide what counts as stock hook-data parity](05-decide-stock-hook-data.md#answer). The user withdrew the requirement for a separate positive SDK. This closure is not a successful stock run. Positive assertions belong in the stable comparison when the pinned SDK supports data assets.
