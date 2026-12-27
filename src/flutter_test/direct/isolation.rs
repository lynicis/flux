use super::{Direct, Suite, compiler, kernel_cache::Kernel, reporter::Reporter};
use anyhow::Result;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Instant;
use tempfile::TempDir;

impl Direct {
    pub(super) fn compile_runnable(
        &self,
        mut batch: Vec<Suite>,
        workspace: &Path,
        deadline: Instant,
        refresh: bool,
        verbose: bool,
        reporter: &Reporter,
    ) -> Result<Option<(Vec<Suite>, Kernel)>> {
        let mut suites = Vec::new();
        let mut pending = Vec::new();
        let mut seen_diagnostics = BTreeSet::new();
        let mut attempt = None;
        let mut healthy_kernel = None;
        loop {
            let dir = attempt.as_ref().map_or(workspace, TempDir::path);
            match self.compile_selection(&batch, dir, deadline, refresh, verbose) {
                Ok(kernel) => {
                    if suites.is_empty() {
                        suites = batch;
                        healthy_kernel = Some((attempt.take(), kernel));
                    } else {
                        suites.append(&mut batch);
                        healthy_kernel = None;
                    }
                }
                Err(error) => {
                    let Some(sources) = error
                        .downcast_ref::<compiler::Diagnostics>()
                        .and_then(|diagnostics| diagnostics.test_sources.as_ref())
                    else {
                        return Err(error);
                    };
                    let message = format!("{error:#}");
                    if !seen_diagnostics.contains(&message) {
                        reporter.compile_diagnostic(&message);
                        seen_diagnostics.insert(message);
                    }
                    let count = batch.len();
                    batch.retain(|suite| {
                        if count == 1 || sources.contains(&suite.path) {
                            reporter.uncompiled(
                                suite.path.strip_prefix(&self.root).unwrap_or(&suite.path),
                            );
                            false
                        } else {
                            true
                        }
                    });
                    if !batch.is_empty() {
                        if batch.len() == count {
                            // Only a shared source is implicated; attribute it by selection.
                            pending.push(batch.split_off(count / 2));
                        }
                        attempt = Some(tempfile::tempdir_in(workspace)?);
                        continue;
                    }
                }
            }
            let Some(next) = pending.pop() else {
                break;
            };
            batch = next;
            attempt = Some(tempfile::tempdir_in(workspace)?);
        }
        if let Some((dir, kernel)) = healthy_kernel {
            if let Some(dir) = dir {
                // The invocation workspace now owns the pinned kernel's lifetime.
                let _ = dir.keep();
            }
            return Ok(Some((suites, kernel)));
        }
        if suites.is_empty() {
            return Ok(None);
        }
        // Keep one shared kernel even when healthy suites came from different halves.
        drop(attempt);
        let dir = tempfile::tempdir_in(workspace)?;
        let kernel = self.compile_selection(&suites, dir.path(), deadline, refresh, verbose)?;
        let _ = dir.keep();
        Ok(Some((suites, kernel)))
    }
}
