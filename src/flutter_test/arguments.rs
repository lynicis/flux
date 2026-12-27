use anyhow::{Result, bail};
use std::ffi::OsStr;

/// A bare value-taking option consumes the next token, even if it is `--`.
pub fn flutter_option_takes_value(arg: &OsStr) -> bool {
    // Copied from the option arities in flutter_tools' test command and command runner.
    matches!(
        arg.as_encoded_bytes(),
        b"--name"
            | b"--plain-name"
            | b"--tags"
            | b"--exclude-tags"
            | b"--preset"
            | b"--coverage-path"
            | b"--coverage-package"
            | b"--concurrency"
            | b"--platform"
            | b"--test-randomize-ordering-seed"
            | b"--total-shards"
            | b"--shard-index"
            | b"--reporter"
            | b"--file-reporter"
            | b"--timeout"
            | b"--frontend-server-starter-path"
            | b"--enable-experiment"
            | b"--dart-define"
            | b"--dart-define-from-file"
            | b"--device-user"
            | b"--flavor"
            | b"--dds-port"
            | b"--wrap-column"
            | b"--device-id"
            | b"--packages"
            | b"--local-engine-src-path"
            | b"--local-engine"
            | b"--local-engine-host"
            | b"--local-web-sdk"
            | b"--debug-logs-dir"
            | b"-n"
            | b"-t"
            | b"-x"
            | b"-P"
            | b"-j"
            | b"-r"
            | b"-d"
    )
}

pub(super) fn protect_project_graph<'a>(args: impl Iterator<Item = &'a OsStr>) -> Result<()> {
    let (mut option, mut value) = (true, false);
    for arg in args {
        let at_option = option;
        (option, value) = (value, false);
        if !at_option {
            if !option {
                break;
            }
            continue;
        }
        if arg == "--" {
            continue;
        }
        let bytes = arg.as_encoded_bytes();
        let name = bytes.split(|&byte| byte == b'=').next().unwrap_or(bytes);
        match name {
            b"--pub" => {
                bail!("--pub conflicts with flutter test --no-pub. Run `flux get` before testing.")
            }
            b"--packages" => {
                bail!(
                    "--packages cannot override the project's .dart_tool/package_config.json during flux test."
                )
            }
            _ => {}
        }
        if flutter_option_takes_value(arg) {
            value = true;
        } else {
            option = true;
            // A newer SDK may assign an unknown option a separate value. Check both
            // interpretations without rejecting the unknown option itself.
            value = might_take_unknown_value(bytes);
        }
    }
    Ok(())
}

fn might_take_unknown_value(arg: &[u8]) -> bool {
    if let [b'-', short] = arg {
        return short.is_ascii_alphanumeric() && !matches!(short, b'h' | b'v');
    }
    let Some(name) = arg.strip_prefix(b"--") else {
        return false;
    };
    if !name
        .iter()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return false;
    }
    !matches!(
        name.strip_prefix(b"no-").unwrap_or(name),
        b"help"
            | b"pub"
            | b"verbose"
            | b"prefixed-errors"
            | b"quiet"
            | b"wrap"
            | b"version"
            | b"machine"
            | b"color"
            | b"version-check"
            | b"enable-analytics"
            | b"disable-analytics"
            | b"suppress-analytics"
            | b"print-dtd"
            | b"show-test-device"
            | b"show-web-server-device"
            | b"ci"
            | b"track-widget-creation"
            | b"enable-impeller"
            | b"enable-flutter-gpu"
            | b"enable-hcpp"
            | b"deprecated-js-interop"
            | b"experimental-faster-testing"
            | b"start-paused"
            | b"fail-fast"
            | b"run-skipped"
            | b"disable-service-auth-codes"
            | b"disable-service-origin-check"
            | b"coverage"
            | b"merge-coverage"
            | b"branch-coverage"
            | b"ipv6"
            | b"update-goldens"
            | b"test-assets"
            | b"enable-vmservice"
            | b"ignore-timeouts"
            | b"wasm"
            | b"cross-origin-isolation"
            | b"uninstall"
            | b"dds"
            | b"disable-dds"
            | b"fatal-warnings"
    )
}
