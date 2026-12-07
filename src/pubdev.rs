//! Minimal client for the pub.dev HTTP API.

use crate::pubspec::Pubspec;
use crate::version::Version;
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const DEFAULT_HOST: &str = "https://pub.dev";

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

#[derive(Clone, Debug)]
pub struct VersionInfo {
    pub version: Version,
    /// Raw pubspec JSON; parsed lazily because old versions can be malformed.
    pub pubspec: serde_json::Value,
    pub archive_url: String,
    pub archive_sha256: Option<String>,
    pub retracted: bool,
}

impl VersionInfo {
    pub fn pubspec(&self) -> Result<Pubspec> {
        Pubspec::from_value(&serde_json_to_yaml(&self.pubspec))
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
    packages: Mutex<HashMap<String, PackageInfo>>,
    searches: Mutex<HashMap<String, Vec<String>>>,
}

impl Client {
    pub fn new(offline: bool) -> Result<Self> {
        Ok(Self::with_http(offline, SharedHttp::default()))
    }

    pub fn with_http(offline: bool, http: SharedHttp) -> Self {
        Self {
            http,
            offline,
            packages: Mutex::new(HashMap::new()),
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
        if let Some(info) = self
            .packages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return Ok(info.clone());
        }
        if self.offline {
            bail!("cannot fetch `{name}` while offline");
        }
        let url = format!("{base}/api/packages/{name}");
        let body = self.get_json(&url, name, &base)?;
        let info =
            parse_package(&body).with_context(|| format!("parsing metadata for `{name}`"))?;
        self.packages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, info.clone());
        Ok(info)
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
        let body = self.get_json(&url, query, DEFAULT_HOST)?;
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

    fn get_json(&self, url: &str, subject: &str, host: &str) -> Result<serde_json::Value> {
        let response = self
            .http
            .get()?
            .get(url)
            .timeout(Duration::from_secs(60))
            .send()
            .with_context(|| format!("requesting {url}"))?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            bail!("package `{subject}` was not found on {host}");
        }
        if !status.is_success() {
            let text = response.text().unwrap_or_default();
            let snippet: String = text.chars().take(200).collect();
            bail!("{host} returned {status} for {url}: {snippet}");
        }
        response
            .json()
            .with_context(|| format!("decoding response from {url}"))
    }
}

fn parse_package(value: &serde_json::Value) -> Result<PackageInfo> {
    let name = value
        .get("name")
        .and_then(|v| v.as_str())
        .context("missing package name")?
        .to_string();
    let Some(versions) = value.get("versions").and_then(|v| v.as_array()) else {
        // The API returns a lighter object when only the latest version exists.
        bail!("package `{name}` has no versions");
    };
    let mut parsed = Vec::with_capacity(versions.len());
    for entry in versions {
        let Some(version_text) = entry.get("version").and_then(|v| v.as_str()) else {
            continue;
        };
        let version = Version::parse(version_text)?;
        let Some(pubspec_value) = entry.get("pubspec") else {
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
        parsed.push(VersionInfo {
            version,
            pubspec: pubspec_value.clone(),
            archive_url,
            archive_sha256,
            retracted,
        });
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

/// serde_json::Value -> serde_norway::Value so Pubspec can parse JSON pubspecs.
fn serde_json_to_yaml(value: &serde_json::Value) -> serde_norway::Value {
    match value {
        serde_json::Value::Null => serde_norway::Value::Null,
        serde_json::Value::Bool(b) => serde_norway::Value::Bool(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                serde_norway::Value::Number(i.into())
            } else if let Some(u) = n.as_u64() {
                serde_norway::Value::Number(u.into())
            } else {
                serde_norway::Value::Number(serde_norway::Number::from(n.as_f64().unwrap_or(0.0)))
            }
        }
        serde_json::Value::String(s) => serde_norway::Value::String(s.clone()),
        serde_json::Value::Array(items) => {
            serde_norway::Value::Sequence(items.iter().map(serde_json_to_yaml).collect())
        }
        serde_json::Value::Object(map) => {
            let mut out = serde_norway::Mapping::new();
            for (k, v) in map {
                out.insert(
                    serde_norway::Value::String(k.clone()),
                    serde_json_to_yaml(v),
                );
            }
            serde_norway::Value::Mapping(out)
        }
    }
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
        let info = parse_package(&value).unwrap();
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
