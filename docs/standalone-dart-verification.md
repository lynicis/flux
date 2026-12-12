# SDK-free Dart test verification

Flux ran the complete, unchanged suite from the published [`is_even` 1.0.1](https://pub.dev/packages/is_even/versions/1.0.1) archive. `flux get --dart-version 2.19.6` resolved its original manifest, including `is_odd` 1.0.1 and `test` 1.24.3. Only dependency installation needed network access. The runner interpreted the package and `is_odd` sources in Rust; it did not execute `package:test`'s Dart implementation, invoke a Dart runtime, or precompile any Dart code.

New behavior: typed mutable `late` locals without initializers, type-checked assignment, and closures that share captured bindings rather than copies. Nested `group` names prefix test names. `setUp` runs before every test, from outer scope to inner scope and in registration order within a scope. `isTrue` and `isFalse` match only their respective Boolean values.

| Run | Tests executed | Result |
| --- | ---: | --- |
| Unchanged release | 2 | Both passed; exit 0 |
| Only `isEven` changed to return `true` | 2 | `Unit tests isEven() returns false for odd number` failed at `test/is_even_test.dart:19` (`expected false, got true`); the even-number test passed; exit 1 |
| Unsupported class added to the otherwise unchanged application | 0 | `lib/src/is_even.dart:5` reported unsupported Dart; exit 1 |

## Reproduce from the Flux repository root

Requires Docker and `curl`. The temporary directory holds the Linux Flux binary, upstream sources, isolated package caches, and test logs.

```sh
set -eu
proof=$(cd "$(mktemp -d)" && pwd -P)
curl -fsSL https://pub.dev/api/archives/is_even-1.0.1.tar.gz -o "$proof/upstream.tar.gz"

docker run --rm --network none -v "$PWD:/src:ro" -v "$proof:/proof" -w /src \
  rust:1.92-bookworm cargo build --locked --offline --target-dir /proof/target

docker run --rm -v "$proof:/proof" \
  -e PUB_CACHE=/proof/pub-cache -e XDG_CACHE_HOME=/proof/flux-cache \
  ubuntu:24.04 sh -euc '
    cd /proof
    echo "d5d9eaeda053fd46daa07bff24459d5b091e52d12c7eaa923d5f4d58e17098f0  upstream.tar.gz" | sha256sum -c -
    mkdir project
    tar -xf upstream.tar.gz -C project
    target/debug/flux -C project get --dart-version 2.19.6
  '

docker run --rm -i --network none -v "$proof:/proof" ubuntu:24.04 sh -eu <<'EOF'
for executable in dart dartaotruntime flutter; do
  if command -v "$executable"; then exit 1; fi
done
test "$(ls /sys/class/net)" = lo
cd /proof
flux=target/debug/flux
suite=project/test/is_even_test.dart
app=project/lib/src/is_even.dart
tar -xOf upstream.tar.gz test/is_even_test.dart | cmp - "$suite"
"$flux" -C project test > green.log 2>&1
cat green.log
test "$(grep -c '^\[PASS\]' green.log)" -eq 2

cp "$app" original.dart
trap 'cp original.dart "$app"' EXIT
sed 's/=> !isOdd(n);/=> true;/' original.dart > "$app"
status=0
"$flux" -C project test > mutant.log 2>&1 || status=$?
cat mutant.log
test "$status" -eq 1
grep -qF '[PASS] Unit tests isEven() returns true for even number' mutant.log
grep -qF '[FAIL] Unit tests isEven() returns false for odd number' mutant.log
tar -xOf upstream.tar.gz test/is_even_test.dart | cmp - "$suite"

cp original.dart "$app"
printf '\nclass Unsupported {}\n' >> "$app"
status=0
"$flux" -C project test > unsupported.log 2>&1 || status=$?
cat unsupported.log
test "$status" -eq 1
grep -qE '/lib/src/is_even.dart:[0-9]+:.*unsupported' unsupported.log
if grep -qE '^\[(PASS|FAIL)\]' unsupported.log; then exit 1; fi

mkdir script-project
printf 'name: shell_dispatch\n' > script-project/pubspec.yaml
printf 'scripts:\n  test: "echo script-dispatch; exit 17"\n' > script-project/flux.yaml
status=0
"$flux" -C script-project run test || status=$?
test "$status" -eq 17
EOF
```

The [supported subset](../README.md#standalone-dart-tests) remains small and synchronous. This does not cover the Dart analyzer's full static checks or general `package:test` compatibility. In particular, classes, collections, async code, other hooks and matchers, and Flutter widget tests are out of scope. `flux run test` still dispatches the configured shell script and propagates its exit status.
