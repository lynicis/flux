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

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn fake_sdk(root: &Path) -> Sdk {
        std::fs::create_dir_all(root.join("bin/cache/dart-sdk")).unwrap();
        std::fs::write(root.join("bin/cache/dart-sdk/version"), "3.14.2\n").unwrap();
        Sdk::from_flutter_root(root).unwrap()
    }

    fn init_git_repo(dir: &Path) -> String {
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        run(&["init", "-q"]);
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn read_pubspec_checks_declared_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("pubspec.yaml"),
            "name: alpha\nversion: 1.0.0\n",
        )
        .unwrap();
        assert_eq!(read_pubspec("alpha", dir.path()).unwrap().name, "alpha");
        let err = read_pubspec("beta", dir.path()).unwrap_err().to_string();
        assert!(err.contains("declares the name `alpha`"), "{err}");
    }

    #[test]
    fn path_provider_resolves_local_package() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("pkg");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(
            pkg.join("pubspec.yaml"),
            "name: local_pkg\nversion: 2.3.4\n",
        )
        .unwrap();

        let sdk = fake_sdk(&dir.path().join("sdk"));
        let cache = Cache::with_root(dir.path().join("cache"), true).unwrap();
        let client = Client::new(true).unwrap();
        let mut provider = NetworkProvider::new(&client, &sdk, &cache);

        let candidate = provider.path("local_pkg", &pkg).unwrap();
        assert_eq!(candidate.version, Version::new(2, 3, 4));
        assert_eq!(candidate.dir.unwrap(), std::fs::canonicalize(&pkg).unwrap());
        assert!(provider.path("missing", &dir.path().join("nope")).is_err());
    }

    #[test]
    fn git_provider_resolves_subdir_and_rejects_escape() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join("packages/sub")).unwrap();
        std::fs::write(
            repo.join("packages/sub/pubspec.yaml"),
            "name: sub_pkg\nversion: 0.4.0\n",
        )
        .unwrap();
        // Outside package that a malicious path might try to escape into.
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(
            outside.join("pubspec.yaml"),
            "name: sub_pkg\nversion: 9.9.9\n",
        )
        .unwrap();
        let sha = init_git_repo(&repo);

        let sdk = fake_sdk(&dir.path().join("sdk"));
        let cache = Cache::with_root(dir.path().join("cache"), false).unwrap();
        let client = Client::new(false).unwrap();
        let mut provider = NetworkProvider::new(&client, &sdk, &cache);

        let url = repo.to_string_lossy().into_owned();
        let candidate = provider
            .git("sub_pkg", &url, Some(&sha), Some("packages/sub"))
            .unwrap();
        assert_eq!(candidate.version, Version::new(0, 4, 0));
        assert_eq!(candidate.resolved_ref.as_deref(), Some(sha.as_str()));

        let err = provider
            .git("sub_pkg", &url, Some(&sha), Some("../../../outside"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("escapes its checkout"), "{err}");
    }
}
