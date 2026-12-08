//! Minimal client for the pub.dev HTTP API.

use crate::pubspec::Pubspec;
use crate::version::{Version, VersionConstraint};
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

pub const DEFAULT_HOST: &str = "https://pub.dev";

/// Flux's own metadata cache, kept out of `$PUB_CACHE` so pub's files stay
/// untouched: `$XDG_CACHE_HOME/flux` or the platform cache directory.
pub fn default_metadata_cache() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::home_dir().map(|home| {
                if cfg!(target_os = "macos") {
                    home.join("Library/Caches")
                } else {
                    home.join(".cache")
                }
            })
        })?;
    Some(base.join("flux"))
}

/// Normalize a hosted URL so the default pub.dev host maps to `None`.
pub fn normalize_host(url: Option<&str>) -> Option<String> {
    match url.map(|u| u.trim_end_matches('/')) {
        None | Some("") | Some(DEFAULT_HOST) => None,
        Some(other) => Some(other.to_string()),
    }
}

/// Lazily-initialized, shareable HTTP client so offline commands never initialize TLS.
#[derive(Clone, Default)]
pub struct SharedHttp(Arc<Mutex<Option<reqwest::blocking::Client>>>);

impl SharedHttp {
    pub fn get(&self) -> Result<reqwest::blocking::Client> {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(client) = guard.as_ref() {
            return Ok(client.clone());
        }
        let client = reqwest::blocking::Client::builder()
            .user_agent(concat!(
                "flux/",
                env!("CARGO_PKG_VERSION"),
                " (native pub client)"
            ))
            .timeout(Duration::from_secs(120))
            .build()
            .context("building HTTP client")?;
        *guard = Some(client.clone());
        Ok(client)
    }
}

/// A hosted package's pubspec kept as raw JSON and parsed on demand: pub.dev
/// metadata carries the pubspec of every historical version, but resolution
/// only ever inspects a few.
#[derive(Debug)]
pub struct LazyPubspec {
    raw: serde_json::Value,
    environment_sdk: Option<VersionConstraint>,
    environment_flutter: Option<VersionConstraint>,
    parsed: OnceLock<Arc<Pubspec>>,
}

impl LazyPubspec {
    /// Build from raw pubspec JSON; exposed for tests and tooling.
    pub fn from_json(raw: serde_json::Value) -> Result<Self> {
        Self::new(raw)
    }

    fn new(raw: serde_json::Value) -> Result<Self> {
        let (environment_sdk, environment_flutter) = crate::pubspec::json_environment(&raw)?;
        Ok(Self {
            raw,
            environment_sdk,
            environment_flutter,
            parsed: OnceLock::new(),
        })
    }

    /// The `environment` constraints, available without a full parse.
    pub fn environment(&self) -> (Option<&VersionConstraint>, Option<&VersionConstraint>) {
        (
            self.environment_sdk.as_ref(),
            self.environment_flutter.as_ref(),
        )
    }

    /// Parse the full pubspec; the result is cached across clones.
    pub fn parse(&self) -> Result<Pubspec> {
        if let Some(parsed) = self.parsed.get() {
            return Ok((**parsed).clone());
        }
        let parsed = Arc::new(Pubspec::from_json(&self.raw)?);
        let _ = self.parsed.set(parsed.clone());
        Ok((*parsed).clone())
    }
}

#[derive(Clone, Debug)]
pub struct VersionInfo {
    pub version: Version,
    /// The version's pubspec, parsed on demand.
    pub lazy: Arc<LazyPubspec>,
    pub archive_url: String,
    pub archive_sha256: Option<String>,
    pub retracted: bool,
}

impl VersionInfo {
    pub fn pubspec(&self) -> Result<Pubspec> {
        self.lazy.parse()
    }

    /// The environment constraints, without parsing the full pubspec.
    pub fn environment(&self) -> (Option<&VersionConstraint>, Option<&VersionConstraint>) {
        self.lazy.environment()
    }
}

#[derive(Clone, Debug)]
pub struct PackageInfo {
    pub name: String,
    pub description: Option<String>,
    pub homepage: Option<String>,
    pub repository: Option<String>,
    pub versions: Vec<VersionInfo>,
}

impl PackageInfo {
    /// Newest usable version: prefers non-retracted stable, then non-retracted, then any.
    pub fn latest(&self) -> Option<&VersionInfo> {
        self.versions
            .iter()
            .find(|v| !v.retracted && !v.version.is_prerelease())
            .or_else(|| self.versions.iter().find(|v| !v.retracted))
            .or_else(|| self.versions.first())
    }
}

pub struct Client {
    http: SharedHttp,
    offline: bool,
    /// Flux's metadata cache root; files live under `<root>/<host>/<name>.json`.
    cache_root: Option<PathBuf>,
    packages: Mutex<HashMap<String, CacheEntry>>,
    package_ready: Condvar,
    searches: Mutex<HashMap<String, Vec<String>>>,
}

enum CacheEntry {
    /// Another thread is already fetching this package.
    Pending,
    Ready(PackageInfo),
}

/// A decoded metadata response plus the hints needed to cache it.
struct FetchedBody {
    body: serde_json::Value,
    etag: Option<String>,
    /// False when the server forbids storing the response (`no-store`).
    storable: bool,
}

/// On-disk metadata record: the raw response plus its ETag for conditional GETs.
#[derive(serde::Serialize, serde::Deserialize)]
struct DiskRecord {
    #[serde(default)]
    etag: Option<String>,
    body: serde_json::Value,
}

impl Client {
    pub fn new(offline: bool) -> Result<Self> {
        Ok(Self::with_http(offline, SharedHttp::default()))
    }

    pub fn with_http(offline: bool, http: SharedHttp) -> Self {
        Self::with_http_and_root(offline, http, None)
    }

    /// A client that also persists package metadata under `cache_root`.
    pub fn with_http_and_root(
        offline: bool,
        http: SharedHttp,
        cache_root: Option<PathBuf>,
    ) -> Self {
        Self {
            http,
            offline,
            cache_root,
            packages: Mutex::new(HashMap::new()),
            package_ready: Condvar::new(),
            searches: Mutex::new(HashMap::new()),
        }
    }

    pub fn package_info(&self, name: &str, host: Option<&str>) -> Result<PackageInfo> {
        crate::pubspec::validate_package_name(name)?;
        let base = host
            .unwrap_or(DEFAULT_HOST)
            .trim_end_matches('/')
            .to_string();
        let key = format!("{base}/{name}");
        // Claim the fetch, or wait for the thread that already holds it.
        {
            let mut guard = self.packages.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                match guard.get(&key) {
                    Some(CacheEntry::Ready(info)) => return Ok(info.clone()),
                    Some(CacheEntry::Pending) => {
                        guard = self
                            .package_ready
                            .wait(guard)
                            .unwrap_or_else(|e| e.into_inner());
                    }
                    None => {
                        guard.insert(key.clone(), CacheEntry::Pending);
                        break;
                    }
                }
            }
        }
        let result = self.fetch_package(name, &base, host);
        {
            let mut guard = self.packages.lock().unwrap_or_else(|e| e.into_inner());
            match &result {
                Ok(info) => {
                    guard.insert(key, CacheEntry::Ready(info.clone()));
                }
                Err(_) => {
                    guard.remove(&key);
                }
            }
        }
        self.package_ready.notify_all();
        result
    }

    /// Fetch several packages' metadata concurrently. Best-effort: failures are
    /// ignored and retried by the next `package_info` call.
    pub fn prefetch(&self, packages: &[(String, Option<String>)]) {
        if self.offline || packages.len() < 2 {
            return;
        }
        let workers = packages.len().min(crate::MAX_CONCURRENT_REQUESTS);
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some((name, host)) = packages.get(index) else {
                            break;
                        };
                        let _ = self.package_info(name, host.as_deref());
                    }
                });
            }
        });
    }

    pub fn search(&self, query: &str) -> Result<Vec<String>> {
        if let Some(names) = self
            .searches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(query)
        {
            return Ok(names.clone());
        }
        if self.offline {
            bail!("cannot search while offline");
        }
        let url = search_url(query)?;
        let body = self.get_json(&url, query, DEFAULT_HOST, None)?.body;
        let packages = body
            .get("packages")
            .and_then(|v| v.as_array())
            .context("unexpected search response")?;
        let names = packages
            .iter()
            .filter_map(|p| p.get("package").and_then(|v| v.as_str()))
            .map(str::to_string)
            .collect::<Vec<_>>();
        self.searches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(query.to_string(), names.clone());
        Ok(names)
    }

    fn fetch_package(&self, name: &str, base: &str, host: Option<&str>) -> Result<PackageInfo> {
        let disk = self.disk_path(name, host);
        if self.offline {
            // Serve the on-disk metadata cache when offline if it exists.
            if let Some(body) = disk.as_deref().and_then(read_disk_body) {
                return parse_package(body)
                    .with_context(|| format!("parsing cached metadata for `{name}`"));
            }
            bail!("cannot fetch `{name}` while offline");
        }
        let url = format!("{base}/api/packages/{name}");
        let fetched = self.get_json(&url, name, base, disk.as_deref())?;
        // Validate before this response can replace a good cached record.
        let info = parse_package(fetched.body.clone())
            .with_context(|| format!("parsing metadata for `{name}`"))?;
        if fetched.storable
            && let Some(path) = disk.as_deref()
        {
            let record = DiskRecord {
                etag: fetched.etag,
                body: fetched.body,
            };
            write_disk_record(path, &record);
        }
        Ok(info)
    }

    /// `<cache root>/<host>/<name>-versions.json`.
    fn disk_path(&self, name: &str, host: Option<&str>) -> Option<PathBuf> {
        self.cache_root.as_ref().map(|root| {
            root.join(crate::cache::host_dir(host))
                .join(format!("{name}-versions.json"))
        })
    }

    fn get_json(
        &self,
        url: &str,
        subject: &str,
        host: &str,
        disk: Option<&Path>,
    ) -> Result<FetchedBody> {
        let record = disk.and_then(read_disk_record);
        let mut request = self
            .http
            .get()?
            .get(url)
            .header("Accept", "application/vnd.pub.v2+json")
            .timeout(Duration::from_secs(60));
        if let Some(etag) = record.as_ref().and_then(|r| r.etag.as_deref()) {
            request = request.header("If-None-Match", etag);
        }
        let response = request
            .send()
            .with_context(|| format!("requesting {url}"))?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_MODIFIED {
            let record = record.with_context(|| {
                format!("{host} returned 304 for {url} but no cached copy exists")
            })?;
            return Ok(FetchedBody {
                body: record.body,
                etag: record.etag,
                storable: false,
            });
        }
        if status == reqwest::StatusCode::NOT_FOUND {
            bail!("package `{subject}` was not found on {host}");
        }
        if !status.is_success() {
            let text = response.text().unwrap_or_default();
            let snippet: String = text.chars().take(200).collect();
            bail!("{host} returned {status} for {url}: {snippet}");
        }
        let etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        // RFC 9111: `no-store` forbids persisting this response. Check every
        // Cache-Control field, since a later one can add the directive.
        let storable = !response
            .headers()
            .get_all(reqwest::header::CACHE_CONTROL)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .any(|value| value.to_ascii_lowercase().contains("no-store"));
        let body: serde_json::Value = response
            .json()
            .with_context(|| format!("decoding response from {url}"))?;
        Ok(FetchedBody {
            body,
            etag,
            storable,
        })
    }
}

fn read_disk_record(path: &Path) -> Option<DiskRecord> {
    let text = std::fs::read(path).ok()?;
    serde_json::from_slice(&text).ok()
}

fn read_disk_body(path: &Path) -> Option<serde_json::Value> {
    read_disk_record(path).map(|record| record.body)
}

fn write_disk_record(path: &Path, record: &DiskRecord) {
    if let Ok(text) = serde_json::to_vec(record) {
        let _ = crate::cache::atomic_write(path, text);
    }
}

fn parse_package(mut value: serde_json::Value) -> Result<PackageInfo> {
    let name = value
        .get("name")
        .and_then(|v| v.as_str())
        .context("missing package name")?
        .to_string();
    let Some(versions) = value.get_mut("versions").and_then(|v| v.as_array_mut()) else {
        // The API returns a lighter object when only the latest version exists.
        bail!("package `{name}` has no versions");
    };
    let mut parsed = Vec::with_capacity(versions.len());
    let mut first_error: Option<anyhow::Error> = None;
    for entry in versions.iter_mut() {
        let Some(version_text) = entry.get("version").and_then(|v| v.as_str()) else {
            continue;
        };
        let version = Version::parse(version_text)?;
        // Take the pubspec out of the DOM instead of cloning it.
        let Some(pubspec_value) = entry.as_object_mut().and_then(|o| o.remove("pubspec")) else {
            continue;
        };
        let archive_url = entry
            .get("archive_url")
            .and_then(|v| v.as_str())
            .with_context(|| format!("missing archive_url for {name} {version}"))?
            .to_string();
        let archive_sha256 = entry
            .get("archive_sha256")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let retracted = entry
            .get("retracted")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        // Skip versions whose environment cannot even be parsed; the solver
        // could never select them, but keep the reason in case none is usable.
        let lazy = match LazyPubspec::new(pubspec_value) {
            Ok(lazy) => lazy,
            Err(error) => {
                first_error.get_or_insert(error);
                continue;
            }
        };
        parsed.push(VersionInfo {
            version,
            lazy: Arc::new(lazy),
            archive_url,
            archive_sha256,
            retracted,
        });
    }
    if parsed.is_empty()
        && let Some(error) = first_error
    {
        return Err(error.context(format!("no usable versions of `{name}`")));
    }
    parsed.sort_by(|a, b| b.version.cmp(&a.version));
    let first = value.get("latest").cloned();
    Ok(PackageInfo {
        name,
        description: first
            .as_ref()
            .and_then(|latest| latest.get("pubspec"))
            .and_then(|pubspec| pubspec.get("description"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| {
                value
                    .get("description")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            }),
        homepage: first.as_ref().and_then(|v| {
            v.get("pubspec")
                .and_then(|p| p.get("homepage"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        }),
        repository: first.as_ref().and_then(|v| {
            v.get("pubspec")
                .and_then(|p| p.get("repository"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        }),
        versions: parsed,
    })
}

fn search_url(query: &str) -> Result<String> {
    let url = url::Url::parse_with_params(&format!("{DEFAULT_HOST}/api/search"), &[("q", query)])
        .context("building search URL")?;
    Ok(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{
      "name": "demo",
      "latest": {"version": "2.0.0", "pubspec": {"name": "demo", "version": "2.0.0"}},
      "versions": [
        {"version": "1.0.0", "pubspec": {"name": "demo", "version": "1.0.0", "environment": {"sdk": "^3.0.0"}, "dependencies": {"http": "^1.0.0"}}, "archive_url": "https://pub.dev/api/archives/demo-1.0.0.tar.gz", "archive_sha256": "aa"},
        {"version": "2.0.0", "pubspec": {"name": "demo", "version": "2.0.0", "environment": {"sdk": "^3.4.0"}}, "archive_url": "https://pub.dev/api/archives/demo-2.0.0.tar.gz", "archive_sha256": "bb"}
      ]
    }"#;

    #[test]
    fn parses_package_metadata() {
        let value: serde_json::Value = serde_json::from_str(FIXTURE).unwrap();
        let info = parse_package(value).unwrap();
        assert_eq!(info.name, "demo");
        assert_eq!(info.versions.len(), 2);
        assert_eq!(info.latest().unwrap().version.to_string(), "2.0.0");
        assert_eq!(
            info.versions[1].pubspec().unwrap().dependencies["http"]
                .constraint_text
                .as_deref(),
            Some("^1.0.0")
        );
        assert_eq!(info.versions[0].archive_sha256.as_deref(), Some("bb"));
    }

    #[test]
    fn persists_metadata_and_sends_conditional_requests() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::sync::mpsc;

        let body = serde_json::json!({
            "name": "demo",
            "versions": [{
                "version": "1.0.0",
                "pubspec": {
                    "name": "demo",
                    "version": "1.0.0",
                    "environment": {"sdk": "^3.0.0"}
                },
                "archive_url": "https://example.com/demo-1.0.0.tar.gz"
            }]
        });
        let body = serde_json::to_string(&body).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let (tx, rx) = mpsc::channel::<Option<String>>();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut if_none_match = None;
                let mut line = String::new();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 {
                        break;
                    }
                    let trimmed = line.trim_end();
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some(value) = trimmed
                        .to_ascii_lowercase()
                        .strip_prefix("if-none-match:")
                        .map(str::to_string)
                    {
                        if_none_match = Some(value.trim().to_string());
                    }
                }
                tx.send(if_none_match.clone()).unwrap();
                if if_none_match.is_some() {
                    write!(
                        stream,
                        "HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .unwrap();
                } else {
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .unwrap();
                }
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let client = Client::with_http_and_root(
            false,
            SharedHttp::default(),
            Some(dir.path().to_path_buf()),
        );
        let info = client.package_info("demo", Some(&base)).unwrap();
        assert_eq!(info.versions.len(), 1);
        // A fresh client with the same cache dir revalidates with the stored ETag.
        let client = Client::with_http_and_root(
            false,
            SharedHttp::default(),
            Some(dir.path().to_path_buf()),
        );
        let info = client.package_info("demo", Some(&base)).unwrap();
        assert_eq!(info.versions.len(), 1);

        let first = rx.recv().unwrap();
        let second = rx.recv().unwrap();
        server.join().unwrap();
        assert_eq!(first, None, "first request must be unconditional");
        assert_eq!(second.as_deref(), Some("\"v1\""));
        let host_dir = dir
            .path()
            .join(crate::cache::host_dir(Some(&base)))
            .join("demo-versions.json");
        assert!(host_dir.is_file(), "metadata cache missing at {host_dir:?}");
    }

    #[test]
    fn encodes_queries() {
        assert_eq!(
            search_url("http client").unwrap(),
            "https://pub.dev/api/search?q=http+client"
        );
        assert_eq!(
            search_url("a/b").unwrap(),
            "https://pub.dev/api/search?q=a%2Fb"
        );
    }

    #[test]
    fn normalizes_hosts() {
        assert_eq!(normalize_host(None), None);
        assert_eq!(normalize_host(Some("https://pub.dev")), None);
        assert_eq!(normalize_host(Some("https://pub.dev/")), None);
        assert_eq!(
            normalize_host(Some("https://my.pub/")).as_deref(),
            Some("https://my.pub")
        );
    }
}
