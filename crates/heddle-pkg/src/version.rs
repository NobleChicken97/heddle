//! Semantic versions and version constraints (M9 slice 5).
//!
//! [`Version`] is a strict SemVer 2.0.0 version: `MAJOR.MINOR.PATCH` with no
//! leading zeroes, an optional `-prerelease` of dot-separated numeric or
//! alphanumeric identifiers, and no `+build` metadata (rejected outright so a
//! lockfile version is always the exact precedence identity). Ordering is
//! SemVer precedence: release > prerelease, numeric identifiers compare
//! numerically and sort before alphanumeric ones, a shorter prerelease that
//! is a prefix of a longer one sorts first.
//!
//! [`Constraint`] is a comma/whitespace AND of comparators (`=`, `^`, `~`,
//! `>`, `>=`, `<`, `<=`; a bare version means caret). Partial versions pad
//! with zeroes for the lower bound (`^0.2` is `>=0.2.0 <0.3.0`, `^0` is
//! `>=0.0.0 <1.0.0`). `*`, `||` unions and hyphen ranges are rejected.
//! Caret/tilde (and a partial `=`) expand to a `>= low, < high` pair at parse
//! time; the original comparator spellings are kept for [`Constraint`]'s
//! `Display`, so `Constraint::parse(&constraint.to_string())` matches exactly
//! the same versions. A prerelease candidate matches only when some
//! comparator names the same `MAJOR.MINOR.PATCH` triple with a prerelease
//! (the usual SemVer gating rule).

use std::cmp::Ordering;
use std::fmt;

/// Why a version or constraint could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionError {
    message: String,
}

impl VersionError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for VersionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for VersionError {}

/// One dot-separated prerelease identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PrereleaseId {
    /// All digits, no leading zero (except `0` itself); compares numerically.
    Numeric(u64),
    /// Contains a non-digit; compares lexically (ASCII).
    Alphanumeric(String),
}

impl fmt::Display for PrereleaseId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Numeric(value) => write!(formatter, "{value}"),
            Self::Alphanumeric(text) => write!(formatter, "{text}"),
        }
    }
}

/// A strict semantic version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// Breaking-change component.
    pub major: u64,
    /// Backward-compatible feature component.
    pub minor: u64,
    /// Backward-compatible fix component.
    pub patch: u64,
    /// Prerelease identifiers; empty for a release version.
    pub prerelease: Vec<String>,
}

// The public `prerelease` field stores the canonical identifier text (so
// `1.0.0-alpha.1` reads back as `["alpha", "1"]`); comparison re-derives the
// numeric/alphanumeric kind from that text. Numeric identifiers never have
// leading zeroes, so the text alone decides the kind unambiguously.

/// Parses one dot-separated numeric component with no leading zero.
fn parse_component(text: &str, input: &str, what: &str) -> Result<u64, VersionError> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(VersionError::new(format!(
            "invalid version `{input}`: {what} `{text}` is not a number"
        )));
    }
    if text.len() > 1 && text.starts_with('0') {
        return Err(VersionError::new(format!(
            "invalid version `{input}`: {what} `{text}` has a leading zero"
        )));
    }
    text.parse::<u64>().map_err(|_| {
        VersionError::new(format!(
            "invalid version `{input}`: {what} `{text}` is out of range"
        ))
    })
}

/// Parses and validates prerelease identifier texts.
fn parse_prerelease(text: &str, input: &str) -> Result<Vec<String>, VersionError> {
    let mut ids = Vec::new();
    for id in text.split('.') {
        if id.is_empty() {
            return Err(VersionError::new(format!(
                "invalid version `{input}`: prerelease has an empty identifier"
            )));
        }
        if !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(VersionError::new(format!(
                "invalid version `{input}`: prerelease identifier `{id}` has invalid characters"
            )));
        }
        if id.bytes().all(|byte| byte.is_ascii_digit()) && id.len() > 1 && id.starts_with('0') {
            return Err(VersionError::new(format!(
                "invalid version `{input}`: numeric prerelease identifier `{id}` has a leading zero"
            )));
        }
        ids.push(id.to_owned());
    }
    Ok(ids)
}

/// The kind of one prerelease identifier, for precedence comparison.
fn prerelease_id(text: &str) -> PrereleaseId {
    if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) {
        // `parse` rejected overflows and leading zeroes, so this fits; a
        // hand-built `Version` with an out-of-range numeric id falls back to
        // alphanumeric comparison instead of panicking.
        match text.parse::<u64>() {
            Ok(value) => PrereleaseId::Numeric(value),
            Err(_) => PrereleaseId::Alphanumeric(text.to_owned()),
        }
    } else {
        PrereleaseId::Alphanumeric(text.to_owned())
    }
}

impl Version {
    /// Parses a strict SemVer version (`MAJOR.MINOR.PATCH[-prerelease]`).
    ///
    /// # Errors
    ///
    /// Returns [`VersionError`] for a missing/extra component, a leading
    /// zero, a non-numeric component, an invalid prerelease identifier, or
    /// any `+build` metadata.
    pub fn parse(input: &str) -> Result<Self, VersionError> {
        if input.contains('+') {
            return Err(VersionError::new(format!(
                "invalid version `{input}`: build metadata (`+...`) is not supported"
            )));
        }
        let (core, prerelease_text) = match input.split_once('-') {
            Some((core, rest)) => (core, Some(rest)),
            None => (input, None),
        };
        let mut parts = core.split('.');
        let major_text = parts.next().unwrap_or("");
        let minor_text = parts.next().unwrap_or("");
        let patch_text = parts.next().unwrap_or("");
        if parts.next().is_some() {
            return Err(VersionError::new(format!(
                "invalid version `{input}`: expected exactly MAJOR.MINOR.PATCH"
            )));
        }
        if major_text.is_empty() || minor_text.is_empty() || patch_text.is_empty() {
            return Err(VersionError::new(format!(
                "invalid version `{input}`: expected exactly MAJOR.MINOR.PATCH"
            )));
        }
        let major = parse_component(major_text, input, "major")?;
        let minor = parse_component(minor_text, input, "minor")?;
        let patch = parse_component(patch_text, input, "patch")?;
        let prerelease = match prerelease_text {
            Some(text) => parse_prerelease(text, input)?,
            None => Vec::new(),
        };
        Ok(Self {
            major,
            minor,
            patch,
            prerelease,
        })
    }

    /// Whether this is a prerelease version.
    #[must_use]
    pub fn is_prerelease(&self) -> bool {
        !self.prerelease.is_empty()
    }
}

impl fmt::Display for Version {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.prerelease.is_empty() {
            write!(formatter, "-{}", self.prerelease.join("."))?;
        }
        Ok(())
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        let core =
            (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch));
        if core != Ordering::Equal {
            return core;
        }
        match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
            (true, true) => Ordering::Equal,
            // A release outranks every prerelease of the same triple.
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                let left = self.prerelease.iter().map(|id| prerelease_id(id));
                let right = other.prerelease.iter().map(|id| prerelease_id(id));
                for (a, b) in left.zip(right) {
                    let ordering = match (&a, &b) {
                        (PrereleaseId::Numeric(x), PrereleaseId::Numeric(y)) => x.cmp(y),
                        (PrereleaseId::Numeric(_), PrereleaseId::Alphanumeric(_)) => Ordering::Less,
                        (PrereleaseId::Alphanumeric(_), PrereleaseId::Numeric(_)) => {
                            Ordering::Greater
                        }
                        (PrereleaseId::Alphanumeric(x), PrereleaseId::Alphanumeric(y)) => x.cmp(y),
                    };
                    if ordering != Ordering::Equal {
                        return ordering;
                    }
                }
                self.prerelease.len().cmp(&other.prerelease.len())
            }
        }
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The operator of one expanded comparator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Eq,
    Gt,
    Ge,
    Lt,
    Le,
}

/// One comparator as written (for `Display`), keeping partial precision.
#[derive(Debug, Clone)]
struct WrittenComparator {
    symbol: &'static str,
    /// The dotted numeric parts exactly as specified (1 to 3).
    parts: Vec<String>,
    prerelease: Vec<String>,
}

impl fmt::Display for WrittenComparator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}{}", self.symbol, self.parts.join("."))?;
        if !self.prerelease.is_empty() {
            write!(formatter, "-{}", self.prerelease.join("."))?;
        }
        Ok(())
    }
}

/// A parsed version constraint: an AND of comparators.
#[derive(Debug, Clone)]
pub struct Constraint {
    /// Expanded comparators actually tested by [`Self::matches`].
    expanded: Vec<(Op, Version)>,
    /// Comparators as written, for the canonical `Display`.
    written: Vec<WrittenComparator>,
}

fn checked_bump(version: &Version, which: usize, input: &str) -> Result<Version, VersionError> {
    let mut bumped = [version.major, version.minor, version.patch];
    bumped[which] = bumped[which].checked_add(1).ok_or_else(|| {
        VersionError::new(format!(
            "invalid constraint `{input}`: version component out of range"
        ))
    })?;
    for slot in bumped.iter_mut().skip(which + 1) {
        *slot = 0;
    }
    Ok(Version {
        major: bumped[0],
        minor: bumped[1],
        patch: bumped[2],
        prerelease: Vec::new(),
    })
}

impl Constraint {
    /// Parses a constraint: comparators separated by commas and/or
    /// whitespace, each an optional operator (`=`, `^`, `~`, `>`, `>=`, `<`,
    /// `<=`; bare means `^`) followed by a full or partial version.
    ///
    /// # Errors
    ///
    /// Returns [`VersionError`] for an empty constraint, `*`, `||`, a hyphen
    /// range, a `+build` suffix, a malformed version, or an unknown operator.
    pub fn parse(input: &str) -> Result<Self, VersionError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(VersionError::new(
                "invalid version constraint: the constraint is empty".to_owned(),
            ));
        }
        if trimmed.contains('*') {
            return Err(VersionError::new(format!(
                "invalid version constraint `{input}`: `*` is not supported"
            )));
        }
        if trimmed.contains("||") {
            return Err(VersionError::new(format!(
                "invalid version constraint `{input}`: `||` unions are not supported"
            )));
        }
        // Tokens: split on commas and whitespace, then re-join a bare
        // operator token (`>= 1.2.3`) with the version token after it.
        let mut tokens: Vec<String> = Vec::new();
        for raw in trimmed.split(|c: char| c == ',' || c.is_whitespace()) {
            if raw.is_empty() {
                continue;
            }
            if raw == "-" {
                return Err(VersionError::new(format!(
                    "invalid version constraint `{input}`: hyphen ranges are not supported"
                )));
            }
            tokens.push(raw.to_owned());
        }
        let mut comparators: Vec<String> = Vec::new();
        let mut index = 0;
        while index < tokens.len() {
            let token = &tokens[index];
            if matches!(token.as_str(), "=" | "^" | "~" | ">" | ">=" | "<" | "<=") {
                let Some(next) = tokens.get(index + 1) else {
                    return Err(VersionError::new(format!(
                        "invalid version constraint `{input}`: `{token}` has no version"
                    )));
                };
                comparators.push(format!("{token}{next}"));
                index += 2;
            } else {
                comparators.push(token.clone());
                index += 1;
            }
        }
        if comparators.is_empty() {
            return Err(VersionError::new(format!(
                "invalid version constraint `{input}`: the constraint is empty"
            )));
        }

        let mut expanded = Vec::new();
        let mut written = Vec::new();
        for comparator in &comparators {
            expand_comparator(comparator, input, &mut expanded, &mut written)?;
        }
        Ok(Self { expanded, written })
    }

    /// Whether `version` satisfies every comparator, with prerelease gating:
    /// a prerelease candidate matches only if some comparator names the same
    /// `MAJOR.MINOR.PATCH` triple with a prerelease.
    #[must_use]
    pub fn matches(&self, version: &Version) -> bool {
        for (op, bound) in &self.expanded {
            let ordering = version.cmp(bound);
            let ok = match op {
                Op::Eq => ordering == Ordering::Equal,
                Op::Gt => ordering == Ordering::Greater,
                Op::Ge => ordering != Ordering::Less,
                Op::Lt => ordering == Ordering::Less,
                Op::Le => ordering != Ordering::Greater,
            };
            if !ok {
                return false;
            }
        }
        if version.is_prerelease() {
            let gated_in = self.expanded.iter().any(|(_, bound)| {
                bound.is_prerelease()
                    && bound.major == version.major
                    && bound.minor == version.minor
                    && bound.patch == version.patch
            });
            if !gated_in {
                return false;
            }
        }
        true
    }
}

impl fmt::Display for Constraint {
    /// The comparators joined with `, `, each in its written operator form
    /// (a bare version displays with its implicit `^`).
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, comparator) in self.written.iter().enumerate() {
            if index > 0 {
                write!(formatter, ", ")?;
            }
            write!(formatter, "{comparator}")?;
        }
        Ok(())
    }
}

/// Expands one written comparator into `expanded`, recording its spelling.
fn expand_comparator(
    comparator: &str,
    input: &str,
    expanded: &mut Vec<(Op, Version)>,
    written: &mut Vec<WrittenComparator>,
) -> Result<(), VersionError> {
    let (symbol, rest): (&'static str, &str) = if let Some(stripped) = comparator.strip_prefix(">=")
    {
        (">=", stripped)
    } else if let Some(stripped) = comparator.strip_prefix("<=") {
        ("<=", stripped)
    } else if let Some(stripped) = comparator.strip_prefix('=') {
        ("=", stripped)
    } else if let Some(stripped) = comparator.strip_prefix('^') {
        ("^", stripped)
    } else if let Some(stripped) = comparator.strip_prefix('~') {
        ("~", stripped)
    } else if let Some(stripped) = comparator.strip_prefix('>') {
        (">", stripped)
    } else if let Some(stripped) = comparator.strip_prefix('<') {
        ("<", stripped)
    } else if comparator.starts_with('!') {
        return Err(VersionError::new(format!(
            "invalid version constraint `{input}`: unsupported operator in `{comparator}`"
        )));
    } else {
        ("^", comparator)
    };
    if rest.is_empty() {
        return Err(VersionError::new(format!(
            "invalid version constraint `{input}`: `{comparator}` has no version"
        )));
    }
    if rest.contains('+') {
        return Err(VersionError::new(format!(
            "invalid version constraint `{input}`: build metadata (`+...`) is not supported"
        )));
    }
    let (core, prerelease_text) = match rest.split_once('-') {
        Some((core, rest_pre)) => (core, Some(rest_pre)),
        None => (rest, None),
    };
    let part_texts: Vec<&str> = core.split('.').collect();
    if part_texts.len() > 3 || part_texts.iter().any(|part| part.is_empty()) {
        return Err(VersionError::new(format!(
            "invalid version constraint `{input}`: `{comparator}` is not a valid version"
        )));
    }
    let specified = part_texts.len();
    let mut numbers = [0_u64; 3];
    for (slot, text) in numbers.iter_mut().zip(part_texts.iter()) {
        *slot = parse_component(text, comparator, "version").map_err(|error| {
            VersionError::new(format!("invalid version constraint `{input}`: {error}"))
        })?;
    }
    let prerelease = match prerelease_text {
        Some(text) => parse_prerelease(text, comparator).map_err(|error| {
            VersionError::new(format!("invalid version constraint `{input}`: {error}"))
        })?,
        None => Vec::new(),
    };
    if !prerelease.is_empty() && specified < 3 {
        return Err(VersionError::new(format!(
            "invalid version constraint `{input}`: `{comparator}` has a prerelease on a partial version"
        )));
    }
    let low = Version {
        major: numbers[0],
        minor: numbers[1],
        patch: numbers[2],
        prerelease: prerelease.clone(),
    };
    written.push(WrittenComparator {
        symbol,
        parts: part_texts.iter().map(|part| (*part).to_owned()).collect(),
        prerelease: prerelease.clone(),
    });
    match symbol {
        "=" => {
            if specified == 3 {
                expanded.push((Op::Eq, low));
            } else {
                // `=1.2` is the `1.2.x` range: >=1.2.0 <1.3.0.
                let high = checked_bump(&low, specified - 1, input)?;
                expanded.push((Op::Ge, low));
                expanded.push((Op::Lt, high));
            }
        }
        "^" => {
            let high_index = if low.major > 0 || specified == 1 {
                0
            } else if low.minor > 0 || specified == 2 {
                1
            } else {
                2
            };
            let high = checked_bump(&low, high_index, input)?;
            expanded.push((Op::Ge, low));
            expanded.push((Op::Lt, high));
        }
        "~" => {
            let high_index = if specified == 1 { 0 } else { 1 };
            let high = checked_bump(&low, high_index, input)?;
            expanded.push((Op::Ge, low));
            expanded.push((Op::Lt, high));
        }
        ">" => expanded.push((Op::Gt, low)),
        ">=" => expanded.push((Op::Ge, low)),
        "<" => expanded.push((Op::Lt, low)),
        "<=" => expanded.push((Op::Le, low)),
        other => {
            return Err(VersionError::new(format!(
                "invalid version constraint `{input}`: unsupported operator `{other}`"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Constraint, Version};

    fn version(text: &str) -> Version {
        Version::parse(text).expect("valid version")
    }

    fn req(text: &str) -> Constraint {
        Constraint::parse(text).expect("valid constraint")
    }

    #[test]
    fn versions_parse_and_display_canonically() {
        for text in [
            "0.0.0",
            "1.2.3",
            "10.20.30",
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-0.3.7",
            "1.0.0-x-y-z.-",
            "1.0.0-rc.1",
        ] {
            let parsed = version(text);
            assert_eq!(parsed.to_string(), text, "{text}");
        }
        let parsed = version("1.2.3-beta.4");
        assert_eq!(parsed.major, 1);
        assert_eq!(parsed.minor, 2);
        assert_eq!(parsed.patch, 3);
        assert_eq!(parsed.prerelease, ["beta", "4"]);
        assert!(parsed.is_prerelease());
        assert!(!version("1.2.3").is_prerelease());
    }

    #[test]
    fn malformed_versions_are_rejected() {
        for text in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "v1.2.3",
            "1.2.x",
            "1.2.3+build",
            "1.2.3+",
            "1.2.3-",
            "1.2.3-alpha..1",
            "1.2.3-alpha.01",
            "1.2.3-alpha_beta",
            "1.2.3-alpha/beta",
            "18446744073709551616.0.0",
            "-1.2.3",
            "1..3",
            "1.2.3 ",
        ] {
            assert!(Version::parse(text).is_err(), "`{text}` must be rejected");
        }
    }

    #[test]
    fn precedence_follows_semver() {
        // The ordering example from semver.org §11.
        let ordered = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
        ];
        for pair in ordered.windows(2) {
            let (lower, higher) = (version(pair[0]), version(pair[1]));
            assert!(lower < higher, "{} < {}", pair[0], pair[1]);
            assert!(higher > lower);
            assert_ne!(lower, higher);
        }
        assert!(version("2.0.0") > version("1.999.999"));
        assert!(version("1.3.0") > version("1.2.999"));
        assert!(version("1.2.4") > version("1.2.3"));
        // Numeric identifiers sort before alphanumeric ones, numerically.
        assert!(version("1.0.0-1") < version("1.0.0-alpha"));
        assert!(version("1.0.0-2") < version("1.0.0-10"));
        // Equality is identity of the canonical text.
        assert_eq!(version("1.0.0-alpha.1"), version("1.0.0-alpha.1"));
    }

    fn matches(req_text: &str, version_text: &str) -> bool {
        req(req_text).matches(&version(version_text))
    }

    #[test]
    fn caret_ranges_follow_the_specified_table() {
        let cases: &[(&str, &[&str], &[&str])] = &[
            ("^1.2.3", &["1.2.3", "1.9.9"], &["1.2.2", "2.0.0"]),
            ("^0.2.3", &["0.2.3", "0.2.9"], &["0.2.2", "0.3.0"]),
            ("^0.0.3", &["0.0.3"], &["0.0.2", "0.0.4"]),
            ("^0", &["0.0.0", "0.9.9"], &["1.0.0"]),
            ("^0.2", &["0.2.0", "0.2.1"], &["0.1.9", "0.3.0"]),
            ("^1.2", &["1.2.0", "1.9.0"], &["1.1.9", "2.0.0"]),
            ("^1", &["1.0.0", "1.9.9"], &["0.9.9", "2.0.0"]),
            ("^0.0", &["0.0.9"], &["0.1.0"]),
            ("1.2.3", &["1.2.3", "1.5.0"], &["2.0.0"]),
        ];
        for &(req, yes, no) in cases {
            for text in yes {
                assert!(matches(req, text), "{req} should match {text}");
            }
            for text in no {
                assert!(!matches(req, text), "{req} should not match {text}");
            }
        }
    }

    #[test]
    fn tilde_and_plain_comparators_match_their_ranges() {
        let cases: &[(&str, &[&str], &[&str])] = &[
            ("~1.2.3", &["1.2.3", "1.2.9"], &["1.2.2", "1.3.0"]),
            ("~1.2", &["1.2.0", "1.2.9"], &["1.1.9", "1.3.0"]),
            ("~1", &["1.0.0", "1.9.9"], &["0.9.9", "2.0.0"]),
            ("~0.2.3", &["0.2.3", "0.2.9"], &["0.3.0"]),
            ("=1.2.3", &["1.2.3"], &["1.2.2", "1.2.4", "1.3.0"]),
            ("=1.2", &["1.2.0", "1.2.9"], &["1.1.9", "1.3.0"]),
            (">1.2.3", &["1.2.4", "2.0.0"], &["1.2.3", "1.2.2"]),
            (">=1.2.3", &["1.2.3", "2.0.0"], &["1.2.2"]),
            ("<1.2.3", &["1.2.2", "0.0.1"], &["1.2.3", "1.2.4"]),
            ("<=1.2.3", &["1.2.3", "1.2.2"], &["1.2.4"]),
            (">1.2", &["1.2.1"], &["1.2.0"]),
            ("<=1.2", &["1.2.0"], &["1.2.1"]),
            (">=1.2.3, <1.3.0", &["1.2.9"], &["1.3.0", "1.2.2"]),
            (">=1.2.3 <1.3.0", &["1.2.9"], &["1.3.0"]),
            (">= 1.2.3, < 1.3.0", &["1.2.9"], &["1.3.0"]),
            (">1.0.0, <2.0.0", &["1.5.0"], &["1.0.0", "2.0.0"]),
        ];
        for &(req, yes, no) in cases {
            for text in yes {
                assert!(matches(req, text), "{req} should match {text}");
            }
            for text in no {
                assert!(!matches(req, text), "{req} should not match {text}");
            }
        }
    }

    #[test]
    fn prereleases_match_only_when_gated_in() {
        // No comparator names this triple with a prerelease: gated out even
        // though the range brackets it.
        assert!(!matches("^1.2.3", "1.2.4-beta.1"));
        assert!(!matches(">=1.0.0 <2.0.0", "1.5.0-rc.1"));
        assert!(!matches("^1.2.3", "2.0.0-alpha"));
        // A comparator on the same triple with a prerelease gates it in.
        assert!(matches(">=1.2.3-alpha", "1.2.3-beta.1"));
        assert!(matches(">=1.2.3-alpha", "1.2.3"));
        assert!(matches("^1.2.3-alpha", "1.2.3"));
        assert!(!matches("^1.2.3-alpha", "1.2.4-beta.1"));
        assert!(!matches(">=1.2.3-alpha", "1.2.3-0"));
        // Exact prerelease equality.
        assert!(matches("=1.2.3-alpha.1", "1.2.3-alpha.1"));
        assert!(!matches("=1.2.3-alpha.1", "1.2.3-alpha.2"));
        assert!(!matches("=1.2.3-alpha.1", "1.2.3"));
    }

    #[test]
    fn malformed_constraints_are_rejected() {
        for text in [
            "",
            "   ",
            "*",
            "1.*",
            ">=1.2.3 || <1.0.0",
            "1.2.3 - 2.0.0",
            "1.2.3-2.0.0 - 3.0.0",
            "^",
            ">=",
            ">= ",
            "!=1.2.3",
            "!1.2.3",
            "^1.2.3.4",
            "^01.2.3",
            "^1.2.3+build",
            "^1.2-alpha",
            "^x.y.z",
            ",",
            "^18446744073709551615",
        ] {
            assert!(
                Constraint::parse(text).is_err(),
                "`{text}` must be rejected"
            );
        }
    }

    #[test]
    fn constraints_display_canonically_and_round_trip() {
        for text in [
            "^1.2.3",
            "1.2.3",
            "^0.2",
            "^0",
            "~1.2",
            "=1.2.3-alpha.1",
            ">=1.2.3, <2.0.0",
            ">1.0.0 <=2.0.0",
        ] {
            let parsed = req(text);
            let reparsed = req(&parsed.to_string());
            for candidate in ["0.0.3", "1.2.3", "1.2.3-alpha.1", "2.0.0"] {
                assert_eq!(
                    parsed.matches(&version(candidate)),
                    reparsed.matches(&version(candidate)),
                    "{text} via `{parsed}` vs {candidate}"
                );
            }
        }
        // A bare version displays with its implicit caret; a spaced operator
        // displays joined.
        assert_eq!(req("1.2.3").to_string(), "^1.2.3");
        assert_eq!(req(">= 1.2.3, < 2.0.0").to_string(), ">=1.2.3, <2.0.0");
        assert_eq!(req("^0.2").to_string(), "^0.2");
    }
}
