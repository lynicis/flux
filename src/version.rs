//! Semantic versions and pub-style version constraints.

use anyhow::{Result, bail};
use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum Identifier {
    Numeric(u64),
    Alpha(String),
}

impl Ord for Identifier {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Identifier::Numeric(a), Identifier::Numeric(b)) => a.cmp(b),
            (Identifier::Alpha(a), Identifier::Alpha(b)) => a.cmp(b),
            (Identifier::Numeric(_), Identifier::Alpha(_)) => Ordering::Less,
            (Identifier::Alpha(_), Identifier::Numeric(_)) => Ordering::Greater,
        }
    }
}

impl PartialOrd for Identifier {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<Identifier>,
    pub build: Vec<Identifier>,
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Version {}

impl std::hash::Hash for Version {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.major.hash(state);
        self.minor.hash(state);
        self.patch.hash(state);
        self.pre.hash(state);
        self.build.hash(state);
    }
}

impl Version {
    pub fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
            pre: Vec::new(),
            build: Vec::new(),
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        let (rest, build) = match text.split_once('+') {
            Some((a, b)) => (a, parse_pre(b)?),
            None => (text, Vec::new()),
        };
        let (core, pre) = match rest.split_once('-') {
            Some((a, b)) => (a, parse_pre(b)?),
            None => (rest, Vec::new()),
        };
        let mut parts = core.split('.');
        let major = parse_num(parts.next(), text)?;
        let minor = parse_num(parts.next(), text)?;
        let patch = parse_num(parts.next(), text)?;
        if parts.next().is_some() {
            bail!("invalid version `{text}`: expected major.minor.patch");
        }
        Ok(Self {
            major,
            minor,
            patch,
            pre,
            build,
        })
    }

    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }

    /// The version with a `-0` pre-release tag, used for caret upper bounds.
    pub fn zero_pre(&self) -> Self {
        let mut v = self.clone();
        v.pre = vec![Identifier::Numeric(0)];
        v.build.clear();
        v
    }
}

fn parse_num(part: Option<&str>, whole: &str) -> Result<u64> {
    let Some(part) = part else {
        bail!("invalid version `{whole}`: expected major.minor.patch");
    };
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        bail!("invalid version `{whole}`: `{part}` is not a number");
    }
    Ok(part.parse()?)
}

fn parse_pre(text: &str) -> Result<Vec<Identifier>> {
    if text.is_empty() {
        bail!("invalid version: empty pre-release");
    }
    text.split('.')
        .map(|part| {
            if part.is_empty() {
                bail!("invalid version: empty pre-release identifier");
            }
            Ok(if part.bytes().all(|b| b.is_ascii_digit()) {
                Identifier::Numeric(part.parse()?)
            } else {
                Identifier::Alpha(part.to_string())
            })
        })
        .collect()
}

impl FromStr for Version {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Version::parse(s)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-")?;
            for (i, id) in self.pre.iter().enumerate() {
                if i > 0 {
                    write!(f, ".")?;
                }
                match id {
                    Identifier::Numeric(n) => write!(f, "{n}")?,
                    Identifier::Alpha(s) => write!(f, "{s}")?,
                }
            }
        }
        if !self.build.is_empty() {
            write!(f, "+")?;
            for (i, id) in self.build.iter().enumerate() {
                if i > 0 {
                    write!(f, ".")?;
                }
                match id {
                    Identifier::Numeric(n) => write!(f, "{n}")?,
                    Identifier::Alpha(s) => write!(f, "{s}")?,
                }
            }
        }
        Ok(())
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => {
                    for (a, b) in self.pre.iter().zip(other.pre.iter()) {
                        match a.cmp(b) {
                            Ordering::Equal => {}
                            other => return other,
                        }
                    }
                    self.pre.len().cmp(&other.pre.len())
                }
            })
            .then_with(|| compare_build(&self.build, &other.build))
    }
}

/// Build metadata ordering follows pub_semver: no build sorts before a build,
/// numeric identifiers compare numerically, and text identifiers lexically.
fn compare_build(a: &[Identifier], b: &[Identifier]) -> Ordering {
    if a.is_empty() && !b.is_empty() {
        return Ordering::Less;
    }
    if !a.is_empty() && b.is_empty() {
        return Ordering::Greater;
    }
    for (x, y) in a.iter().zip(b.iter()) {
        let ordering = x.cmp(y);
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    a.len().cmp(&b.len())
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Comparator {
    Eq(Version),
    Gt(Version),
    Gte(Version),
    Lt(Version),
    Lte(Version),
}

impl Comparator {
    pub fn bound(&self) -> &Version {
        match self {
            Comparator::Eq(v)
            | Comparator::Gt(v)
            | Comparator::Gte(v)
            | Comparator::Lt(v)
            | Comparator::Lte(v) => v,
        }
    }

    fn matches(&self, v: &Version) -> bool {
        match self {
            Comparator::Eq(b) => v == b,
            Comparator::Gt(b) => v > b,
            Comparator::Gte(b) => v >= b,
            Comparator::Lt(b) => {
                if b.is_prerelease() {
                    v < b
                } else {
                    v < &b.zero_pre()
                }
            }
            Comparator::Lte(b) => v <= b,
        }
    }
}

/// A pub version constraint: alternatives (`||`) of comparators that must all hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionConstraint {
    alternatives: Vec<Vec<Comparator>>,
}

impl Default for VersionConstraint {
    fn default() -> Self {
        Self::any()
    }
}

impl VersionConstraint {
    pub fn any() -> Self {
        Self {
            alternatives: vec![Vec::new()],
        }
    }

    pub fn exact(version: Version) -> Self {
        Self {
            alternatives: vec![vec![Comparator::Eq(version)]],
        }
    }

    pub fn from_comparators(comparators: Vec<Comparator>) -> Self {
        Self {
            alternatives: vec![comparators],
        }
    }

    pub fn caret(version: Version) -> Self {
        let upper = if version.major > 0 {
            Version::new(version.major + 1, 0, 0)
        } else {
            // Pub's `nextBreaking`: every zero-major version bumps the minor.
            Version::new(0, version.minor + 1, 0)
        };
        Self {
            alternatives: vec![vec![Comparator::Gte(version), Comparator::Lt(upper)]],
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        if text.is_empty() || text.eq_ignore_ascii_case("any") {
            return Ok(Self::any());
        }
        let mut alternatives = Vec::new();
        for alt in text.split("||") {
            let alt = alt.trim();
            if alt.is_empty() {
                bail!("invalid version constraint `{text}`");
            }
            let mut comparators = Vec::new();
            let mut tokens: Vec<String> = Vec::new();
            for raw_token in alt.split_whitespace() {
                let mut current = String::new();
                for (index, ch) in raw_token.char_indices() {
                    if (ch == '<' || ch == '>') && index > 0 && !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                    current.push(ch);
                }
                if !current.is_empty() {
                    tokens.push(current);
                }
            }
            let mut normalized: Vec<String> = Vec::new();
            let mut index = 0;
            while index < tokens.len() {
                let token = &tokens[index];
                if matches!(token.as_str(), "^" | ">=" | "<=" | ">" | "<") {
                    let Some(version) = tokens.get(index + 1) else {
                        bail!(
                            "invalid version constraint `{text}`: missing version after `{token}`"
                        );
                    };
                    normalized.push(format!("{token}{version}"));
                    index += 2;
                } else {
                    normalized.push(token.clone());
                    index += 1;
                }
            }
            for token in normalized.iter().map(String::as_str) {
                if let Some(rest) = token.strip_prefix('^') {
                    let v = Version::parse(rest)?;
                    let range = Self::caret(v);
                    comparators.extend(range.alternatives.into_iter().flatten());
                } else if let Some(rest) = token.strip_prefix(">=") {
                    comparators.push(Comparator::Gte(Version::parse(rest)?));
                } else if let Some(rest) = token.strip_prefix("<=") {
                    comparators.push(Comparator::Lte(Version::parse(rest)?));
                } else if let Some(rest) = token.strip_prefix('>') {
                    comparators.push(Comparator::Gt(Version::parse(rest)?));
                } else if let Some(rest) = token.strip_prefix('<') {
                    comparators.push(Comparator::Lt(Version::parse(rest)?));
                } else {
                    comparators.push(Comparator::Eq(Version::parse(token)?));
                }
            }
            alternatives.push(comparators);
        }
        Ok(Self { alternatives })
    }

    /// The parsed alternatives, each a conjunction of comparators.
    pub fn alternatives(&self) -> &[Vec<Comparator>] {
        &self.alternatives
    }

    pub fn is_any(&self) -> bool {
        self.alternatives.len() == 1 && self.alternatives[0].is_empty()
    }

    pub fn allows(&self, version: &Version) -> bool {
        self.alternatives
            .iter()
            .any(|alt| alt.iter().all(|c| c.matches(version)))
    }

    /// True when the constraint names a pre-release version, which makes
    /// pre-releases acceptable even when a stable candidate exists.
    pub fn mentions_prerelease(&self) -> bool {
        self.alternatives
            .iter()
            .flatten()
            .any(|c| c.bound().is_prerelease())
    }

    /// Lower/upper bounds, used to compose lockfile `sdks`.
    pub fn bounds(&self) -> Bounds {
        let mut result: Option<Bounds> = None;
        for alt in &self.alternatives {
            let mut bounds = Bounds::default();
            for c in alt {
                bounds.apply(c);
            }
            result = Some(match result {
                None => bounds,
                Some(acc) => acc.union(&bounds),
            });
        }
        result.unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bounds {
    pub lower: Option<(Version, bool)>,
    pub upper: Option<(Version, bool)>,
}

impl Bounds {
    fn apply(&mut self, c: &Comparator) {
        match c {
            Comparator::Eq(v) => {
                self.raise(v.clone(), true);
                self.tighten_upper(v.clone(), true);
            }
            Comparator::Gte(v) => self.raise(v.clone(), true),
            Comparator::Gt(v) => self.raise(v.clone(), false),
            Comparator::Lte(v) => self.tighten_upper(v.clone(), true),
            Comparator::Lt(v) => self.tighten_upper(v.clone(), false),
        }
    }

    fn raise(&mut self, v: Version, inclusive: bool) {
        match &self.lower {
            None => self.lower = Some((v, inclusive)),
            Some((cur, cur_inc)) => {
                if v > *cur || (v == *cur && *cur_inc && !inclusive) {
                    self.lower = Some((v, inclusive));
                }
            }
        }
    }

    fn tighten_upper(&mut self, v: Version, inclusive: bool) {
        match &self.upper {
            None => self.upper = Some((v, inclusive)),
            Some((cur, cur_inc)) => {
                if v < *cur || (v == *cur && *cur_inc && !inclusive) {
                    self.upper = Some((v, inclusive));
                }
            }
        }
    }

    pub fn intersect(&self, other: &Bounds) -> Bounds {
        let mut out = self.clone();
        if let Some((v, inc)) = &other.lower {
            match &out.lower {
                None => out.lower = Some((v.clone(), *inc)),
                Some((cur, cur_inc)) => {
                    if *v > *cur {
                        out.lower = Some((v.clone(), *inc));
                    } else if *v == *cur {
                        out.lower = Some((v.clone(), *cur_inc && *inc));
                    }
                }
            }
        }
        if let Some((v, inc)) = &other.upper {
            match &out.upper {
                None => out.upper = Some((v.clone(), *inc)),
                Some((cur, cur_inc)) => {
                    if *v < *cur {
                        out.upper = Some((v.clone(), *inc));
                    } else if *v == *cur {
                        out.upper = Some((v.clone(), *cur_inc && *inc));
                    }
                }
            }
        }
        out
    }

    fn union(&self, other: &Bounds) -> Bounds {
        let lower = match (&self.lower, &other.lower) {
            (Some((a, a_inc)), Some((b, b_inc))) => Some(if a < b {
                (a.clone(), *a_inc)
            } else if b < a {
                (b.clone(), *b_inc)
            } else {
                (a.clone(), *a_inc || *b_inc)
            }),
            _ => None,
        };
        let upper = match (&self.upper, &other.upper) {
            (Some((a, a_inc)), Some((b, b_inc))) => Some(if a > b {
                (a.clone(), *a_inc)
            } else if b > a {
                (b.clone(), *b_inc)
            } else {
                (a.clone(), *a_inc || *b_inc)
            }),
            _ => None,
        };
        Bounds { lower, upper }
    }
}

impl fmt::Display for VersionConstraint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_any() {
            return write!(f, "any");
        }
        let mut first = true;
        for alt in &self.alternatives {
            if !first {
                write!(f, " || ")?;
            }
            first = false;
            for (i, c) in alt.iter().enumerate() {
                if i > 0 {
                    write!(f, " ")?;
                }
                match c {
                    Comparator::Eq(v) => write!(f, "{v}")?,
                    Comparator::Gt(v) => write!(f, ">{v}")?,
                    Comparator::Gte(v) => write!(f, ">={v}")?,
                    Comparator::Lt(v) => write!(f, "<{v}")?,
                    Comparator::Lte(v) => write!(f, "<={v}")?,
                }
            }
        }
        Ok(())
    }
}

impl FromStr for VersionConstraint {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn parses_versions() {
        let a = v("1.2.3");
        assert_eq!((a.major, a.minor, a.patch), (1, 2, 3));
        assert!(!a.is_prerelease());
        let b = v("1.2.3-alpha.1+build.7");
        assert_eq!(
            b.pre,
            vec![Identifier::Alpha("alpha".into()), Identifier::Numeric(1)]
        );
        assert_eq!(
            b.build,
            vec![Identifier::Alpha("build".into()), Identifier::Numeric(7)]
        );
        assert_eq!(b.to_string(), "1.2.3-alpha.1+build.7");
        assert!(Version::parse("1.2").is_err());
        assert!(Version::parse("1.2.x").is_err());
    }

    #[test]
    fn orders_by_semver() {
        let chain = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "2.0.0",
        ];
        for pair in chain.windows(2) {
            assert!(v(pair[0]) < v(pair[1]), "{} < {}", pair[0], pair[1]);
        }
        assert!(v("1.0.0+a") < v("1.0.0+b"));
        assert_ne!(v("1.0.0+a"), v("1.0.0+b"));
        assert!(v("1.0.0+1") < v("1.0.0+2"));
        assert_eq!(v("1.0.0+1"), v("1.0.0+01"));
    }

    #[test]
    fn caret_ranges() {
        let c = VersionConstraint::parse("^1.2.3").unwrap();
        assert!(c.allows(&v("1.2.3")));
        assert!(c.allows(&v("1.9.9")));
        assert!(!c.allows(&v("2.0.0")));
        assert!(!c.allows(&v("1.2.2")));

        let c = VersionConstraint::parse("^0.2.3").unwrap();
        assert!(c.allows(&v("0.2.9")));
        assert!(!c.allows(&v("0.3.0")));

        let c = VersionConstraint::parse("^0.0.3").unwrap();
        assert!(c.allows(&v("0.0.3")));
        assert!(c.allows(&v("0.0.4")));
        assert!(!c.allows(&v("0.1.0")));
    }

    #[test]
    fn ranges_and_exact() {
        let c = VersionConstraint::parse(">=1.0.0 <2.0.0").unwrap();
        assert!(c.allows(&v("1.0.0")));
        assert!(c.allows(&v("1.99.0")));
        assert!(!c.allows(&v("2.0.0")));
        assert!(!c.allows(&v("0.9.9")));

        let c = VersionConstraint::parse(">=0.1.0 < 0.2.0").unwrap();
        assert!(c.allows(&v("0.1.5")));
        assert!(!c.allows(&v("0.2.0")));

        let c = VersionConstraint::parse("2.16.0<3.0.0").unwrap();
        assert!(c.allows(&v("2.16.0")));
        assert!(!c.allows(&v("3.0.0")));

        let c = VersionConstraint::parse(">=2.1.0<3.0.0").unwrap();
        assert!(c.allows(&v("2.12.0")));
        assert!(!c.allows(&v("3.0.0")));

        let c = VersionConstraint::parse("1.2.3").unwrap();
        assert!(c.allows(&v("1.2.3")));
        assert!(!c.allows(&v("1.2.4")));

        assert!(VersionConstraint::parse("any").unwrap().allows(&v("9.9.9")));
    }

    #[test]
    fn prereleases_are_in_range() {
        let c = VersionConstraint::parse("^1.2.3").unwrap();
        assert!(c.allows(&v("1.3.0-beta")));
        assert!(!c.allows(&v("2.0.0-alpha.1")));
        assert!(!c.allows(&v("2.0.0-0")));
        assert!(!c.mentions_prerelease());

        let zero_major = VersionConstraint::parse("^0.2.3").unwrap();
        assert!(!zero_major.allows(&v("0.3.0-alpha.1")));

        let explicit = VersionConstraint::parse("<2.0.0-beta.2").unwrap();
        assert!(explicit.allows(&v("2.0.0-alpha.1")));
        assert!(!explicit.allows(&v("2.0.0-beta.2")));

        let c = VersionConstraint::parse(">=1.0.0-0 <2.0.0").unwrap();
        assert!(c.allows(&v("1.0.0-beta")));
        assert!(c.allows(&v("1.5.0-beta")));
        assert!(!c.allows(&v("2.0.0-alpha.1")));
        assert!(c.mentions_prerelease());

        let c = VersionConstraint::parse("^1.2.3-beta.1").unwrap();
        assert!(c.allows(&v("1.2.3-beta.2")));
        assert!(c.allows(&v("1.3.0-beta")));
    }

    #[test]
    fn computes_bounds() {
        let c = VersionConstraint::parse("^3.14.2").unwrap();
        let b = c.bounds();
        assert_eq!(b.lower.unwrap(), (v("3.14.2"), true));
        assert_eq!(b.upper.unwrap(), (v("4.0.0"), false));

        let c = VersionConstraint::parse(">=3.47.0").unwrap();
        let b = c.bounds();
        assert_eq!(b.lower.unwrap(), (v("3.47.0"), true));
        assert!(b.upper.is_none());

        let open_union = VersionConstraint::parse("<2.0.0 || >=3.0.0")
            .unwrap()
            .bounds();
        assert!(open_union.lower.is_none());
        assert!(open_union.upper.is_none());
    }
}
