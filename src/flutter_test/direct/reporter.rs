use super::evidence;
use anyhow::Error;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Debug, Default)]
pub(super) struct Results {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    Passed,
    Failed,
    Skipped,
}

#[derive(Default)]
struct Summary {
    cases: Results,
    completed: usize,
    active: usize,
    errors: usize,
}

pub(super) struct Reporter<'a> {
    evidence: &'a evidence::Evidence,
    defines: &'a [String],
    expanded: bool,
    redraw: bool,
    suites: usize,
    summary: Mutex<Summary>,
}

impl<'a> Reporter<'a> {
    pub(super) fn new(
        expanded: bool,
        suites: usize,
        evidence: &'a evidence::Evidence,
        defines: &'a [String],
    ) -> Self {
        Self {
            evidence,
            defines,
            expanded,
            redraw: !expanded && io::stdout().is_terminal() && std::env::var_os("CI").is_none(),
            suites,
            summary: Mutex::default(),
        }
    }

    pub(super) fn start(&self) {
        let mut summary = self.summary.lock().unwrap_or_else(|e| e.into_inner());
        summary.active += 1;
        self.progress(&summary);
    }

    pub(super) fn launched(&self, path: &Path) {
        self.evidence
            .record(|report| report.worker_launches.push(evidence::path(path)));
    }

    pub(super) fn case(&self, path: &Path, name: &str, outcome: Outcome) {
        let status = match outcome {
            Outcome::Passed => "passed",
            Outcome::Failed => "failed",
            Outcome::Skipped => "skipped",
        };
        self.evidence.record(|report| {
            // A suite can interpolate a define into its own case name.
            let name = if self.defines.iter().any(|define| {
                define
                    .split_once('=')
                    .is_some_and(|(_, value)| !value.is_empty() && name.contains(value))
            }) {
                "[redacted]".into()
            } else {
                name.to_owned()
            };
            report.cases.push(evidence::Case {
                suite: evidence::path(path),
                name,
                outcome: status,
            });
        });
        if self.expanded {
            println!("{}: {name}: {status}", path.display());
        }
    }

    pub(super) fn diagnostic(&self, path: &Path, message: std::fmt::Arguments<'_>) {
        let summary = self.summary.lock().unwrap_or_else(|e| e.into_inner());
        self.clear_progress();
        eprintln!("{}: {message}", path.display());
        self.progress(&summary);
    }

    pub(super) fn finish(
        &self,
        path: &Path,
        elapsed: Duration,
        cases: &Results,
        error: Option<&Error>,
    ) {
        let mut summary = self.summary.lock().unwrap_or_else(|e| e.into_inner());
        self.clear_progress();
        summary.active -= 1;
        summary.completed += 1;
        summary.cases.passed += cases.passed;
        summary.cases.failed += cases.failed;
        summary.cases.skipped += cases.skipped;
        if let Some(error) = error {
            summary.errors += 1;
            eprintln!(
                "error: running {} directly: {error:#}; to use Flutter, start a new `flux test --flutter` invocation",
                path.display()
            );
        }
        println!(
            "{}: {} passed, {} failed, {} skipped{} ({:.2}s)",
            path.display(),
            cases.passed,
            cases.failed,
            cases.skipped,
            if error.is_some() { ", suite error" } else { "" },
            elapsed.as_secs_f64()
        );
        self.progress(&summary);
    }

    pub(super) fn compile_diagnostic(&self, message: &str) {
        eprintln!("error: {message}");
    }

    pub(super) fn uncompiled(&self, path: &Path) {
        self.evidence
            .record(|report| report.uncompiled.push(evidence::path(path)));
        let mut summary = self.summary.lock().unwrap_or_else(|e| e.into_inner());
        summary.completed += 1;
        summary.errors += 1;
        println!("{}: suite error (failed to compile)", path.display());
    }

    pub(super) fn summary(&self, elapsed: Duration, filtered: bool) -> i32 {
        let summary = self.summary.lock().unwrap_or_else(|e| e.into_inner());
        self.clear_progress();
        let empty = summary.cases.passed + summary.cases.failed + summary.cases.skipped == 0;
        if empty && summary.errors == 0 {
            println!(
                "{}",
                if filtered {
                    "No tests match the requested name filters."
                } else {
                    "No tests were found."
                }
            );
        }
        println!(
            "{} passed, {} failed, {} skipped; {} suite error{}, {}/{} suites ({:.2}s)",
            summary.cases.passed,
            summary.cases.failed,
            summary.cases.skipped,
            summary.errors,
            if summary.errors == 1 { "" } else { "s" },
            summary.completed,
            self.suites,
            elapsed.as_secs_f64()
        );
        if summary.cases.failed != 0 || summary.errors != 0 {
            1
        } else if empty {
            79
        } else {
            0
        }
    }

    fn progress(&self, summary: &Summary) {
        if self.redraw && summary.active != 0 {
            print!(
                "\r{} of {} suites complete ({} running)",
                summary.completed, self.suites, summary.active
            );
            let _ = io::stdout().flush();
        }
    }

    fn clear_progress(&self) {
        if self.redraw {
            print!("\r\x1b[2K");
            let _ = io::stdout().flush();
        }
    }
}
