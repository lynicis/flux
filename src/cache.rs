//! The on-disk package cache, shared with the Dart SDK where possible.

use crate::pubdev::SharedHttp;
use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Hashes every byte pulled from the wrapped reader on the way through.
struct HashingReader<R> {
    inner: R,
    hasher: Arc<Mutex<Sha256>>,
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.hasher
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .update(&buf[..read]);
        Ok(read)
    }
}

/// pub.dev archives carry the POSIX ustar magic (`ustar\0`) but write the
/// version field as `"0 "` instead of the spec's `"00"`. The `tar` crate only
/// recognizes a header when both magic and version match exactly, so it treats
/// these as old-format headers: the ustar `prefix` and GNU long-name (`L`)
/// extensions are ignored and every path is truncated to the 100-byte `name`
/// field. Distinct entries then collapse onto the same truncated path (for
/// example the `.h` files under `.../include/<pkg>/`), and unpacking fails with
/// `EEXIST`. This adapter rewrites only the two version bytes of each header to
/// `"00"` and refreshes its checksum, leaving the compressed stream (which the
/// hash covers) untouched.
struct UstarHeaderNormalizer<R> {
    inner: R,
    block: [u8; 512],
    block_len: usize,
    block_pos: usize,
    /// Padded data bytes still belonging to the current entry.
    data_left: u64,
    /// After the end-of-archive marker, pass the rest straight through.
    passthrough: bool,
    eof: bool,
}

impl<R: Read> UstarHeaderNormalizer<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            block: [0; 512],
            block_len: 0,
            block_pos: 0,
            data_left: 0,
            passthrough: false,
            eof: false,
        }
    }

    fn into_inner(self) -> R {
        self.inner
    }

    fn fill_block(&mut self) -> std::io::Result<()> {
        if self.eof || self.passthrough {
            let read = {
                let inner = &mut self.inner;
                inner.read(&mut self.block)?
            };
            self.block_len = read;
            self.block_pos = 0;
            self.eof = read == 0;
            return Ok(());
        }
        let read = {
            let inner = &mut self.inner;
            read_full(inner, &mut self.block)?
        };
        if read == 0 {
            self.eof = true;
            self.block_len = 0;
            self.block_pos = 0;
            return Ok(());
        }
        if read < 512 {
            // A short tail; hand it over as-is and stop.
            self.block_len = read;
            self.block_pos = 0;
            self.eof = true;
            return Ok(());
        }
        if self.data_left > 0 {
            self.data_left -= 512;
        } else if self.block.iter().all(|&byte| byte == 0) {
            // End-of-archive marker: everything after it is not tar structure.
            self.passthrough = true;
        } else {
            normalize_ustar_header(&mut self.block);
            let size = parse_octal(&self.block[124..136]);
            self.data_left = size.div_ceil(512) * 512;
        }
        self.block_len = 512;
        self.block_pos = 0;
        Ok(())
    }
}

impl<R: Read> Read for UstarHeaderNormalizer<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.block_pos >= self.block_len {
            self.fill_block()?;
            if self.block_len == 0 {
                return Ok(0);
            }
        }
        let count = (self.block_len - self.block_pos).min(buf.len());
        buf[..count].copy_from_slice(&self.block[self.block_pos..self.block_pos + count]);
        self.block_pos += count;
        Ok(count)
    }
}

/// Read until `buf` is full or the inner reader is exhausted.
fn read_full<R: Read>(inner: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match inner.read(&mut buf[filled..])? {
            0 => break,
            read => filled += read,
        }
    }
    Ok(filled)
}

/// Rewrite a pub.dev header's version to `"00"` and refresh its checksum so the
/// `tar` crate recognizes the ustar/GNU extensions.
fn normalize_ustar_header(header: &mut [u8; 512]) {
    if &header[257..263] != b"ustar\0" || &header[263..265] == b"00" {
        return;
    }
    header[263] = b'0';
    header[264] = b'0';
    // The checksum covers the whole header with its own field read as spaces.
    let sum: u32 = header
        .iter()
        .enumerate()
        .map(|(index, &byte)| {
            if (148..156).contains(&index) {
                u32::from(b' ')
            } else {
                u32::from(byte)
            }
        })
        .sum();
    let checksum = format!("{sum:06o}");
    header[148..154].copy_from_slice(&checksum.as_bytes()[..6]);
    header[154] = 0;
    header[155] = b' ';
}

fn parse_octal(field: &[u8]) -> u64 {
    let end = field
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(field.len());
    let text = std::str::from_utf8(&field[..end]).unwrap_or_default();
    u64::from_str_radix(text.trim(), 8).unwrap_or(0)
}

pub struct Cache {
    root: PathBuf,
    offline: bool,
    http: SharedHttp,
    /// Git checkouts resolved during this run, keyed by `url\0ref`; monorepos
    /// list several packages from one repository.
    git_checkouts: Mutex<std::collections::HashMap<String, (PathBuf, String)>>,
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
            git_checkouts: Mutex::new(std::collections::HashMap::new()),
        })
    }

    pub fn with_root(root: PathBuf, offline: bool) -> Result<Self> {
        Ok(Self {
            root,
            offline,
            http: SharedHttp::default(),
            git_checkouts: Mutex::new(std::collections::HashMap::new()),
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
        self.extract_hosted_reader(name, version, host, response, expected_sha)
    }

    #[cfg(test)]
    fn extract_hosted(
        &self,
        name: &str,
        version: &str,
        host: Option<&str>,
        bytes: &[u8],
        sha: Option<&str>,
    ) -> Result<PathBuf> {
        self.extract_hosted_reader(name, version, host, bytes, sha)
    }

    /// Stream the archive through SHA-256 and gunzip straight into a temp dir,
    /// verifying the checksum before the result enters the cache.
    fn extract_hosted_reader<R: Read>(
        &self,
        name: &str,
        version: &str,
        host: Option<&str>,
        reader: R,
        expected_sha: Option<&str>,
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

        let hasher = Arc::new(Mutex::new(Sha256::new()));
        let hashing = HashingReader {
            inner: reader,
            hasher: hasher.clone(),
        };
        let result = (|| -> Result<()> {
            let mut archive =
                tar::Archive::new(UstarHeaderNormalizer::new(GzDecoder::new(hashing)));
            archive
                .unpack(&tmp)
                .with_context(|| format!("extracting archive for {name} {version}"))?;
            // Drain anything past the tar end marker so the hash covers the
            // whole response body.
            let mut remaining = archive.into_inner().into_inner().into_inner();
            std::io::copy(&mut remaining, &mut std::io::sink())
                .with_context(|| format!("reading archive for {name} {version}"))?;
            if !tmp.join("pubspec.yaml").is_file() {
                bail!("archive for {name} {version} does not contain a pubspec.yaml");
            }
            Ok(())
        })();
        if let Err(error) = result {
            let _ = fs::remove_dir_all(&tmp);
            return Err(error);
        }

        let actual = {
            let mut hasher = hasher.lock().unwrap_or_else(|e| e.into_inner());
            let digest = hasher.finalize_reset();
            digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        if let Some(expected) = expected_sha
            && !expected.eq_ignore_ascii_case(&actual)
        {
            let _ = fs::remove_dir_all(&tmp);
            bail!("checksum mismatch for {name} {version}: expected {expected}, got {actual}");
        }

        move_into_cache(&tmp, &dest, |d| d.join("pubspec.yaml").is_file())
            .with_context(|| format!("moving {name} {version} into the cache"))?;

        let hashes = self.root.join("hosted-hashes").join(host_dir(host));
        atomic_write(&hashes.join(format!("{name}-{version}.sha256")), actual)?;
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

        let cache_key = format!("{url}\u{0}{}", reference.unwrap_or(""));
        if let Some((dir, sha)) = self
            .git_checkouts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&cache_key)
            .cloned()
        {
            // Another package already cloned this repo; give the checkout a
            // name-keyed path so a later offline run can find it.
            return Ok((alias_checkout(&git_root, name, &dir, &sha), sha));
        }

        // A checkout already in the cache keyed by commit short-circuits the
        // network entirely.
        let cached = |sha: &str| -> Option<(PathBuf, String)> {
            let dir = git_root.join(format!("{name}-{sha}"));
            (dir.is_dir()
                && resolve_git_subdir(&dir, subpath, name)
                    .is_ok_and(|package| package.join("pubspec.yaml").is_file()))
            .then(|| (dir, sha.to_string()))
        };

        if let Some(reference) = reference
            && is_commit_hash(reference)
            && let Some(hit) = cached(reference)
        {
            self.git_checkouts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(cache_key, hit.clone());
            return Ok(hit);
        }

        if self.offline {
            bail!("`{name}` is a git dependency and `--offline` was given");
        }

        if let Some(reference) = reference
            && reference.starts_with('-')
        {
            bail!("invalid git reference `{reference}` for {url}");
        }
        let named_ref = reference.is_some_and(|reference| !is_hex_ref(reference));
        // Resolve an advertised ref to a commit so a cached checkout avoids a
        // clone. Commit references (full or abbreviated) are not advertised
        // ref names, and an unresolvable ref falls through to the clone.
        let target = match reference {
            Some(_) if !named_ref => None,
            Some(reference) => ls_remote(url, reference).ok(),
            None => ls_remote(url, "HEAD").ok(),
        };
        if let Some(target) = &target
            && let Some(hit) = cached(target)
        {
            self.git_checkouts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(cache_key, hit.clone());
            return Ok(hit);
        }

        let unique = unique_suffix();
        let tmp = git_root.join(format!(".tmp-{name}-{unique}"));

        // Shallow-clone a named branch or tag; arbitrary commit refs need the
        // full history to check out.
        let mut args: Vec<&str> = vec!["clone", "--quiet"];
        if named_ref {
            args.extend(["--depth", "1", "--branch"]);
            args.push(reference.expect("named refs are some"));
        }
        args.extend(["--", url]);
        let cloned = std::process::Command::new("git")
            .args(&args)
            .arg(&tmp)
            .output()
            .with_context(|| format!("running git clone for {url}"))?;
        if !cloned.status.success() {
            let _ = fs::remove_dir_all(&tmp);
            // `--branch` cannot express every ref; retry with a full clone.
            let retry = std::process::Command::new("git")
                .args(["clone", "--quiet", "--", url])
                .arg(&tmp)
                .output()
                .with_context(|| format!("running git clone for {url}"))?;
            if !retry.status.success() {
                let _ = fs::remove_dir_all(&tmp);
                bail!(
                    "git clone failed for {url}: {}",
                    String::from_utf8_lossy(&retry.stderr).trim()
                );
            }
        }

        if let Some(reference) = reference {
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
        let hit = (dest, sha);
        self.git_checkouts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(cache_key, hit.clone());
        Ok(hit)
    }
}

/// Whether `reference` could be a commit id rather than an advertised ref
/// name. Git accepts abbreviations, so anything 4-40 hex chars qualifies.
fn is_hex_ref(reference: &str) -> bool {
    (4..=40).contains(&reference.len()) && reference.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Resolve a ref (branch, tag, `HEAD`, or `refs/...`) to a commit without
/// cloning, preferring a branch over a same-named tag. An annotated tag is
/// reported twice; prefer the peeled `^{}` commit it points at.
fn ls_remote(url: &str, reference: &str) -> Result<String> {
    let output = std::process::Command::new("git")
        .args(["ls-remote", "--", url, reference])
        .output()
        .with_context(|| format!("running git ls-remote for {url}"))?;
    if !output.status.success() {
        bail!(
            "git ls-remote failed for {url}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut tag_object = None;
    let mut first = None;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(sha), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        if !is_commit_hash(sha) {
            continue;
        }
        if name == format!("refs/heads/{reference}") {
            return Ok(sha.to_string());
        }
        if name == format!("refs/tags/{reference}^{{}}") {
            return Ok(sha.to_string());
        }
        if name == format!("refs/tags/{reference}") {
            tag_object = Some(sha.to_string());
        } else if !name.ends_with("^{}") {
            first.get_or_insert_with(|| sha.to_string());
        }
    }
    tag_object
        .or(first)
        .with_context(|| format!("could not resolve `{reference}` in {url}"))
}

/// A name-keyed path for a checkout shared with another package, via a
/// best-effort directory symlink, so later offline lookups by name find it.
fn alias_checkout(git_root: &Path, name: &str, checkout: &Path, sha: &str) -> PathBuf {
    let alias = git_root.join(format!("{name}-{sha}"));
    if !alias.exists() {
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(checkout, &alias);
        #[cfg(windows)]
        let _ = std::os::windows::fs::symlink_dir(checkout, &alias);
    }
    if alias.exists() {
        alias
    } else {
        checkout.to_path_buf()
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
pub(crate) fn host_dir(url: Option<&str>) -> String {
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

    /// Rewrite every header's version to pub.dev's non-standard `"0 "` (keeping
    /// the POSIX `ustar\0` magic) and refresh the checksum. This mirrors the
    /// archives pub.dev serves and reproduces the path-truncation bug.
    fn downgrade_headers_to_pub_version(mut tar: Vec<u8>) -> Vec<u8> {
        let mut offset = 0;
        while offset + 512 <= tar.len() {
            if tar[offset..offset + 512].iter().all(|&byte| byte == 0) {
                break;
            }
            let size = {
                let field = &tar[offset + 124..offset + 136];
                let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
                u64::from_str_radix(std::str::from_utf8(&field[..end]).unwrap().trim(), 8).unwrap()
            };
            let header = &mut tar[offset..offset + 512];
            if &header[257..263] == b"ustar\0" {
                header[263] = b'0';
                header[264] = b' ';
                let sum: u32 = header
                    .iter()
                    .enumerate()
                    .map(|(i, &b)| {
                        if (148..156).contains(&i) {
                            u32::from(b' ')
                        } else {
                            u32::from(b)
                        }
                    })
                    .sum();
                let checksum = format!("{sum:06o}");
                header[148..154].copy_from_slice(&checksum.as_bytes()[..6]);
                header[154] = 0;
                header[155] = b' ';
            }
            offset += 512 + (size.div_ceil(512) as usize) * 512;
        }
        tar
    }

    #[test]
    fn extracts_archives_with_pub_dev_ustar_version() {
        // A path longer than the 100-byte `name` field forces ustar to split it
        // into `prefix` + `name`; with the invalid version it would be ignored.
        let deep_dir = format!("{}/{}", "a".repeat(60), "b".repeat(60));
        let deep_file = format!("{deep_dir}/deep_file_name.txt");
        assert!(
            deep_file.len() > 100,
            "path must exceed the ustar name field"
        );
        let pubspec = "name: demo\nversion: 1.0.0\n";

        let mut builder = tar::Builder::new(Vec::new());
        for (path, contents) in [("pubspec.yaml", pubspec), (deep_file.as_str(), "hi\n")] {
            let mut header = tar::Header::new_ustar();
            header.set_size(contents.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, path, contents.as_bytes())
                .unwrap();
        }
        let tar_bytes = downgrade_headers_to_pub_version(builder.into_inner().unwrap());

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&tar_bytes).unwrap();
        let bytes = encoder.finish().unwrap();

        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::with_root(dir.path().to_path_buf(), false).unwrap();
        let path = cache
            .extract_hosted("demo", "1.0.0", None, &bytes, None)
            .unwrap();
        assert!(path.join("pubspec.yaml").is_file());
        assert!(
            path.join(&deep_file).is_file(),
            "long path was truncated instead of reconstructed"
        );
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
