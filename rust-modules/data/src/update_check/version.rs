//! Application version parsing, channel classification, and semver precedence.
//!
//! Covers the exact four shapes emitted by `rust-modules/build.rs::emit_version`:
//! - `X.Y.Z` (`Channel::Stable`, `Pre::Release`)
//! - `X.Y.Z-rc.N` (`Channel::Rc`, `Pre::Rc(N)`)
//! - `X.Y.Z-nightly-YYYYMMDD` (`Channel::Nightly`, `Pre::Nightly(YYYYMMDD)`)
//! - `X.Y.Z-dev` (`Channel::Dev`, `Pre::Dev`)
//!
//! Unlike [`crate::hudpacks::Semver`], which strips pre-release suffixes by design so any build
//! targeting a release evaluates HUD-format compatibility identically, `AppVersion` keeps and
//! orders pre-release labels per semver (`0.10.0-rc.1 < 0.10.0`).

use std::fmt;

/// Release channel derived from an [`AppVersion`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Channel {
    Dev,
    Nightly,
    Rc,
    Stable,
}

/// Pre-release classification, ordered by semver precedence for the same `MAJOR.MINOR.PATCH`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Pre {
    Dev,
    Nightly(u32),
    Rc(u16),
    Release,
}

/// Parsed application or feed version with exact channel classification and total ordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AppVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Pre,
}

/// Whether `n` matches the positive non-leading-zero RC number rule in `src/release_line.rs`.
pub fn is_rc_number(n: &str) -> bool {
    !n.is_empty() && n.len() <= 4 && n.bytes().all(|b| b.is_ascii_digit()) && !n.starts_with('0')
}

/// Whether `date` matches the 8-digit `YYYYMMDD` nightly stamp rule in `src/release_line.rs`.
pub fn is_nightly_date(date: &str) -> bool {
    date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit())
}

fn parse_plain_u64(part: &str) -> Option<u64> {
    let valid = !part.is_empty()
        && part.bytes().all(|b| b.is_ascii_digit())
        && (part == "0" || !part.starts_with('0'));
    if valid {
        part.parse().ok()
    } else {
        None
    }
}

impl AppVersion {
    /// Parse one of the four shipped `PLX_VERSION` shapes (`X.Y.Z`, `-rc.N`, `-nightly-YYYYMMDD`,
    /// or `-dev`). Rejects leading zeros, `+` metadata, whitespace, or unrecognised suffixes.
    pub fn parse(text: &str) -> Option<Self> {
        if text.is_empty() || text.contains('+') {
            return None;
        }
        let (core, suffix) = match text.split_once('-') {
            Some((head, tail)) => (head, Some(tail)),
            None => (text, None),
        };
        let mut parts = core.split('.');
        let major = parse_plain_u64(parts.next()?)?;
        let minor = parse_plain_u64(parts.next()?)?;
        let patch = parse_plain_u64(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        let pre = match suffix {
            None => Pre::Release,
            Some("dev") => Pre::Dev,
            Some(rest) => {
                if let Some(date) = rest.strip_prefix("nightly-") {
                    if !is_nightly_date(date) {
                        return None;
                    }
                    Pre::Nightly(date.parse().ok()?)
                } else if let Some(rc) = rest.strip_prefix("rc.") {
                    if !is_rc_number(rc) {
                        return None;
                    }
                    Pre::Rc(rc.parse().ok()?)
                } else {
                    return None;
                }
            }
        };
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    /// Parse a strict stable release version (`X.Y.Z` with `Pre::Release`).
    pub fn parse_release(text: &str) -> Option<Self> {
        match Self::parse(text) {
            Some(v) if matches!(v.pre, Pre::Release) => Some(v),
            Some(_) | None => None,
        }
    }

    /// Channel corresponding to this version's pre-release label.
    pub fn channel(self) -> Channel {
        match self.pre {
            Pre::Dev => Channel::Dev,
            Pre::Nightly(_) => Channel::Nightly,
            Pre::Rc(_) => Channel::Rc,
            Pre::Release => Channel::Stable,
        }
    }

    /// Whether builds reporting this version check for stable updates by default (`Stable` and `Rc`).
    pub fn checks_by_default(self) -> bool {
        match self.channel() {
            Channel::Stable | Channel::Rc => true,
            Channel::Nightly | Channel::Dev => false,
        }
    }
}

impl fmt::Display for AppVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.pre {
            Pre::Release => write!(f, "{}.{}.{}", self.major, self.minor, self.patch),
            Pre::Dev => write!(f, "{}.{}.{}-dev", self.major, self.minor, self.patch),
            Pre::Nightly(date) => {
                write!(f, "{}.{}.{}-nightly-{date:08}", self.major, self.minor, self.patch)
            }
            Pre::Rc(n) => write!(f, "{}.{}.{}-rc.{n}", self.major, self.minor, self.patch),
        }
    }
}
