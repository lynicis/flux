//! Network-backed resolver provider: pub.dev, path, git, and SDK packages.

use crate::cache::Cache;
use crate::pubdev::Client;
use crate::pubspec::{Pubspec, Source};
use crate::resolver::{Candidate, Provider};
use crate::sdk::Sdk;
use crate::version::Version;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

pub struct NetworkProvider<'a> {
    pub client: &'a Client,
    pub sdk: &'a Sdk,
    pub cache: &'a Cache,
}

impl<'a> NetworkProvider<'a> {
    pub fn new(client: &'a Client, sdk: &'a Sdk, cache: &'a Cache) -> Self {
        Self { client, sdk, cache }
    }
}

impl Provider for NetworkProvider<'_> {
    fn hosted(&mut self, name: &str, host: Option<&str>) -> Result<Vec<Candidate>> {
        let info = self.client.package_info(name, host)?;
        let source = Source::Hosted {
            url: host.map(str::to_string),
        };
        let mut candidates = Vec::with_capacity(info.versions.len());
        let mut first_error = None;
        for version in info.versions {
            let version_text = version.version.to_string();
            match version.pubspec() {
                Ok(pubspec) => candidates.push(Candidate {
                    version: version.version,
                    pubspec,
                    source: source.clone(),
                    dir: self.cache.hosted_cached(name, &version_text, host),
                    archive_url: Some(version.archive_url),
                    archive_sha256: version.archive_sha256,
                    retracted: version.retracted,
                    resolved_ref: None,
                }),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        if candidates.is_empty()
            && let Some(error) = first_error
        {
            return Err(error.context(format!("no usable versions of `{name}`")));
        }
        Ok(candidates)
    }

    fn path(&mut self, name: &str, path: &Path) -> Result<Candidate> {
        let dir = absolute(path)?;
        let pubspec = read_pubspec(name, &dir)?;
        Ok(Candidate {
            version: pubspec.version.clone().unwrap_or(Version::new(0, 0, 0)),
            pubspec,
            source: Source::Path {
                path: dir.to_string_lossy().into_owned(),
            },
            dir: Some(dir),
            archive_url: None,
            archive_sha256: None,
            retracted: false,
            resolved_ref: None,
        })
    }

    fn git(
        &mut self,
        name: &str,
        url: &str,
        reference: Option<&str>,
        path: Option<&str>,
    ) -> Result<Candidate> {
        let (checkout, resolved_ref) = self.cache.ensure_git(name, url, reference)?;
        let dir = match path {
            Some(sub) if sub != "." => {
                let joined = checkout.join(sub);
                let dir = std::fs::canonicalize(&joined)
                    .with_context(|| format!("resolving git path `{sub}` for `{name}`"))?;
                let root = std::fs::canonicalize(&checkout).unwrap_or_else(|_| checkout.clone());
                if !dir.starts_with(&root) {
                    bail!("git dependency path `{sub}` escapes its checkout for `{name}`");
                }
                dir
            }
            _ => checkout,
        };
        let pubspec = read_pubspec(name, &dir)?;
        Ok(Candidate {
            version: pubspec.version.clone().unwrap_or(Version::new(0, 0, 0)),
            pubspec,
            source: Source::Git {
                url: url.to_string(),
                reference: reference.map(str::to_string),
                path: path.map(str::to_string),
            },
            dir: Some(dir),
            archive_url: None,
            archive_sha256: None,
            retracted: false,
            resolved_ref: Some(resolved_ref),
        })
    }
}

fn read_pubspec(expected_name: &str, dir: &Path) -> Result<Pubspec> {
    let pubspec_path = dir.join("pubspec.yaml");
    let (pubspec, _) = Pubspec::load(&pubspec_path)
        .with_context(|| format!("reading pubspec for `{expected_name}`"))?;
    if pubspec.name != expected_name {
        bail!(
            "`{expected_name}` resolves to {} which declares the name `{}`",
            pubspec_path.display(),
            pubspec.name
        );
    }
    Ok(pubspec)
}

fn absolute(path: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .with_context(|| format!("resolving {}", path.display()))
}
