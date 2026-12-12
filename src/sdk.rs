//! Locating the Flutter/Dart SDK and its bundled packages.

use crate::pubspec::Pubspec;
use crate::version::{Comparator, Version, VersionConstraint};
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

fn read_locked<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|e| e.into_inner())
}

fn write_locked<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Debug)]
pub struct SdkPackage {
    pub name: String,
    pub root: PathBuf,
    pub pubspec: Pubspec,
}

#[derive(Debug)]
pub struct Sdk {
    pub flutter_root: Option<PathBuf>,
    pub dart_version: Version,
    pub flutter_version: Option<Version>,
    /// Package discovery runs on first use: most commands only need the
    /// version numbers, and scanning the SDK costs a directory walk.
    discovery: RwLock<Option<Discovery>>,
    /// Pubspecs parsed so far, keyed by package directory.
    parsed: RwLock<BTreeMap<PathBuf, Arc<SdkPackage>>>,
}

/// SDK package directories in discovery order (`packages/` before
/// `bin/cache/pkg`), discovered without parsing pubspecs.
#[derive(Debug, Default)]
struct Discovery {
    package_roots: Vec<PathBuf>,
    /// Directory basename → indices into `package_roots`.
    by_dir_name: BTreeMap<String, Vec<usize>>,
}

impl Sdk {
    pub fn detect() -> Result<Self> {
        if let Some(root) = flutter_root_from_env()
            && root.join("packages").is_dir()
        {
            return Self::from_flutter_root(&root);
        }
        if let Some(root) = find_flutter_root()? {
            return Self::from_flutter_root(&root);
        }
        Self::from_dart_sdk()
    }

    pub fn from_flutter_root(root: &Path) -> Result<Self> {
        let dart_version = read_flutter_dart_version(root).with_context(|| {
            format!(
                "could not read the bundled Dart version from {}",
                root.join("bin/cache/dart-sdk/version").display()
            )
        })?;
        let flutter_version = read_flutter_version(root);
        Ok(Self {
            flutter_root: Some(root.to_path_buf()),
            dart_version,
            flutter_version,
            discovery: RwLock::new(None),
            parsed: RwLock::new(BTreeMap::new()),
        })
    }

    fn from_dart_sdk() -> Result<Self> {
        let dart = find_on_path("dart")
            .context("could not find Flutter or Dart on PATH (set FLUTTER_ROOT)")?;
        let dart = dart.canonicalize().unwrap_or(dart);
        let root = dart
            .parent()
            .and_then(Path::parent)
            .context("unexpected dart executable layout")?;
        let dart_version = read_standalone_dart_version(root)
            .with_context(|| format!("could not read the Dart version from {}", root.display()))?;
        Ok(Self::dart_only(dart_version))
    }

    pub(crate) fn dart_only(dart_version: Version) -> Self {
        Self {
            flutter_root: None,
            dart_version,
            flutter_version: None,
            discovery: RwLock::new(Some(Discovery::default())),
            parsed: RwLock::new(BTreeMap::new()),
        }
    }

    /// Scan the Flutter root's package directories once, without parsing any
    /// pubspec. Keep every root: two directories can share a basename.
    fn ensure_discovery(&self) {
        if read_locked(&self.discovery).is_some() {
            return;
        }
        let mut guard = write_locked(&self.discovery);
        if guard.is_some() {
            return;
        }
        let mut discovery = Discovery::default();
        if let Some(root) = &self.flutter_root {
            for dir in [root.join("packages"), root.join("bin/cache/pkg")] {
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let pkg_root = entry.path();
                    if !pkg_root.join("pubspec.yaml").is_file() {
                        continue;
                    }
                    if let Some(name) = pkg_root.file_name().and_then(|name| name.to_str()) {
                        discovery
                            .by_dir_name
                            .entry(name.to_string())
                            .or_default()
                            .push(discovery.package_roots.len());
                        discovery.package_roots.push(pkg_root);
                    }
                }
            }
        }
        *guard = Some(discovery);
    }

    /// Whether at least one discovered package has a parseable pubspec. This
    /// parses on demand, so it is only used when the Flutter version is unknown.
    pub fn has_loadable_packages(&self) -> bool {
        if !read_locked(&self.parsed).is_empty() {
            return true;
        }
        self.ensure_discovery();
        let discovery = read_locked(&self.discovery);
        discovery
            .as_ref()
            .is_some_and(|d| d.package_roots.iter().any(|root| self.load(root).is_some()))
    }

    pub fn package(&self, name: &str) -> Option<Arc<SdkPackage>> {
        self.ensure_discovery();
        let discovery = read_locked(&self.discovery);
        let discovery = discovery.as_ref()?;
        // Candidate order follows discovery (directory-name matches first),
        // never lookup history, so the same root always wins.
        let ordered = discovery
            .by_dir_name
            .get(name)
            .into_iter()
            .flatten()
            .map(|&index| &discovery.package_roots[index])
            .chain(discovery.package_roots.iter());
        for root in ordered {
            if let Some(package) = self.load(root)
                && package.name == name
            {
                return Some(package);
            }
        }
        None
    }

    fn load(&self, root: &Path) -> Option<Arc<SdkPackage>> {
        if let Some(package) = read_locked(&self.parsed).get(root) {
            return Some(package.clone());
        }
        let (pubspec, _) = Pubspec::load(&root.join("pubspec.yaml")).ok()?;
        let package = Arc::new(SdkPackage {
            name: pubspec.name.clone(),
            root: root.to_path_buf(),
            pubspec,
        });
        write_locked(&self.parsed).insert(root.to_path_buf(), package.clone());
        Some(package)
    }

    /// Whether a dependency's `environment` constraints accept this SDK.
    pub fn supports(&self, pubspec: &Pubspec) -> bool {
        self.supports_constraints(
            pubspec.environment_sdk.as_ref(),
            pubspec.environment_flutter.as_ref(),
        )
    }

    /// Whether raw `environment` constraints accept this SDK.
    pub fn supports_constraints(
        &self,
        sdk: Option<&VersionConstraint>,
        flutter: Option<&VersionConstraint>,
    ) -> bool {
        let dart = self.effective_dart_constraint(sdk);
        if !dart.allows(&self.dart_version) {
            return false;
        }
        let Some(constraint) = flutter else {
            return true;
        };
        let flutter = self.effective_flutter_constraint(constraint, false, sdk);
        match &self.flutter_version {
            Some(version) => flutter.allows(version),
            None => false,
        }
    }

    /// Pub's interpretation of `environment.sdk`, including the Dart 3
    /// null-safety compatibility rule and the historical default upper bound.
    pub fn effective_dart_constraint(
        &self,
        constraint: Option<&VersionConstraint>,
    ) -> VersionConstraint {
        let Some(constraint) = constraint else {
            return VersionConstraint::parse("<2.0.0").expect("valid constraint");
        };
        let bounds = constraint.bounds();
        let language = language_version(constraint);
        let mut comparators = Vec::new();
        if let Some((version, inclusive)) = bounds.lower {
            comparators.push(if inclusive {
                Comparator::Gte(version)
            } else {
                Comparator::Gt(version)
            });
        }
        let mut upper = bounds.upper;
        if self.dart_version.major >= 3
            && language >= (2, 12)
            && upper.as_ref().is_some_and(|(version, inclusive)| {
                !*inclusive && version.major == 3 && version.minor == 0 && version.patch == 0
            })
        {
            upper = Some((Version::new(4, 0, 0), false));
        }
        if let Some((version, inclusive)) = upper {
            comparators.push(if inclusive {
                Comparator::Lte(version)
            } else {
                Comparator::Lt(version)
            });
        }
        VersionConstraint::from_comparators(comparators)
    }

    /// Pub ignores Flutter upper bounds for dependencies; roots at language
    /// version 3.9+ keep theirs.
    pub fn effective_flutter_constraint(
        &self,
        constraint: &VersionConstraint,
        is_root: bool,
        dart_constraint: Option<&VersionConstraint>,
    ) -> VersionConstraint {
        let bounds = constraint.bounds();
        let language = dart_constraint.map(language_version).unwrap_or((2, 7));
        let keep_upper = is_root && language >= (3, 9);
        let mut comparators = Vec::new();
        if let Some((version, inclusive)) = bounds.lower {
            comparators.push(if inclusive {
                Comparator::Gte(version)
            } else {
                Comparator::Gt(version)
            });
        }
        if keep_upper && let Some((version, inclusive)) = bounds.upper {
            comparators.push(if inclusive {
                Comparator::Lte(version)
            } else {
                Comparator::Lt(version)
            });
        }
        VersionConstraint::from_comparators(comparators)
    }
}

fn language_version(constraint: &VersionConstraint) -> (u64, u64) {
    match constraint.bounds().lower {
        Some((version, _)) => (version.major, version.minor),
        None => (2, 7),
    }
}

/// A Flutter checkout keeps the Dart version in its bundled SDK, never in the
/// Flutter root's own `version` file.
fn read_flutter_dart_version(root: &Path) -> Result<Version> {
    let text = std::fs::read_to_string(root.join("bin/cache/dart-sdk/version"))?;
    Version::parse(text.trim())
}

/// A standalone Dart SDK keeps `version` at its root.
fn read_standalone_dart_version(root: &Path) -> Result<Version> {
    let text = std::fs::read_to_string(root.join("version"))?;
    Version::parse(text.trim())
}

fn read_flutter_version(root: &Path) -> Option<Version> {
    let json_path = root.join("bin/cache/flutter.version.json");
    if let Ok(text) = std::fs::read_to_string(&json_path)
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
        && let Some(text) = value.get("frameworkVersion").and_then(|v| v.as_str())
    {
        return Version::parse(text).ok();
    }
    let version_path = root.join("version");
    let text = std::fs::read_to_string(version_path).ok()?;
    Version::parse(text.trim()).ok()
}

fn flutter_root_from_env() -> Option<PathBuf> {
    std::env::var_os("FLUTTER_ROOT")
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
}

pub(crate) fn find_flutter_executable() -> Option<PathBuf> {
    let executable = if cfg!(windows) {
        "flutter.bat"
    } else {
        "flutter"
    };
    flutter_root_from_env()
        .map(|root| root.join("bin").join(executable))
        .filter(|path| path.is_file())
        .or_else(|| find_on_path("flutter"))
}

fn find_flutter_root() -> Result<Option<PathBuf>> {
    let Some(flutter) = find_on_path("flutter") else {
        return Ok(None);
    };
    let flutter = flutter.canonicalize().unwrap_or(flutter);
    let Some(bin) = flutter.parent() else {
        return Ok(None);
    };
    if bin.file_name().is_some_and(|n| n == "bin") {
        return Ok(bin.parent().map(Path::to_path_buf));
    }
    bail!(
        "unexpected flutter executable layout: {}",
        flutter.display()
    )
}

fn find_on_path(exe: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    #[cfg(windows)]
    let candidates = [
        format!("{exe}.bat"),
        format!("{exe}.cmd"),
        format!("{exe}.exe"),
        exe.to_string(),
    ];
    #[cfg(not(windows))]
    let candidates = [exe];

    for dir in std::env::split_paths(&paths) {
        for name in &candidates {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_flutter_root() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("bin/cache/dart-sdk")).unwrap();
        std::fs::write(root.join("bin/cache/dart-sdk/version"), "3.14.2\n").unwrap();
        std::fs::write(
            root.join("bin/cache/flutter.version.json"),
            r#"{"frameworkVersion":"3.50.2"}"#,
        )
        .unwrap();
        for (rel, name, env) in [
            ("packages/flutter", "flutter", "sdk: ^3.13.0-0"),
            ("packages/flutter_test", "flutter_test", "sdk: ^3.13.0-0"),
        ] {
            std::fs::create_dir_all(root.join(rel)).unwrap();
            std::fs::write(
                root.join(rel).join("pubspec.yaml"),
                format!("name: {name}\nenvironment:\n  {env}\n"),
            )
            .unwrap();
        }
        std::fs::create_dir_all(root.join("bin/cache/pkg/sky_engine")).unwrap();
        std::fs::write(
            root.join("bin/cache/pkg/sky_engine/pubspec.yaml"),
            "name: sky_engine\nenvironment:\n  sdk: ^3.13.0-0\n",
        )
        .unwrap();
        dir
    }

    #[test]
    fn reads_flutter_sdk() {
        let dir = fake_flutter_root();
        let sdk = Sdk::from_flutter_root(dir.path()).unwrap();
        assert_eq!(sdk.dart_version.to_string(), "3.14.2");
        assert_eq!(sdk.flutter_version.as_ref().unwrap().to_string(), "3.50.2");
        assert!(sdk.package("flutter").is_some());
        assert!(sdk.package("sky_engine").is_some());
        assert!(sdk.package("flutter_test").is_some());
    }

    #[test]
    fn flutter_dart_version_never_uses_the_flutter_release() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("bin/cache")).unwrap();
        std::fs::write(root.join("version"), "3.50.2\n").unwrap();
        assert!(Sdk::from_flutter_root(root).is_err());
    }

    #[test]
    fn filters_by_sdk_constraints() {
        let dir = fake_flutter_root();
        let sdk = Sdk::from_flutter_root(dir.path()).unwrap();
        let spec =
            Pubspec::parse("name: ok\nenvironment:\n  sdk: ^3.13.0\n  flutter: '>=3.47.0'\n")
                .unwrap();
        assert!(sdk.supports(&spec));

        let spec = Pubspec::parse("name: too_new\nenvironment:\n  sdk: ^4.0.0\n").unwrap();
        assert!(!sdk.supports(&spec));

        let spec =
            Pubspec::parse("name: flutter_too_new\nenvironment:\n  flutter: '>=4.0.0'\n").unwrap();
        assert!(!sdk.supports(&spec));
    }

    #[test]
    fn discovery_is_memoized_after_first_use() {
        let dir = fake_flutter_root();
        let sdk = Sdk::from_flutter_root(dir.path()).unwrap();
        assert!(sdk.package("flutter").is_some());

        // Discovery already ran, so a package added afterwards is not seen.
        let late = dir.path().join("packages/late");
        std::fs::create_dir_all(&late).unwrap();
        std::fs::write(late.join("pubspec.yaml"), "name: late\n").unwrap();
        assert!(sdk.package("late").is_none());
    }
}
