//! The on-disk package cache, shared with the Dart SDK where possible.

use crate::pubdev::SharedHttp;
use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub struct Cache {
    root: PathBuf,
    offline: bool,
    http: SharedHttp,
}

impl Cache {
    pub fn new(offline: bool) -> Result<Self> {
        Self::new_with_http(offline, SharedHttp::default())
    }

    pub fn new_with_http(offline: bool, http: SharedHttp) -> Result<Self> {
        let root = match std::env::var_os("PUB_CACHE") {
            Some(path) => PathBuf::from(path),
            None => std::env::home_dir()
                .context("could not determine the home directory; set PUB_CACHE")?
                .join(".pub-cache"),
        };
        Ok(Self {
            root,
            offline,
            http,
        })
    }

    pub fn with_root(root: PathBuf, offline: bool) -> Result<Self> {
        Ok(Self {
            root,
            offline,
            http: SharedHttp::default(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn hosted_dir(&self, name: &str, version: &str, host: Option<&str>) -> PathBuf {
        self.root
            .join("hosted")
            .join(host_dir(host))
            .join(format!("{name}-{version}"))
    }

    pub fn hosted_cached(&self, name: &str, version: &str, host: Option<&str>) -> Option<PathBuf> {
        let dir = self.hosted_dir(name, version, host);
        dir.join("pubspec.yaml").is_file().then_some(dir)
    }

    /// Ensure a hosted package archive is extracted into the cache.
    pub fn ensure_hosted(
        &self,
        name: &str,
        version: &str,
        host: Option<&str>,
        archive_url: &str,
        expected_sha: Option<&str>,
    ) -> Result<PathBuf> {
        if let Some(dir) = self.hosted_cached(name, version, host) {
            return Ok(dir);
        }
        if self.offline {
            bail!("`{name} {version}` is not in the pub cache and `--offline` was given");
        }
        let response = self
            .http
            .get()?
            .get(archive_url)
            .send()
            .with_context(|| format!("downloading {name} {version}"))?
            .error_for_status()
            .with_context(|| format!("downloading {archive_url}"))?;
        let bytes = response
            .bytes()
            .with_context(|| format!("reading archive for {name} {version}"))?;
        let actual = sha256_hex(&bytes);
        if let Some(expected) = expected_sha
            && !expected.eq_ignore_ascii_case(&actual)
        {
            bail!("checksum mismatch for {name} {version}: expected {expected}, got {actual}");
        }
        self.extract_hosted(
            name,
            version,
            host,
            &bytes,
            expected_sha.is_some().then_some(actual.as_str()),
        )
    }

    fn extract_hosted(
        &self,
        name: &str,
        version: &str,
        host: Option<&str>,
        bytes: &[u8],
        sha: Option<&str>,
    ) -> Result<PathBuf> {
        let hosted = self.root.join("hosted").join(host_dir(host));
        fs::create_dir_all(&hosted)?;
        let dest = hosted.join(format!("{name}-{version}"));
        let unique = unique_suffix();
        let tmp = hosted.join(format!(".tmp-{name}-{version}-{unique}"));
        if tmp.exists() {
            fs::remove_dir_all(&tmp)?;
        }
        fs::create_dir_all(&tmp)?;

        let result = (|| -> Result<()> {
            let decoder = GzDecoder::new(Cursor::new(bytes));
            let mut archive = tar::Archive::new(decoder);
            archive
                .unpack(&tmp)
                .with_context(|| format!("extracting archive for {name} {version}"))?;
            if !tmp.join("pubspec.yaml").is_file() {
                bail!("archive for {name} {version} does not contain a pubspec.yaml");
            }
            Ok(())
        })();

        if let Err(error) = result {
            let _ = fs::remove_dir_all(&tmp);
            return Err(error);
        }

        move_into_cache(&tmp, &dest, |d| d.join("pubspec.yaml").is_file())
            .with_context(|| format!("moving {name} {version} into the cache"))?;

        if let Some(sha) = sha {
            let hashes = self.root.join("hosted-hashes").join(host_dir(host));
            atomic_write(&hashes.join(format!("{name}-{version}.sha256")), sha)?;
        }
        Ok(dest)
    }

    /// Clone/checkout a git dependency, returning the checkout and its commit.
    pub fn ensure_git(
        &self,
        name: &str,
        url: &str,
        reference: Option<&str>,
        subpath: Option<&str>,
    ) -> Result<(PathBuf, String)> {
        let git_root = self.root.join("git");
        fs::create_dir_all(&git_root)?;

        if let Some(reference) = reference
            && is_commit_hash(reference)
        {
            let dir = git_root.join(format!("{name}-{reference}"));
            if dir.is_dir()
                && let Ok(pkg_dir) = resolve_git_subdir(&dir, subpath, name)
                && pkg_dir.join("pubspec.yaml").is_file()
            {
                return Ok((dir, reference.to_string()));
            }
        }

        if self.offline {
            bail!("`{name}` is a git dependency and `--offline` was given");
        }

        let unique = unique_suffix();
        let tmp = git_root.join(format!(".tmp-{name}-{unique}"));
        let cloned = std::process::Command::new("git")
            .args(["clone", "--quiet", "--", url])
            .arg(&tmp)
            .output()
            .with_context(|| format!("running git clone for {url}"))?;
        if !cloned.status.success() {
            let _ = fs::remove_dir_all(&tmp);
            bail!(
                "git clone failed for {url}: {}",
                String::from_utf8_lossy(&cloned.stderr).trim()
            );
        }

        if let Some(reference) = reference {
            if reference.starts_with('-') {
                let _ = fs::remove_dir_all(&tmp);
                bail!("invalid git reference `{reference}` for {url}");
            }
            let checkout = std::process::Command::new("git")
                .arg("-C")
                .arg(&tmp)
                .args(["checkout", "--quiet", reference])
                .output()
                .with_context(|| format!("checking out {reference} for {url}"))?;
            if !checkout.status.success() {
                let _ = fs::remove_dir_all(&tmp);
                bail!(
                    "git checkout {reference} failed for {url}: {}",
                    String::from_utf8_lossy(&checkout.stderr).trim()
                );
            }
        }

        let head = std::process::Command::new("git")
            .arg("-C")
            .arg(&tmp)
            .args(["rev-parse", "HEAD"])
            .output()
            .context("running git rev-parse")?;
        if !head.status.success() {
            let _ = fs::remove_dir_all(&tmp);
            bail!("could not resolve the git commit for {url}");
        }
        let sha = String::from_utf8_lossy(&head.stdout).trim().to_string();

        let dest = git_root.join(format!("{name}-{sha}"));
        move_into_cache(&tmp, &dest, |d| d.is_dir())
            .with_context(|| format!("moving git checkout for {name} into the cache"))?;
        Ok((dest, sha))
    }
}

/// Resolve an optional subdirectory inside a git checkout, rejecting escapes.
pub fn resolve_git_subdir(checkout: &Path, sub: Option<&str>, name: &str) -> Result<PathBuf> {
    match sub {
        Some(sub) if sub != "." => {
            let joined = checkout.join(sub);
            let dir = fs::canonicalize(&joined)
                .with_context(|| format!("resolving git path `{sub}` for `{name}`"))?;
            let root = fs::canonicalize(checkout).unwrap_or_else(|_| checkout.to_path_buf());
            if !dir.starts_with(&root) {
                bail!("git dependency path `{sub}` escapes its checkout for `{name}`");
            }
            Ok(dir)
        }
        _ => Ok(checkout.to_path_buf()),
    }
}

/// Write `contents` to `path` via a sibling temp file and atomic rename.
pub fn atomic_write(path: &Path, contents: impl AsRef<[u8]>) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    if !parent.as_os_str().is_empty() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_else(|| "file".into());
    let tmp = parent.join(format!(".tmp-{file_name}-{}", unique_suffix()));
    if let Err(error) = fs::write(&tmp, contents.as_ref()) {
        let _ = fs::remove_file(&tmp);
        return Err(error).with_context(|| format!("writing {}", path.display()));
    }
    if let Err(error) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(error).with_context(|| format!("writing {}", path.display()));
    }
    Ok(())
}

/// Atomically move `tmp` into `dest` without clobbering a concurrent writer.
fn move_into_cache(tmp: &Path, dest: &Path, is_valid: impl Fn(&Path) -> bool) -> Result<()> {
    if is_valid(dest) {
        let _ = fs::remove_dir_all(tmp);
        return Ok(());
    }
    match fs::rename(tmp, dest) {
        Ok(()) => Ok(()),
        Err(first_err) => {
            if is_valid(dest) {
                let _ = fs::remove_dir_all(tmp);
                return Ok(());
            }
            if dest.exists() {
                let _ = fs::remove_dir_all(dest);
                if fs::rename(tmp, dest).is_ok() {
                    return Ok(());
                }
                if is_valid(dest) {
                    let _ = fs::remove_dir_all(tmp);
                    return Ok(());
                }
            }
            let _ = fs::remove_dir_all(tmp);
            Err(first_err.into())
        }
    }
}

/// Cache directory for a hosted source, mirroring pub's `hosted/<host>/` layout.
fn host_dir(url: Option<&str>) -> String {
    let Some(url) = url else {
        return "pub.dev".into();
    };
    if let Ok(parsed) = url::Url::parse(url)
        && let Some(host) = parsed.host_str()
    {
        return match parsed.port() {
            Some(port) => format!("{host}_{port}"),
            None => host.to_string(),
        };
    }
    let sanitized: String = url
        .trim_end_matches('/')
        .chars()
        .map(|c| match c {
            '/' | ':' | '\\' => '_',
            other => other,
        })
        .collect();
    if sanitized.is_empty() || sanitized == "." || sanitized == ".." || sanitized.contains("..") {
        format!("host_{}", &sha256_hex(url.as_bytes())[..16])
    } else {
        sanitized
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn is_commit_hash(reference: &str) -> bool {
    reference.len() == 40 && reference.bytes().all(|b| b.is_ascii_hexdigit())
}

fn unique_suffix() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;

    fn archive_with_pubspec(name: &str) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        let contents = format!("name: {name}\nversion: 1.0.0\n");
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "pubspec.yaml", contents.as_bytes())
            .unwrap();
        let tar_bytes = tar.into_inner().unwrap();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&tar_bytes).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn extracts_archives_into_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::with_root(dir.path().to_path_buf(), false).unwrap();
        let bytes = archive_with_pubspec("demo");
        let sha = sha256_hex(&bytes);
        let path = cache
            .extract_hosted("demo", "1.0.0", None, &bytes, Some(&sha))
            .unwrap();
        assert!(path.join("pubspec.yaml").is_file());
        assert_eq!(cache.hosted_cached("demo", "1.0.0", None).unwrap(), path);
        assert_eq!(
            fs::read_to_string(dir.path().join("hosted-hashes/pub.dev/demo-1.0.0.sha256")).unwrap(),
            sha
        );
        // Reusing the extracted directory is a no-op.
        let again = cache
            .extract_hosted("demo", "1.0.0", None, &bytes, Some(&sha))
            .unwrap();
        assert_eq!(again, path);
    }

    #[test]
    fn separates_custom_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::with_root(dir.path().to_path_buf(), false).unwrap();
        let pub_dev = cache.hosted_dir("demo", "1.0.0", None);
        let custom = cache.hosted_dir("demo", "1.0.0", Some("https://my.pub/"));
        assert_ne!(pub_dev, custom);
        assert!(custom.ends_with("hosted/my.pub/demo-1.0.0"), "{custom:?}");
    }

    #[test]
    fn hashes_bytes() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn offline_rejects_missing_packages() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::with_root(dir.path().to_path_buf(), true).unwrap();
        assert!(
            cache
                .ensure_hosted(
                    "demo",
                    "1.0.0",
                    None,
                    "https://example.com/demo.tar.gz",
                    None
                )
                .is_err()
        );
    }

    #[test]
    fn host_dir_rejects_traversal_segments() {
        assert!(!host_dir(Some("..")).contains(".."));
        assert_ne!(host_dir(Some(".")), ".");
        assert!(!host_dir(Some("")).is_empty());
    }

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nested/file.txt");
        atomic_write(&target, "first").unwrap();
        atomic_write(&target, "second").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "second");
        let entries: Vec<_> = fs::read_dir(dir.path().join("nested"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn offline_git_hits_cache_for_subdir_monorepo() {
        let dir = tempfile::tempdir().unwrap();
        let sha = "a".repeat(40);
        let checkout = dir.path().join(format!("git/sub_pkg-{sha}"));
        fs::create_dir_all(checkout.join("packages/sub")).unwrap();
        fs::write(
            checkout.join("packages/sub/pubspec.yaml"),
            "name: sub_pkg\nversion: 1.0.0\n",
        )
        .unwrap();
        let cache = Cache::with_root(dir.path().to_path_buf(), true).unwrap();
        let (found, got_sha) = cache
            .ensure_git(
                "sub_pkg",
                "https://example.com/repo.git",
                Some(&sha),
                Some("packages/sub"),
            )
            .unwrap();
        assert_eq!(found, checkout);
        assert_eq!(got_sha, sha);
    }
}
