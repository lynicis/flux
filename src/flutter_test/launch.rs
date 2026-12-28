use super::cancellation::Cancellation;
use anyhow::{Result, ensure};
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

pub(super) const COMPILER: u8 = 1;
pub(super) const BUNDLE: u8 = 2;
const FAILED: u8 = COMPILER | BUNDLE;
const STARTED: u8 = 4;
const DELEGATED: u8 = 8;

#[derive(Default)]
pub(super) struct Gate(AtomicU8);

impl Gate {
    pub(super) fn project_launch(&self) -> Result<()> {
        Cancellation::check()?;
        // Claim permission before the spawn. Losing to a fatal decision cannot start project code.
        let permitted =
            self.update(|state| (state & (FAILED | DELEGATED) == 0).then_some(state | STARTED));
        ensure!(
            permitted,
            "project launch cancelled during Flutter preparation"
        );
        Ok(())
    }

    pub(super) fn failure(&self, branch: u8) {
        self.update(|state| (state & FAILED == 0).then_some(state | branch));
    }

    pub(super) fn failed_branch(&self) -> u8 {
        self.0.load(Relaxed) & FAILED
    }

    pub(super) fn delegate(&self, reason: &str) -> Result<()> {
        Cancellation::check()?;
        let permitted =
            self.update(|state| (state & (STARTED | DELEGATED) == 0).then_some(state | DELEGATED));
        ensure!(
            permitted,
            "{reason}; project code has started. Run `flux test --flutter` explicitly in a new invocation"
        );
        Ok(())
    }

    fn update(&self, next: impl Fn(u8) -> Option<u8>) -> bool {
        let mut state = self.0.load(Relaxed);
        while let Some(new) = next(state) {
            match self.0.compare_exchange_weak(state, new, Relaxed, Relaxed) {
                Ok(_) => return true,
                Err(actual) => state = actual,
            }
        }
        false
    }
}
