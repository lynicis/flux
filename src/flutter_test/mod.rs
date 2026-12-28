//! Coordinates one admitted Flutter test invocation.

mod arguments;
mod cancellation;
mod direct;
mod evidence;
mod launch;
pub(crate) mod lifecycle;

pub use arguments::flutter_option_takes_value;
pub use evidence::CaseName;

use crate::{package_config, scripts, sdk};
use anyhow::{Context, Result};
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

pub(crate) fn compiler_daemon() -> Result<()> {
    direct::daemon::entry()
}

pub(crate) fn run(root: &Path, args: &[OsString], verbose: bool) -> Result<()> {
    // Cleanup can remove staged evidence under .dart_tool.
    let _guard = lifecycle::project_guard(root, false)?;
    let evidence = evidence::Evidence::open(verbose)?;
    let result = run_with_evidence(root, args, verbose, &evidence);
    if let Err(write_error) = evidence.write(&result) {
        if result.is_ok() {
            return Err(write_error);
        }
        eprintln!("flux: {write_error:#}");
    }
    result
}

fn run_with_evidence(
    root: &Path,
    args: &[OsString],
    verbose: bool,
    evidence: &evidence::Evidence,
) -> Result<()> {
    use evidence::Route;

    let admission = evidence.phase("admission");
    let cancellation = cancellation::Cancellation::install().context("handling Ctrl+C")?;
    let packages = package_config::test_package_roots(root).map_err(|_| {
        anyhow::anyhow!("Package graph is outdated. Run `flux get` before testing.")
    })?;

    let flutter = sdk::find_flutter_executable()
        .context("could not find Flutter; set FLUTTER_ROOT or add flutter to PATH")?;
    let flutter = std::path::absolute(&flutter).context("resolving Flutter launcher")?;
    let mut command = Command::new(&flutter);
    command
        .current_dir(root)
        .args(["test", "--no-pub"])
        .env_remove("FLUX_TEST_EVIDENCE");
    let mut forced = false;
    let mut no_cache = false;
    let mut no_daemon = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if flutter_option_takes_value(arg) {
            command.arg(arg).args(args.next());
            continue;
        }
        match arg.to_str() {
            Some("--") => {
                command.arg(arg).args(args);
                break;
            }
            Some("--flutter") => forced = true,
            Some("--no-cache") => no_cache = true,
            Some("--no-daemon") => no_daemon = true,
            _ => {
                command.arg(arg);
            }
        }
    }
    arguments::protect_project_graph(command.get_args().skip(2))?;
    let launch = Arc::new(launch::Gate::default());
    // Only explicitly opted-in developer builds include this route, regardless of optimization.
    let reason = if forced {
        drop(admission);
        "--flutter requested".into()
    } else if option_env!("FLUX_DEV_FLUTTER_RUNNER") != Some("1") {
        drop(admission);
        "direct execution is not enabled".into()
    } else {
        evidence.record(|report| report.route = Some(Route::Direct));
        let admitted = direct::admit(root, &flutter, command.get_args().skip(2), packages);
        drop(admission);
        match admitted {
            Ok(run) => {
                run.record_selection(evidence);
                #[cfg(target_os = "linux")]
                let _subreaper = cancellation::Subreaper::install()
                    .context("adopting orphaned Flutter SDK processes")?;
                let probe = {
                    let _phase = evidence.phase("probe");
                    run.probe(no_cache, verbose, evidence)
                };
                match probe {
                    Ok(()) => match run.execute(no_cache, no_daemon, verbose, &launch, evidence) {
                        Err(error) if error.is::<direct::UnsupportedBundle>() => {
                            cancellation::Cancellation::check()?;
                            format!("{error:#}")
                        }
                        result => return result,
                    },
                    Err(error) => {
                        cancellation::Cancellation::check()?;
                        format!("SDK probe did not establish compatibility: {error:#}")
                    }
                }
            }
            Err(error) if error.is::<direct::EmptySelection>() => {
                cancellation::Cancellation::check()?;
                eprintln!("{error}");
                return Err(scripts::ScriptExit(1).into());
            }
            Err(error)
                if error.is::<scripts::ScriptExit>()
                    || error.is::<direct::InvalidBundleInput>() =>
            {
                return Err(error);
            }
            Err(reason) => reason.to_string(),
        }
    };
    launch.delegate(&reason)?;
    evidence.record(|report| report.route = Some(Route::FlutterFallback));
    let _phase = evidence.phase("delegation");
    if verbose {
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
