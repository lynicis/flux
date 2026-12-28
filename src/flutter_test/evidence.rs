//! Opt-in execution evidence, independent of reporter output and build caches.

use crate::scripts::ScriptExit;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;
use tempfile::NamedTempFile;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Route {
    Direct,
    FlutterFallback,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Compiler {
    Disk,
    Stateless,
    DaemonFull,
    DaemonIncremental,
}

#[derive(Default, Serialize)]
pub(super) struct Report {
    pub route: Option<Route>,
    pub compiler: Option<Compiler>,
    pub recoveries: usize,
    pub selected: Vec<Selection>,
    pub cases: Vec<Case>,
    pub hook_launches: Vec<String>,
    pub worker_launches: Vec<String>,
    pub uncompiled: Vec<String>,
    cache: BTreeMap<&'static str, Vec<&'static str>>,
    phases_us: BTreeMap<&'static str, u64>,
}

#[derive(Serialize)]
pub(super) struct Selection {
    pub path: String,
    pub configuration: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Case {
    pub suite: String,
    pub name: CaseName,
    pub outcome: &'static str,
}

/// Name identity for comparing execution evidence with an independent Flutter reference.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CaseName(Name);

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
enum Name {
    Plain(String),
    Redacted(Vec<NamePart>),
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
enum NamePart {
    Text(String),
    Define(usize),
}

impl CaseName {
    /// Use the same ordered values on both sides, without publishing the values themselves.
    pub fn normalize<'a>(mut name: &str, values: impl Iterator<Item = &'a str> + Clone) -> Self {
        let mut parts = Vec::new();
        while let Some((start, len, slot)) = values
            .clone()
            .enumerate()
            .filter(|(_, value)| !value.is_empty())
            .filter_map(|(slot, value)| Some((name.find(value)?, value.len(), slot)))
            .min_by_key(|&(start, len, slot)| (start, Reverse(len), slot))
        {
            // Typed slots cannot collide with literal text or with other define values.
            if start != 0 {
                parts.push(NamePart::Text(name[..start].to_owned()));
            }
            parts.push(NamePart::Define(slot));
            name = &name[start + len..];
        }
        if parts.is_empty() {
            return Self(Name::Plain(name.to_owned()));
        }
        if !name.is_empty() {
            parts.push(NamePart::Text(name.to_owned()));
        }
        Self(Name::Redacted(parts))
    }
}

pub(super) struct Evidence(Option<Output>);

struct Output {
    path: PathBuf,
    file: NamedTempFile,
    started: Instant,
    report: Mutex<Report>,
}

impl Evidence {
    pub fn open() -> Result<Self> {
        let Some(path) = std::env::var_os("FLUX_TEST_EVIDENCE") else {
            return Ok(Self(None));
        };
        let path = std::path::absolute(path).context("resolving FLUX_TEST_EVIDENCE")?;
        ensure!(
            !path.try_exists()?,
            "FLUX_TEST_EVIDENCE already exists: {}",
            path.display()
        );
        let parent = path
            .parent()
            .context("FLUX_TEST_EVIDENCE needs a file path")?;
        let file = NamedTempFile::new_in(parent).context("opening FLUX_TEST_EVIDENCE output")?;
        Ok(Self(Some(Output {
            path,
            file,
            started: Instant::now(),
            report: Mutex::default(),
        })))
    }

    pub fn record(&self, update: impl FnOnce(&mut Report)) {
        if let Some(output) = &self.0 {
            update(&mut output.report.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }

    pub fn cache(&self, stage: &'static str, decision: &'static str) {
        self.record(|report| report.cache.entry(stage).or_default().push(decision));
    }

    pub fn cache_miss(&self, stage: &'static str, refresh: bool) {
        self.cache(stage, if refresh { "refresh" } else { "miss" });
    }

    pub fn phase(&self, phase: &'static str) -> Phase<'_> {
        Phase(self.0.as_ref().map(|_| (self, phase, Instant::now())))
    }

    pub fn write(self, result: &Result<()>) -> Result<()> {
        let Some(output) = self.0 else { return Ok(()) };
        let mut report = output
            .report
            .into_inner()
            .unwrap_or_else(|e| e.into_inner());
        report.phases_us.insert("total", micros(output.started));
        let exit_code = result.as_ref().err().map_or(0, |error| {
            error
                .downcast_ref::<ScriptExit>()
                .map_or(1, |status| status.0)
        });
        #[derive(Serialize)]
        struct Envelope {
            version: u8,
            exit_code: i32,
            #[serde(flatten)]
            report: Report,
        }
        {
            let mut writer = BufWriter::new(output.file.as_file());
            serde_json::to_writer(
                &mut writer,
                &Envelope {
                    version: 1,
                    exit_code,
                    report,
                },
            )
            .context("writing FLUX_TEST_EVIDENCE")?;
            writer.flush().context("flushing FLUX_TEST_EVIDENCE")?;
        }
        output
            .file
            .persist_noclobber(output.path)
            .context("publishing FLUX_TEST_EVIDENCE")?;
        Ok(())
    }
}

pub(super) struct Phase<'a>(Option<(&'a Evidence, &'static str, Instant)>);

impl Drop for Phase<'_> {
    fn drop(&mut self) {
        if let Some((evidence, phase, started)) = self.0 {
            evidence.record(|report| {
                let elapsed = report.phases_us.entry(phase).or_default();
                *elapsed = elapsed.saturating_add(micros(started));
            });
        }
    }
}

pub(super) fn path(relative: &Path) -> String {
    let path = relative.to_string_lossy();
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.into_owned()
    }
}

fn micros(start: Instant) -> u64 {
    start.elapsed().as_micros().try_into().unwrap_or(u64::MAX)
}
