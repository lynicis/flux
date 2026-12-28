use clap::{Parser, Subcommand};
use flux::commands;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "flux",
    version,
    about = "A native Flutter package manager and script runner",
    after_help = "Run `flux <command> --help` for command-specific options."
)]
struct Cli {
    /// Directory to operate in (defaults to the current directory)
    #[arg(short = 'C', long, global = true, value_name = "PATH")]
    directory: Option<PathBuf>,

    /// Print extra diagnostics
    #[arg(short = 'v', long, global = true, action = clap::ArgAction::Count)]
    verbose: u8,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a flux.yaml with default scripts
    Init {
        /// Name to record in flux.yaml
        #[arg(long)]
        name: Option<String>,
    },
    /// Resolve dependencies and install them into the pub cache
    Get {
        /// Use only packages already in the pub cache and the existing lockfile
        #[arg(long)]
        offline: bool,
        /// Resolve without writing any files
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Target Dart version for SDK-free dependency resolution (no Flutter packages)
        #[arg(long, value_name = "VERSION")]
        dart_version: Option<flux::version::Version>,
    },
    /// Add dependencies to pubspec.yaml
    Add {
        /// Packages to add, optionally as name@constraint (or name:constraint)
        #[arg(required = true)]
        packages: Vec<String>,
        /// Add to dev_dependencies
        #[arg(long)]
        dev: bool,
        #[arg(long = "dry-run")]
        dry_run: bool,
    },
    /// Remove direct dependencies
    Remove {
        #[arg(required = true)]
        packages: Vec<String>,
        #[arg(long = "dry-run")]
        dry_run: bool,
    },
    /// Upgrade to compatible versions without downgrading locked hosted packages
    Upgrade {
        /// Unlock only these packages (defaults to all)
        packages: Vec<String>,
        #[arg(long = "dry-run")]
        dry_run: bool,
    },
    /// Show direct dependencies with newer available versions
    Outdated {
        #[arg(long)]
        json: bool,
    },
    /// Print the resolved dependency tree
    Deps {
        /// Include dev dependencies
        #[arg(long)]
        dev: bool,
        #[arg(long)]
        json: bool,
    },
    /// Search pub.dev
    Search {
        #[arg(required = true)]
        query: Vec<String>,
        #[arg(long, default_value_t = 10)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Show information about a package
    Info {
        package: String,
        #[arg(long)]
        json: bool,
    },
    /// Run tests with Flutter or the SDK-free Dart interpreter
    #[command(
        override_usage = "flux test [FLUTTER OPTIONS] [FILE|DIRECTORY ...]",
        after_help = "Standalone Dart projects accept a single optional file."
    )]
    Test,
    /// Run a script from flux.yaml
    Run {
        /// List the available scripts
        #[arg(long)]
        list: bool,
        /// Script name
        script: Option<String>,
        /// Arguments passed to the script
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Remove build artifacts and generated files
    Clean {
        /// Also remove pubspec.lock
        #[arg(long)]
        all: bool,
    },
}

// The open Flutter option set cannot be parsed by Clap without losing unknown
// arguments or its `--` separator. Let Clap parse only the Flux globals.
fn test_args(argv: &mut Vec<OsString>) -> Vec<OsString> {
    let mut prefix = argv.iter().enumerate().skip(1);
    let test_index = loop {
        let Some((index, arg)) = prefix.next() else {
            return Vec::new();
        };
        if arg == "test" {
            break index;
        }
        match global_arg(arg) {
            Some(true) => {
                prefix.next();
            }
            Some(false) => {}
            None => return Vec::new(),
        }
    };

    let mut tail = argv.split_off(test_index + 1).into_iter();
    let mut forwarded = Vec::new();
    while let Some(arg) = tail.next() {
        if flux::flutter_option_takes_value(&arg) {
            forwarded.push(arg);
            forwarded.extend(tail.next());
            continue;
        }
        match global_arg(&arg) {
            Some(separate_value) => {
                argv.push(arg);
                if separate_value && let Some(value) = tail.next() {
                    argv.push(value);
                }
            }
            None => {
                let end_of_options = arg == "--";
                forwarded.push(arg);
                if end_of_options {
                    forwarded.extend(tail);
                    break;
                }
            }
        }
    }
    forwarded
}

// Some(true) means the global takes its value from the following argument.
fn global_arg(arg: &OsStr) -> Option<bool> {
    let bytes = arg.as_encoded_bytes();
    match bytes {
        b"--directory" => Some(true),
        b"--verbose" => Some(false),
        _ if bytes.starts_with(b"--directory=") => Some(false),
        [b'-', first, ..] if *first == b'C' || *first == b'v' => {
            let rest = bytes[1..].iter().position(|&c| c != b'v');
            match rest.map_or(&[][..], |index| &bytes[index + 1..]) {
                [] => Some(false),
                [b'C', value @ ..] => Some(value.is_empty()),
                _ => None,
            }
        }
        _ => None,
    }
}

fn main() {
    let mut argv: Vec<_> = std::env::args_os().collect();
    if argv.len() == 2 && argv[1] == "__flux_compiler_daemon_v1" {
        if let Err(error) = commands::flutter_compiler_daemon() {
            eprintln!("error: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    let flutter_args = test_args(&mut argv);
    let Cli {
        directory,
        verbose,
        command,
    } = Cli::parse_from(argv);
    let dir = directory.as_deref();
    let verbose = verbose > 0;

    let result = match command {
        Command::Init { name } => commands::init(dir, name),
        Command::Get {
            offline,
            dry_run,
            dart_version,
        } => commands::get(dir, offline, dry_run, verbose, dart_version),
        Command::Add {
            packages,
            dev,
            dry_run,
        } => commands::add(dir, &packages, dev, dry_run, verbose),
        Command::Remove { packages, dry_run } => commands::remove(dir, &packages, dry_run, verbose),
        Command::Upgrade { packages, dry_run } => {
            commands::upgrade(dir, &packages, dry_run, verbose)
        }
        Command::Outdated { json } => commands::outdated(dir, json, verbose),
        Command::Deps { dev, json } => commands::deps(dir, dev, json, verbose),
        Command::Search { query, limit, json } => commands::search(&query.join(" "), limit, json),
        Command::Info { package, json } => commands::info(&package, json),
        Command::Test => commands::test(dir, &flutter_args, verbose),
        Command::Run { list, script, args } => commands::run(dir, list, script.as_deref(), &args),
        Command::Clean { all } => commands::clean(dir, all),
    };

    if let Err(error) = result {
        if let Some(exit) = error.downcast_ref::<flux::scripts::ScriptExit>() {
            std::process::exit(exit.0);
        }
        if let Some(argument) = error.downcast_ref::<clap::Error>() {
            argument.exit();
        }
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}
