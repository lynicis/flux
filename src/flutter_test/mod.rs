//! Coordinates one admitted Flutter test invocation.

mod cancellation;
pub(crate) mod lifecycle;

use crate::{package_config, scripts, sdk};
use anyhow::{Context, Result};
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

pub(crate) fn run(root: &Path, args: &[OsString], verbose: bool) -> Result<()> {
    let _guard = lifecycle::project_guard(root, false)?;
    let cancellation = cancellation::Cancellation::install().context("handling Ctrl+C")?;
    let _packages = package_config::test_package_roots(root).map_err(|_| {
        anyhow::anyhow!("Package graph is outdated. Run `flux get` before testing.")
    })?;

    let flutter = sdk::find_flutter_executable()
        .context("could not find Flutter; set FLUTTER_ROOT or add flutter to PATH")?;
    let mut command =
        Command::new(std::path::absolute(&flutter).context("resolving Flutter launcher")?);
    command.current_dir(root).args(["test", "--no-pub"]);
    let mut forced = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--") => {
                command.arg(arg).args(args);
                break;
            }
            Some("--flutter") => forced = true,
            Some("--no-cache" | "--no-daemon") => {}
            Some("--pub") => {
                // Flutter takes the last flag; preserve the argument without letting it run pub.
                command.arg(arg).arg("--no-pub");
            }
            _ => {
                command.arg(arg);
            }
        }
    }
    if verbose {
        let reason = if forced {
            "--flutter requested"
        } else {
            "direct execution is not enabled"
        };
        eprintln!("flux: using flutter test --no-pub ({reason})");
    }
    let status = cancellation.run(&mut command, &flutter)?;
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;

        if let Some(signal) = status.signal() {
            return Err(scripts::ScriptExit(128 + signal).into());
        }
    }
    scripts::ScriptExit::check(status)
}
