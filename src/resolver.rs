//! Dependency resolution, built on the PubGrub algorithm.

use crate::pubspec::{DepKind, Dependency, Pubspec, Source};
use crate::sdk::Sdk;
use crate::version::{Bounds, Comparator, Version, VersionConstraint};
use anyhow::{Context, Result, bail};
use pubgrub::{
    DefaultStringReporter, Dependencies, DependencyConstraints, DependencyProvider,
    PackageResolutionStatistics, PubGrubError, Ranges, Reporter, resolve,
};
use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

const ROOT: &str = "<root>";

#[derive(Clone, Debug)]
pub struct Candidate {
    pub version: Version,
    pub pubspec: Pubspec,
    pub source: Source,
    /// Directory of the package contents, when already available locally.
    pub dir: Option<PathBuf>,
    pub archive_url: Option<String>,
    pub archive_sha256: Option<String>,
    pub retracted: bool,
    pub resolved_ref: Option<String>,
}

pub trait Provider {
    fn hosted(&mut self, name: &str, host: Option<&str>) -> Result<Vec<Candidate>>;
    fn path(&mut self, name: &str, path: &Path) -> Result<Candidate>;
    fn git(
        &mut self,
        name: &str,
        url: &str,
        reference: Option<&str>,
        path: Option<&str>,
    ) -> Result<Candidate>;
}

#[derive(Clone, Debug)]
pub struct ResolvedPackage {
    pub name: String,
    pub version: Version,
    pub source: Source,
    pub pubspec: Pubspec,
    pub label: &'static str,
    pub dir: Option<PathBuf>,
    pub archive_url: Option<String>,
    pub archive_sha256: Option<String>,
    pub resolved_ref: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LockedGit {
    pub url: String,
    pub reference: Option<String>,
    pub path: Option<String>,
    pub resolved_ref: String,
}

#[derive(Clone, Debug, Default)]
pub struct LockedPackages {
    pub versions: BTreeMap<String, Version>,
    pub git: BTreeMap<String, LockedGit>,
}

#[derive(Clone, Debug)]
pub struct Resolution {
    pub packages: BTreeMap<String, ResolvedPackage>,
    pub sdks: ResolvedSdks,
}

#[derive(Clone, Debug, Default)]
pub struct ResolvedSdks {
    pub dart: Option<String>,
    pub flutter: Option<String>,
}

#[derive(Debug)]
struct ProviderError(anyhow::Error);

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for ProviderError {}

impl From<anyhow::Error> for ProviderError {
    fn from(error: anyhow::Error) -> Self {
        Self(error)
    }
}

struct PubGrubProvider<'a, P: Provider> {
    provider: RefCell<&'a mut P>,
    sdk: &'a Sdk,
    root: Pubspec,
    root_dir: PathBuf,
    overrides: BTreeMap<String, Dependency>,
    sources: RefCell<BTreeMap<String, Source>>,
    root_sources: RefCell<BTreeMap<String, Source>>,
    candidates: RefCell<BTreeMap<(String, Source), Vec<Candidate>>>,
    chosen: RefCell<BTreeMap<(String, Version), Candidate>>,
    root_deps: RefCell<DependencyConstraints<String, Ranges<Version>>>,
    locked: LockedPackages,
}

impl<'a, P: Provider> PubGrubProvider<'a, P> {
    fn prepare_root(&self) -> Result<()> {
        let mut deps = Vec::new();
        for (name, dep) in &self.root.dependencies {
            deps.push(self.register(name, dep, Some(&self.root_dir), true)?);
        }
        for (name, dep) in &self.root.dev_dependencies {
            if self.root.dependencies.contains_key(name) {
                bail!("`{name}` cannot appear in both `dependencies` and `dev_dependencies`");
            }
            deps.push(self.register(name, dep, Some(&self.root_dir), true)?);
        }
        *self.root_deps.borrow_mut() = DependencyConstraints::from_iter(deps);
        Ok(())
    }

    fn register(
        &self,
        name: &str,
        dep: &Dependency,
        parent_dir: Option<&Path>,
        from_root: bool,
    ) -> Result<(String, Ranges<Version>)> {
        let mut dep = dep.clone();
        let mut parent_dir = parent_dir;
        if let Some(overridden) = self.overrides.get(name) {
            dep = overridden.clone();
            // Root overrides are resolved against the root package, whatever
            // package required them.
            parent_dir = Some(&self.root_dir);
        }
        let source = normalize_source(&dep.source, parent_dir)?;
        if let Source::Sdk { sdk } = &source {
            if sdk != "flutter" {
                bail!("`{name}` requires the unsupported SDK `{sdk}`");
            }
            if self.sdk.package(name).is_none() {
                bail!("`{name}` requires the {sdk} SDK, but it was not found");
            }
        }
        if from_root {
            self.root_sources
                .borrow_mut()
                .insert(name.to_string(), source.clone());
        } else if let Some(root_source) = self.root_sources.borrow().get(name)
            && !same_source(root_source, &source)
        {
            // The root's source wins; make this version unavailable so the
            // solver backtracks to one that agrees with the root.
            return Ok((name.to_string(), Ranges::empty()));
        }
        // For transitive-only choices the latest registration wins, so a
        // source recorded by a rejected version cannot poison a later one.
        self.sources.borrow_mut().insert(name.to_string(), source);
        Ok((name.to_string(), constraint_range(&dep.constraint)))
    }

    fn ensure_candidates(&self, name: &str) -> Result<(String, Source)> {
        let source = self
            .sources
            .borrow()
            .get(name)
            .cloned()
            .with_context(|| format!("internal error: no source registered for `{name}`"))?;
        let key = (name.to_string(), source.clone());
        if self.candidates.borrow().contains_key(&key) {
            return Ok(key);
        }
        let mut candidates = match &source {
            Source::Hosted { url } => self.provider.borrow_mut().hosted(name, url.as_deref())?,
            Source::Path { path } => {
                vec![self.provider.borrow_mut().path(name, Path::new(path))?]
            }
            Source::Git {
                url,
                reference,
                path,
            } => {
                let effective_ref = self
                    .locked
                    .git
                    .get(name)
                    .filter(|locked| {
                        locked.url == *url
                            && locked.reference == *reference
                            && normalized_git_path(locked.path.as_deref())
                                == normalized_git_path(path.as_deref())
                    })
                    .map(|locked| locked.resolved_ref.as_str())
                    .or(reference.as_deref());
                let mut candidate =
                    self.provider
                        .borrow_mut()
                        .git(name, url, effective_ref, path.as_deref())?;
                // Preserve the declared ref/path so lockfile and source checks see the manifest's source.
                candidate.source = source.clone();
                vec![candidate]
            }
            Source::Sdk { .. } => {
                let package = self
                    .sdk
                    .package(name)
                    .with_context(|| format!("the SDK does not provide `{name}`"))?;
                vec![Candidate {
                    version: package
                        .pubspec
                        .version
                        .clone()
                        .unwrap_or(Version::new(0, 0, 0)),
                    pubspec: package.pubspec.clone(),
                    source: source.clone(),
                    dir: Some(package.root.clone()),
                    archive_url: None,
                    archive_sha256: None,
                    retracted: false,
                    resolved_ref: None,
                }]
            }
        };
        // Stable versions first (highest to lowest), then pre-releases (highest to lowest).
        candidates.sort_by(|a, b| {
            a.version
                .is_prerelease()
                .cmp(&b.version.is_prerelease())
                .then_with(|| b.version.cmp(&a.version))
        });
        self.candidates.borrow_mut().insert(key.clone(), candidates);
        Ok(key)
    }

    fn candidate_for(&self, name: &str, version: &Version) -> Result<Candidate> {
        if let Some(candidate) = self
            .chosen
            .borrow()
            .get(&(name.to_string(), version.clone()))
            .cloned()
        {
            return Ok(candidate);
        }
        let key = self.ensure_candidates(name)?;
        self.candidates
            .borrow()
            .get(&key)
            .and_then(|list| list.iter().find(|c| &c.version == version).cloned())
            .with_context(|| format!("no metadata for `{name} {version}`"))
    }

    fn choose(&self, name: &str, range: &Ranges<Version>) -> Result<Option<Version>> {
        if name == ROOT {
            return Ok(Some(Version::new(0, 0, 0)));
        }
        let key = self.ensure_candidates(name)?;
        let candidates_map = self.candidates.borrow();
        let Some(ordered) = candidates_map.get(&key) else {
            return Ok(None);
        };

        let locked_compatible = |candidate: &Candidate| {
            range.contains(&candidate.version) && self.sdk.supports(&candidate.pubspec)
        };

        if let Some(locked) = self.locked.versions.get(name)
            && let Some(candidate) = ordered
                .iter()
                .find(|candidate| &candidate.version == locked && locked_compatible(candidate))
        {
            let version = candidate.version.clone();
            let chosen = candidate.clone();
            drop(candidates_map);
            self.chosen
                .borrow_mut()
                .insert((name.to_string(), version.clone()), chosen);
            return Ok(Some(version));
        }

        if let Some(candidate) = ordered.iter().find(|candidate| {
            locked_compatible(candidate)
                && (!candidate.retracted || range == &Ranges::singleton(candidate.version.clone()))
        }) {
            let version = candidate.version.clone();
            let chosen = candidate.clone();
            drop(candidates_map);
            self.chosen
                .borrow_mut()
                .insert((name.to_string(), version.clone()), chosen);
            return Ok(Some(version));
        }
        Ok(None)
    }

    fn deps_for(
        &self,
        name: &str,
        version: &Version,
    ) -> Result<Dependencies<String, Ranges<Version>, String>> {
        if name == ROOT {
            return Ok(Dependencies::Available(self.root_deps.borrow().clone()));
        }
        let candidate = self.candidate_for(name, version)?;
        let mut deps = Vec::new();
        for (dep_name, dep) in &candidate.pubspec.dependencies {
            deps.push(self.register(dep_name, dep, candidate.dir.as_deref(), false)?);
        }
        Ok(Dependencies::Available(DependencyConstraints::from_iter(
            deps,
        )))
    }

    fn priority(
        &self,
        name: &str,
        range: &Ranges<Version>,
        statistics: &PackageResolutionStatistics,
    ) -> (u32, Reverse<usize>) {
        if name == ROOT {
            return (0, Reverse(0));
        }
        let count = match self.ensure_candidates(name) {
            Ok(key) => self
                .candidates
                .borrow()
                .get(&key)
                .map(|candidates| {
                    let locked = self.locked.versions.get(name);
                    candidates
                        .iter()
                        .filter(|candidate| {
                            range.contains(&candidate.version)
                                && self.sdk.supports(&candidate.pubspec)
                                && (!candidate.retracted
                                    || locked == Some(&candidate.version)
                                    || range == &Ranges::singleton(candidate.version.clone()))
                        })
                        .count()
                })
                .unwrap_or(0),
            Err(_) => 0,
        };
        if count == 0 {
            return (u32::MAX, Reverse(0));
        }
        (statistics.conflict_count(), Reverse(count))
    }
}

impl<P: Provider> DependencyProvider for PubGrubProvider<'_, P> {
    type P = String;
    type V = Version;
    type VS = Ranges<Version>;
    type Priority = (u32, Reverse<usize>);
    type M = String;
    type Err = ProviderError;

    fn prioritize(
        &self,
        package: &Self::P,
        range: &Self::VS,
        package_statistics: &PackageResolutionStatistics,
    ) -> Self::Priority {
        self.priority(package, range, package_statistics)
    }

    fn choose_version(
        &self,
        package: &Self::P,
        range: &Self::VS,
    ) -> Result<Option<Self::V>, Self::Err> {
        self.choose(package, range).map_err(ProviderError)
    }

    fn get_dependencies(
        &self,
        package: &Self::P,
        version: &Self::V,
    ) -> Result<Dependencies<Self::P, Self::VS, Self::M>, Self::Err> {
        self.deps_for(package, version).map_err(ProviderError)
    }
}

pub struct Resolver<'a, P: Provider> {
    provider: &'a mut P,
    sdk: &'a Sdk,
    root_dir: PathBuf,
    overrides: BTreeMap<String, Dependency>,
    locked: LockedPackages,
}

impl<'a, P: Provider> Resolver<'a, P> {
    pub fn new(
        provider: &'a mut P,
        sdk: &'a Sdk,
        root_dir: PathBuf,
        root: &Pubspec,
        locked: LockedPackages,
    ) -> Self {
        Self {
            provider,
            sdk,
            root_dir,
            overrides: root.dependency_overrides.clone(),
            locked,
        }
    }

    pub fn resolve(&mut self, root: &Pubspec) -> Result<Resolution> {
        check_root_environment(self.sdk, root)?;

        let graph = PubGrubProvider {
            provider: RefCell::new(self.provider),
            sdk: self.sdk,
            root: root.clone(),
            root_dir: self.root_dir.clone(),
            overrides: self.overrides.clone(),
            sources: RefCell::new(BTreeMap::new()),
            root_sources: RefCell::new(BTreeMap::new()),
            candidates: RefCell::new(BTreeMap::new()),
            chosen: RefCell::new(BTreeMap::new()),
            root_deps: RefCell::new(DependencyConstraints::default()),
            locked: self.locked.clone(),
        };
        graph.prepare_root()?;

        let selected = match resolve(&graph, ROOT.to_string(), Version::new(0, 0, 0)) {
            Ok(selected) => selected,
            Err(PubGrubError::NoSolution(mut tree)) => {
                tree.collapse_no_versions();
                let report = DefaultStringReporter::report(&tree);
                bail!("failed to resolve dependencies:\n{report}");
            }
            Err(PubGrubError::ErrorChoosingVersion { package, source }) => {
                bail!("failed to choose a version for `{package}`: {source}")
            }
            Err(PubGrubError::ErrorRetrievingDependencies {
                package,
                version,
                source,
            }) => bail!("failed to read the dependencies of `{package} {version}`: {source}"),
            Err(error) => bail!("failed to resolve dependencies: {error}"),
        };

        let mut packages = BTreeMap::new();
        for (name, version) in selected {
            if name == ROOT {
                continue;
            }
            let candidate = graph.candidate_for(&name, &version)?;
            let label = if graph.overrides.contains_key(&name) {
                "direct overridden"
            } else if root.dependencies.contains_key(&name) {
                DepKind::Main.lock_label()
            } else if root.dev_dependencies.contains_key(&name) {
                DepKind::Dev.lock_label()
            } else {
                "transitive"
            };
            packages.insert(
                name.clone(),
                ResolvedPackage {
                    name: name.clone(),
                    version,
                    source: candidate.source,
                    pubspec: candidate.pubspec,
                    label,
                    dir: candidate.dir,
                    archive_url: candidate.archive_url,
                    archive_sha256: candidate.archive_sha256,
                    resolved_ref: candidate.resolved_ref,
                },
            );
        }

        validate_sources(root, &packages, &self.root_dir, &self.overrides)?;

        let mut dart = Bounds::default();
        let mut flutter = Bounds::default();
        let mut any_flutter = false;
        for (pubspec, is_root) in
            std::iter::once((root, true)).chain(packages.values().map(|p| (&p.pubspec, false)))
        {
            let dart_constraint = self
                .sdk
                .effective_dart_constraint(pubspec.environment_sdk.as_ref());
            dart = dart.intersect(&dart_constraint.bounds());
            if let Some(constraint) = &pubspec.environment_flutter {
                let effective = self.sdk.effective_flutter_constraint(
                    constraint,
                    is_root,
                    pubspec.environment_sdk.as_ref(),
                );
                flutter = flutter.intersect(&effective.bounds());
                any_flutter = true;
            }
        }
        Ok(Resolution {
            packages,
            sdks: ResolvedSdks {
                dart: format_bounds(&dart),
                flutter: any_flutter.then(|| format_bounds(&flutter)).flatten(),
            },
        })
    }
}

/// Validate that the root pubspec is supported by the active Dart/Flutter SDK.
pub fn check_root_environment(sdk: &Sdk, root: &Pubspec) -> Result<()> {
    if root.has_workspace {
        bail!("workspace pubspecs are not supported by flux yet");
    }
    let dart_constraint = sdk.effective_dart_constraint(root.environment_sdk.as_ref());
    if !dart_constraint.allows(&sdk.dart_version) {
        bail!(
            "this package requires Dart {dart_constraint}, but the current SDK is {}",
            sdk.dart_version
        );
    }
    if let Some(constraint) = &root.environment_flutter {
        let effective =
            sdk.effective_flutter_constraint(constraint, true, root.environment_sdk.as_ref());
        match &sdk.flutter_version {
            Some(version) if effective.allows(version) => {}
            Some(version) => {
                bail!("this package requires Flutter {effective}, but the current SDK is {version}")
            }
            None if !sdk.packages.is_empty() => {}
            None => {
                bail!("this package requires Flutter {effective}, but no Flutter SDK was found")
            }
        }
    }
    Ok(())
}

pub(crate) fn normalize_source(source: &Source, parent_dir: Option<&Path>) -> Result<Source> {
    match source {
        Source::Hosted { url } => Ok(Source::Hosted {
            url: normalize_host(url),
        }),
        Source::Path { path } => {
            let path = Path::new(path);
            let joined = if path.is_relative() {
                let parent = parent_dir.with_context(|| {
                    format!(
                        "`{}` is a path dependency of a hosted package, which pub does not allow",
                        path.display()
                    )
                })?;
                parent.join(path)
            } else {
                path.to_path_buf()
            };
            // Canonicalize so `/app/../shared` and `/shared` compare equal.
            let canonical = std::fs::canonicalize(&joined).unwrap_or(joined);
            Ok(Source::Path {
                path: canonical.to_string_lossy().into_owned(),
            })
        }
        other => Ok(other.clone()),
    }
}

pub(crate) fn normalized_git_path(path: Option<&str>) -> &str {
    match path {
        None | Some("") | Some(".") => ".",
        Some(other) => other,
    }
}

fn constraint_range(constraint: &VersionConstraint) -> Ranges<Version> {
    if constraint.is_any() {
        return Ranges::full();
    }
    let mut total = Ranges::empty();
    for alternative in constraint.alternatives() {
        let mut range = Ranges::full();
        for comparator in alternative {
            range = range.intersection(&comparator_range(comparator));
        }
        total = total.union(&range);
    }
    total
}

fn comparator_range(comparator: &Comparator) -> Ranges<Version> {
    match comparator {
        Comparator::Eq(version) => Ranges::singleton(version.clone()),
        Comparator::Gt(version) => Ranges::strictly_higher_than(version.clone()),
        Comparator::Gte(version) => Ranges::higher_than(version.clone()),
        Comparator::Lt(version) => {
            let bound = if version.is_prerelease() {
                version.clone()
            } else {
                version.zero_pre()
            };
            Ranges::strictly_lower_than(bound)
        }
        Comparator::Lte(version) => Ranges::lower_than(version.clone()),
    }
}

pub(crate) fn same_source(a: &Source, b: &Source) -> bool {
    match (a, b) {
        (Source::Hosted { url: a }, Source::Hosted { url: b }) => {
            normalize_host(a) == normalize_host(b)
        }
        _ => a == b,
    }
}

pub(crate) fn normalize_host(url: &Option<String>) -> Option<String> {
    match url.as_deref() {
        None | Some("https://pub.dev") | Some("https://pub.dev/") => None,
        Some(other) => Some(other.trim_end_matches('/').to_string()),
    }
}

/// Re-check every requirement against the concrete final graph so a genuine
/// source conflict fails instead of being silently rewritten by last-wins.
fn validate_sources(
    root: &Pubspec,
    packages: &BTreeMap<String, ResolvedPackage>,
    root_dir: &Path,
    overrides: &BTreeMap<String, Dependency>,
) -> Result<()> {
    let check = |name: &str, dep: &Dependency, parent: Option<&Path>| -> Result<()> {
        let (dep, parent) = match overrides.get(name) {
            Some(overridden) => (overridden, Some(root_dir)),
            None => (dep, parent),
        };
        let source = normalize_source(&dep.source, parent)?;
        if let Some(package) = packages.get(name)
            && !same_source(&source, &package.source)
        {
            bail!(
                "`{name}` is required from conflicting sources: {} and {}",
                package.source.label(),
                source.label()
            );
        }
        Ok(())
    };
    for (name, dep) in root.dependencies.iter().chain(root.dev_dependencies.iter()) {
        check(name, dep, Some(root_dir))?;
    }
    for package in packages.values() {
        for (name, dep) in &package.pubspec.dependencies {
            check(name, dep, package.dir.as_deref())?;
        }
    }
    Ok(())
}

pub fn format_bounds(bounds: &Bounds) -> Option<String> {
    let mut parts = Vec::new();
    if let Some((v, inclusive)) = &bounds.lower {
        parts.push(format!("{}{v}", if *inclusive { ">=" } else { ">" }));
    }
    if let Some((v, inclusive)) = &bounds.upper {
        parts.push(format!("{}{v}", if *inclusive { "<=" } else { "<" }));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sdk::Sdk;
    use std::collections::HashMap;

    struct FakeProvider {
        packages: HashMap<String, Vec<Candidate>>,
    }

    impl FakeProvider {
        fn new(packages: &[(&str, &[(&str, &str)])]) -> Self {
            let mut map = HashMap::new();
            for (name, versions) in packages {
                let candidates = versions
                    .iter()
                    .map(|(version, yaml)| {
                        let environment = if yaml.contains("environment:") {
                            ""
                        } else {
                            "environment:\n  sdk: '>=2.12.0 <4.0.0'\n"
                        };
                        let text = format!("name: {name}\nversion: {version}\n{environment}{yaml}");
                        Candidate {
                            version: Version::parse(version).unwrap(),
                            pubspec: Pubspec::parse(&text).unwrap(),
                            source: Source::Hosted { url: None },
                            dir: None,
                            archive_url: None,
                            archive_sha256: None,
                            retracted: false,
                            resolved_ref: None,
                        }
                    })
                    .collect();
                map.insert(name.to_string(), candidates);
            }
            Self { packages: map }
        }
    }

    impl Provider for FakeProvider {
        fn hosted(&mut self, name: &str, _host: Option<&str>) -> Result<Vec<Candidate>> {
            Ok(self.packages.get(name).cloned().unwrap_or_default())
        }

        fn path(&mut self, _name: &str, path: &Path) -> Result<Candidate> {
            bail!("unexpected path dependency: {}", path.display())
        }

        fn git(
            &mut self,
            _name: &str,
            _url: &str,
            _ref: Option<&str>,
            _path: Option<&str>,
        ) -> Result<Candidate> {
            bail!("unexpected git dependency")
        }
    }

    fn fake_sdk() -> (tempfile::TempDir, Sdk) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("bin/cache/dart-sdk")).unwrap();
        std::fs::write(root.join("bin/cache/dart-sdk/version"), "3.14.2\n").unwrap();
        std::fs::write(
            root.join("bin/cache/flutter.version.json"),
            r#"{"frameworkVersion":"3.50.2"}"#,
        )
        .unwrap();
        let sdk = Sdk::from_flutter_root(root).unwrap();
        (dir, sdk)
    }

    fn resolve(
        provider: &mut FakeProvider,
        sdk: &Sdk,
        root_text: &str,
        locked: &[(&str, &str)],
    ) -> Result<Resolution> {
        let root_text = if root_text.contains("environment:") {
            root_text.to_string()
        } else {
            format!("environment:\n  sdk: ^3.0.0\n{root_text}")
        };
        let root = Pubspec::parse(&root_text).unwrap();
        let versions: BTreeMap<String, Version> = locked
            .iter()
            .map(|(n, v)| (n.to_string(), Version::parse(v).unwrap()))
            .collect();
        let locked = LockedPackages {
            versions,
            git: BTreeMap::new(),
        };
        let mut resolver = Resolver::new(provider, sdk, PathBuf::from("."), &root, locked);
        resolver.resolve(&root)
    }

    #[test]
    fn resolves_transitive_dependencies() {
        let (_guard, sdk) = fake_sdk();
        let mut provider = FakeProvider::new(&[
            ("a", &[("1.0.0", "dependencies:\n  b: ^2.0.0\n")]),
            ("b", &[("1.0.0", ""), ("2.0.0", ""), ("2.1.0", "")]),
        ]);
        let res = resolve(
            &mut provider,
            &sdk,
            "name: root\ndependencies:\n  a: ^1.0.0\n",
            &[],
        )
        .unwrap();
        assert_eq!(res.packages["b"].version.to_string(), "2.1.0");
        assert_eq!(res.packages["b"].label, "transitive");
        assert_eq!(res.packages["a"].label, "direct main");
    }

    #[test]
    fn backtracks_on_conflicts() {
        let (_guard, sdk) = fake_sdk();
        let mut provider = FakeProvider::new(&[
            (
                "a",
                &[
                    ("1.0.0", "dependencies:\n  c: ^1.0.0\n"),
                    ("2.0.0", "dependencies:\n  c: ^2.0.0\n"),
                ],
            ),
            ("b", &[("1.0.0", "dependencies:\n  c: ^1.0.0\n")]),
            ("c", &[("1.1.0", ""), ("2.0.0", "")]),
        ]);
        let res = resolve(
            &mut provider,
            &sdk,
            "name: root\ndependencies:\n  a: ^1.0.0\n  b: ^1.0.0\n",
            &[],
        )
        .unwrap();
        assert_eq!(res.packages["a"].version.to_string(), "1.0.0");
        assert_eq!(res.packages["b"].version.to_string(), "1.0.0");
        assert_eq!(res.packages["c"].version.to_string(), "1.1.0");
    }

    #[test]
    fn keeps_locked_versions_unless_upgrading() {
        let (_guard, sdk) = fake_sdk();
        let mut provider =
            FakeProvider::new(&[("a", &[("1.0.0", ""), ("1.1.0", ""), ("2.0.0", "")])]);
        let root = "name: root\ndependencies:\n  a: ^1.0.0\n";
        let res = resolve(&mut provider, &sdk, root, &[("a", "1.0.0")]).unwrap();
        assert_eq!(res.packages["a"].version.to_string(), "1.0.0");
        let res = resolve(&mut provider, &sdk, root, &[]).unwrap();
        assert_eq!(res.packages["a"].version.to_string(), "1.1.0");
    }

    #[test]
    fn applies_overrides() {
        let (_guard, sdk) = fake_sdk();
        let mut provider = FakeProvider::new(&[
            ("a", &[("1.0.0", "dependencies:\n  c: ^1.0.0\n")]),
            ("c", &[("1.0.0", ""), ("2.0.0", "")]),
        ]);
        let res = resolve(
            &mut provider,
            &sdk,
            "name: root\ndependencies:\n  a: ^1.0.0\ndependency_overrides:\n  c: ^2.0.0\n",
            &[],
        )
        .unwrap();
        assert_eq!(res.packages["c"].version.to_string(), "2.0.0");
        assert_eq!(res.packages["c"].label, "direct overridden");
    }

    #[test]
    fn filters_by_sdk_version() {
        let (_guard, sdk) = fake_sdk();
        let mut provider = FakeProvider::new(&[(
            "a",
            &[
                ("1.0.0", "environment:\n  sdk: ^3.0.0\n"),
                ("2.0.0", "environment:\n  sdk: ^4.0.0\n"),
            ],
        )]);
        let res = resolve(
            &mut provider,
            &sdk,
            "name: root\ndependencies:\n  a: any\n",
            &[],
        )
        .unwrap();
        assert_eq!(res.packages["a"].version.to_string(), "1.0.0");
    }

    #[test]
    fn prefers_stable_versions() {
        let (_guard, sdk) = fake_sdk();
        let mut provider = FakeProvider::new(&[("a", &[("1.0.0", ""), ("2.0.0-beta.1", "")])]);
        let res = resolve(
            &mut provider,
            &sdk,
            "name: root\ndependencies:\n  a: any\n",
            &[],
        )
        .unwrap();
        assert_eq!(res.packages["a"].version.to_string(), "1.0.0");

        let mut provider = FakeProvider::new(&[("a", &[("2.0.0-beta.1", "")])]);
        let res = resolve(
            &mut provider,
            &sdk,
            "name: root\ndependencies:\n  a: any\n",
            &[],
        )
        .unwrap();
        assert_eq!(res.packages["a"].version.to_string(), "2.0.0-beta.1");
    }

    #[test]
    fn excludes_retracted_versions_unless_locked() {
        let (_guard, sdk) = fake_sdk();
        let mut provider = FakeProvider::new(&[("a", &[("1.0.0", ""), ("1.1.0", "")])]);
        provider.packages.get_mut("a").unwrap()[1].retracted = true;
        let root = "name: root\ndependencies:\n  a: any\n";
        let res = resolve(&mut provider, &sdk, root, &[]).unwrap();
        assert_eq!(res.packages["a"].version.to_string(), "1.0.0");

        let res = resolve(&mut provider, &sdk, root, &[("a", "1.1.0")]).unwrap();
        assert_eq!(res.packages["a"].version.to_string(), "1.1.0");
    }

    #[test]
    fn backtracks_when_a_transitive_source_conflicts_with_the_root() {
        let (_guard, sdk) = fake_sdk();
        let mut provider = FakeProvider::new(&[
            (
                "a",
                &[
                    ("1.0.0", ""),
                    (
                        "2.0.0",
                        "dependencies:\n  x: {hosted: https://my.pub, version: ^1.0.0}\n",
                    ),
                ],
            ),
            ("x", &[("1.0.0", "")]),
        ]);
        let res = resolve(
            &mut provider,
            &sdk,
            "name: root\ndependencies:\n  a: any\n  x: ^1.0.0\n",
            &[],
        )
        .unwrap();
        assert_eq!(res.packages["a"].version.to_string(), "1.0.0");
    }

    #[test]
    fn rejects_unsupported_sdk_names() {
        let (_guard, sdk) = fake_sdk();
        let mut provider = FakeProvider::new(&[]);
        let err = resolve(
            &mut provider,
            &sdk,
            "name: root\ndependencies:\n  a: {sdk: othertool}\n",
            &[],
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("unsupported SDK"), "{err}");
    }

    #[test]
    fn canonicalizes_path_sources_for_comparison() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("app")).unwrap();
        std::fs::create_dir(dir.path().join("shared")).unwrap();
        let relative = normalize_source(
            &Source::Path {
                path: "../shared".into(),
            },
            Some(&dir.path().join("app")),
        )
        .unwrap();
        let absolute = normalize_source(
            &Source::Path {
                path: dir.path().join("shared").to_string_lossy().into_owned(),
            },
            None,
        )
        .unwrap();
        assert_eq!(relative, absolute);
    }

    #[test]
    fn reports_unsatisfiable_constraints() {
        let (_guard, sdk) = fake_sdk();
        let mut provider = FakeProvider::new(&[("a", &[("1.0.0", "")])]);
        let err = resolve(
            &mut provider,
            &sdk,
            "name: root\ndependencies:\n  a: ^2.0.0\n",
            &[],
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("failed to resolve dependencies"), "{err}");
        assert!(err.contains('a'), "{err}");
    }

    #[test]
    fn computes_sdk_constraints() {
        let (_guard, sdk) = fake_sdk();
        let mut provider = FakeProvider::new(&[(
            "a",
            &[(
                "1.0.0",
                "environment:\n  sdk: '>=3.4.0 <4.0.0'\n  flutter: '>=3.47.0'\n",
            )],
        )]);
        let res = resolve(
            &mut provider,
            &sdk,
            "name: root\nenvironment:\n  sdk: ^3.14.2\ndependencies:\n  a: ^1.0.0\n",
            &[],
        )
        .unwrap();
        assert_eq!(res.sdks.dart.as_deref(), Some(">=3.14.2 <4.0.0"));
        assert_eq!(res.sdks.flutter.as_deref(), Some(">=3.47.0"));
    }

    #[test]
    fn backtracks_cleanly_across_transitive_hosted_sources() {
        struct MultiHostProvider;
        impl Provider for MultiHostProvider {
            fn hosted(&mut self, name: &str, host: Option<&str>) -> Result<Vec<Candidate>> {
                let make = |version: &str, yaml: &str, host: Option<&str>| Candidate {
                    version: Version::parse(version).unwrap(),
                    pubspec: Pubspec::parse(&format!(
                        "name: {name}\nversion: {version}\nenvironment:\n  sdk: ^3.0.0\n{yaml}"
                    ))
                    .unwrap(),
                    source: Source::Hosted {
                        url: host.map(str::to_string),
                    },
                    dir: None,
                    archive_url: None,
                    archive_sha256: None,
                    retracted: false,
                    resolved_ref: None,
                };
                Ok(match (name, host) {
                    ("a", None) => vec![
                        make("1.0.0", "dependencies:\n  x: ^1.0.0\n", None),
                        make(
                            "2.0.0",
                            "dependencies:\n  x: {hosted: https://custom.pub, version: ^2.0.0}\n",
                            None,
                        ),
                    ],
                    ("x", Some("https://custom.pub")) => {
                        vec![make("1.0.0", "", Some("https://custom.pub"))]
                    }
                    ("x", None) => vec![make("1.0.0", "", None)],
                    _ => vec![],
                })
            }
            fn path(&mut self, _name: &str, _path: &Path) -> Result<Candidate> {
                bail!("unexpected path")
            }
            fn git(
                &mut self,
                _name: &str,
                _url: &str,
                _ref: Option<&str>,
                _path: Option<&str>,
            ) -> Result<Candidate> {
                bail!("unexpected git")
            }
        }

        let (_guard, sdk) = fake_sdk();
        let root =
            Pubspec::parse("name: root\nenvironment:\n  sdk: ^3.0.0\ndependencies:\n  a: any\n")
                .unwrap();
        let mut provider = MultiHostProvider;
        let mut resolver = Resolver::new(
            &mut provider,
            &sdk,
            PathBuf::from("."),
            &root,
            LockedPackages::default(),
        );
        let res = resolver.resolve(&root).unwrap();
        assert_eq!(res.packages["a"].version, Version::new(1, 0, 0));
        assert_eq!(res.packages["x"].source, Source::Hosted { url: None });
    }

    #[test]
    fn reuses_locked_git_resolved_ref() {
        struct RecordingGitProvider {
            seen_refs: Vec<Option<String>>,
        }
        impl Provider for RecordingGitProvider {
            fn hosted(&mut self, _name: &str, _host: Option<&str>) -> Result<Vec<Candidate>> {
                Ok(vec![])
            }
            fn path(&mut self, _name: &str, _path: &Path) -> Result<Candidate> {
                bail!("unexpected path")
            }
            fn git(
                &mut self,
                name: &str,
                url: &str,
                reference: Option<&str>,
                path: Option<&str>,
            ) -> Result<Candidate> {
                self.seen_refs.push(reference.map(str::to_string));
                Ok(Candidate {
                    version: Version::new(1, 0, 0),
                    pubspec: Pubspec::parse(&format!(
                        "name: {name}\nversion: 1.0.0\nenvironment:\n  sdk: ^3.0.0\n"
                    ))
                    .unwrap(),
                    source: Source::Git {
                        url: url.into(),
                        reference: reference.map(str::to_string),
                        path: path.map(str::to_string),
                    },
                    dir: None,
                    archive_url: None,
                    archive_sha256: None,
                    retracted: false,
                    resolved_ref: reference.map(str::to_string),
                })
            }
        }

        let (_guard, sdk) = fake_sdk();
        let root = Pubspec::parse(
            "name: root\nenvironment:\n  sdk: ^3.0.0\ndependencies:\n  g:\n    git:\n      url: https://example.com/g.git\n      ref: main\n",
        )
        .unwrap();
        let locked_sha = "1".repeat(40);
        let mut locked = LockedPackages::default();
        locked.git.insert(
            "g".into(),
            LockedGit {
                url: "https://example.com/g.git".into(),
                reference: Some("main".into()),
                path: Some(".".into()),
                resolved_ref: locked_sha.clone(),
            },
        );
        let mut provider = RecordingGitProvider { seen_refs: vec![] };
        let mut resolver = Resolver::new(&mut provider, &sdk, PathBuf::from("."), &root, locked);
        let res = resolver.resolve(&root).unwrap();
        assert_eq!(provider.seen_refs, vec![Some(locked_sha.clone())]);
        assert_eq!(
            res.packages["g"].resolved_ref.as_deref(),
            Some(locked_sha.as_str())
        );
        assert_eq!(
            res.packages["g"].source,
            Source::Git {
                url: "https://example.com/g.git".into(),
                reference: Some("main".into()),
                path: None,
            }
        );
    }

    #[test]
    fn caret_does_not_resolve_breaking_major_prerelease() {
        let (_guard, sdk) = fake_sdk();
        let mut provider = FakeProvider::new(&[("a", &[("1.0.0", ""), ("2.0.0-alpha.1", "")])]);
        let res = resolve(
            &mut provider,
            &sdk,
            "name: root\ndependencies:\n  a: ^1.0.0\n",
            &[],
        )
        .unwrap();
        assert_eq!(res.packages["a"].version, Version::new(1, 0, 0));

        let mut only_breaking_pre = FakeProvider::new(&[("a", &[("2.0.0-alpha.1", "")])]);
        assert!(
            resolve(
                &mut only_breaking_pre,
                &sdk,
                "name: root\ndependencies:\n  a: ^1.0.0\n",
                &[],
            )
            .is_err()
        );
    }
}
