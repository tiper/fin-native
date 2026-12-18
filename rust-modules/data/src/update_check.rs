#![deny(clippy::wildcard_enum_match_arm)]
//! Pure Sans-IO state machine for in-app stable-update notifications (discussion #1607).
//!
//! Performs zero file, network, clock, or registry IO: callers supply clock readings and frame
//! deltas via [`Event::Tick`] and execute emitted [`UpdateEffect`] values through external runners.

pub mod version;

pub use version::{AppVersion, Channel, Pre};

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

/// Production endpoint hosting the static stable-release pointer.
pub const DEFAULT_ENDPOINT: &str = "https://plyn.tv/releases/latest.json";
/// Fallback URL shown in the update panel when a feed omits `release_url` or fails host checks.
pub const FALLBACK_RELEASE_URL: &str = "https://plyn.tv/install/";
/// Minimum elapsed wall seconds between network checks (12 hours).
pub const CHECK_INTERVAL_S: i64 = 12 * 60 * 60;
/// Minimum elapsed monotonic milliseconds between network checks (12 hours).
pub const CHECK_INTERVAL_MS: u64 = 12 * 60 * 60 * 1000;
/// Clock jitter tolerance before a backwards wall-clock jump forces an immediate re-check.
pub const BACKWARDS_CLOCK_SLACK_S: i64 = 5 * 60;
/// Retry delay in milliseconds after a failed persistence attempt (`Persisted { ok: false }`).
pub const PERSIST_RETRY_MS: u32 = 30_000;
/// Maximum accepted HTTP response payload size for `latest.json` (4 KiB).
pub const FEED_BYTE_LIMIT: usize = 4 * 1024;
/// Maximum accepted local `update-check.json` file size (4 KiB).
pub const STORED_BYTE_LIMIT: usize = 4 * 1024;
/// Maximum accepted byte length of a sanitized `release_url`, guaranteeing every
/// [`Stored::to_json`] encoding stays well within [`STORED_BYTE_LIMIT`].
pub const RELEASE_URL_BYTE_LIMIT: usize = 512;

/// Static boot configuration deciding whether this build checks and which endpoint it queries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    pub checks: bool,
    pub endpoint: String,
}

/// Initialization payload handed to [`UpdateCheck::new`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Init {
    pub current: AppVersion,
    pub policy: Policy,
}

/// Persistent device-level update-check state stored in `update-check.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stored {
    pub enabled: bool,
    pub checked_at_s: Option<i64>,
    pub latest: Option<AppVersion>,
    pub release_url: Option<String>,
    pub toasted: Option<AppVersion>,
    pub seen: Option<AppVersion>,
}

impl Default for Stored {
    fn default() -> Self {
        Self {
            enabled: true,
            checked_at_s: None,
            latest: None,
            release_url: None,
            toasted: None,
            seen: None,
        }
    }
}

impl Stored {
    /// Decode device state softly: missing, oversized, wrong-schema, or garbled JSON returns
    /// [`Stored::default()`], and individual invalid fields fall back to their field defaults.
    pub fn from_json(bytes: &[u8]) -> Self {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Soft<T> {
            Ok(T),
            Bad(IgnoredAny),
        }

        #[derive(Deserialize)]
        struct RawStored {
            version: Option<Soft<u32>>,
            enabled: Option<Soft<bool>>,
            checked_at_s: Option<Soft<i64>>,
            latest: Option<Soft<String>>,
            release_url: Option<Soft<String>>,
            toasted: Option<Soft<String>>,
            seen: Option<Soft<String>>,
        }

        fn unwrap_opt<T>(opt: Option<Soft<T>>) -> Option<T> {
            match opt {
                Some(Soft::Ok(v)) => Some(v),
                Some(Soft::Bad(_)) | None => None,
            }
        }

        if bytes.len() > STORED_BYTE_LIMIT {
            return Self::default();
        }
        let Ok(raw) = serde_json::from_slice::<RawStored>(bytes) else {
            return Self::default();
        };
        if unwrap_opt(raw.version) != Some(1) {
            return Self::default();
        }
        let enabled = match unwrap_opt(raw.enabled) {
            Some(v) => v,
            None => true,
        };
        let checked_at_s = unwrap_opt(raw.checked_at_s);
        let latest = unwrap_opt(raw.latest).and_then(|s| AppVersion::parse_release(&s));
        let release_url = unwrap_opt(raw.release_url).and_then(|u| sanitize_release_url(&u));
        let toasted = unwrap_opt(raw.toasted).and_then(|s| AppVersion::parse_release(&s));
        let seen = unwrap_opt(raw.seen).and_then(|s| AppVersion::parse_release(&s));
        Self {
            enabled,
            checked_at_s,
            latest,
            release_url,
            toasted,
            seen,
        }
    }

    /// Encode this state into compact schema-1 JSON bytes for atomic persistence.
    pub fn to_json(&self) -> Vec<u8> {
        #[derive(Serialize)]
        struct StoredWire {
            version: u32,
            enabled: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            checked_at_s: Option<i64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            latest: Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            release_url: Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            toasted: Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            seen: Option<String>,
        }

        let wire = StoredWire {
            version: 1,
            enabled: self.enabled,
            checked_at_s: self.checked_at_s,
            latest: self.latest.map(|v| v.to_string()),
            release_url: self.release_url.as_deref().and_then(sanitize_release_url),
            toasted: self.toasted.map(|v| v.to_string()),
            seen: self.seen.map(|v| v.to_string()),
        };
        serde_json::to_vec(&wire).unwrap_or_default()
    }
}

/// Parsed available release from `/releases/latest.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feed {
    pub version: AppVersion,
    pub release_url: Option<String>,
}

/// Decoded HTTP 200 payload from `/releases/latest.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedAnswer {
    Latest(Feed),
    NotAvailable,
}

impl Feed {
    /// Parse schema v1 `/releases/latest.json` bytes, rejecting invalid schemas or pre-releases.
    pub fn parse(bytes: &[u8]) -> Option<FeedAnswer> {
        #[derive(Deserialize)]
        struct FeedWire {
            schema: u32,
            available: Option<bool>,
            version: Option<String>,
            release_url: Option<String>,
        }

        if bytes.len() > FEED_BYTE_LIMIT {
            return None;
        }
        let wire: FeedWire = serde_json::from_slice(bytes).ok()?;
        if wire.schema != 1 {
            return None;
        }
        if wire.available == Some(false) {
            return Some(FeedAnswer::NotAvailable);
        }
        let version = AppVersion::parse_release(&wire.version?)?;
        let release_url = wire.release_url.and_then(|u| sanitize_release_url(&u));
        Some(FeedAnswer::Latest(Self {
            version,
            release_url,
        }))
    }
}

/// Keep `url` iff it is printable ASCII without whitespace/quotes/backslashes, fits within
/// [`RELEASE_URL_BYTE_LIMIT`], uses `https://` with no userinfo or explicit port, has no path
/// traversal segments, and points either to `https://plyn.tv` (or any path on it) or to
/// `https://github.com/plyn-tv/plyn/releases` (or a subpath under it).
pub fn sanitize_release_url(url: &str) -> Option<String> {
    if url.len() > RELEASE_URL_BYTE_LIMIT {
        return None;
    }
    if url
        .bytes()
        .any(|b| b <= 0x20 || b >= 0x7f || b == b'"' || b == b'\\')
    {
        return None;
    }
    let rest = url.strip_prefix("https://")?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return None;
    }
    let host = authority.to_ascii_lowercase();
    let tail = &rest[authority_end..];
    let path_end = tail.find(['?', '#']).unwrap_or(tail.len());
    let path = &tail[..path_end];
    let lower_path = path.to_ascii_lowercase();
    if path.split('/').any(|seg| seg == "..")
        || lower_path.contains("%2e")
        || lower_path.contains("%2f")
        || lower_path.contains("%5c")
    {
        return None;
    }
    if host == "plyn.tv" {
        if tail.is_empty() || tail.starts_with('/') {
            return Some(url.to_owned());
        }
        return None;
    }
    if host == "github.com" {
        if path == "/plyn-tv/plyn/releases" || path.starts_with("/plyn-tv/plyn/releases/") {
            return Some(url.to_owned());
        }
        return None;
    }
    None
}

/// Reason a network attempt to fetch `latest.json` did not yield a [`FeedAnswer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FetchFailure {
    Transport,
    HttpStatus(u16),
    Malformed,
}

/// Actionable update offer published to chrome, menus, and panels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub current: AppVersion,
    pub latest: AppVersion,
    pub dot: bool,
    pub release_url: Option<String>,
}

impl Offer {
    /// Return the validated release URL from the feed or [`FALLBACK_RELEASE_URL`].
    pub fn url_or_fallback(&self) -> &str {
        match &self.release_url {
            Some(url) => url.as_str(),
            None => FALLBACK_RELEASE_URL,
        }
    }
}

/// UI-facing snapshot of update-check settings and any active update offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateView {
    pub enabled: bool,
    pub offer: Option<Offer>,
}

impl Default for UpdateView {
    fn default() -> Self {
        Self {
            enabled: true,
            offer: None,
        }
    }
}

/// Inputs accepted by [`UpdateCheck::step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Loaded(Stored),
    Booted,
    Resumed,
    Tick {
        dt_ms: u32,
        now_s: Option<i64>,
    },
    Fetched {
        tag: u64,
        now_s: Option<i64>,
        result: Result<FeedAnswer, FetchFailure>,
    },
    MainUi {
        shown: bool,
        playing: bool,
    },
    MenuShown,
    Enabled(bool),
    Erased,
    Persisted {
        tag: u64,
        ok: bool,
    },
}

/// External IO or notification side effects emitted by [`UpdateCheck::step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateEffect {
    Load,
    Fetch { tag: u64, url: String },
    Persist { tag: u64, stored: Stored },
    Toast { latest: AppVersion },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PersistState {
    Clean,
    InFlight { tag: u64 },
    Retry { wait_ms: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    Loading {
        pending_erased: bool,
        pending_enabled: Option<bool>,
    },
    Ready {
        stored: Stored,
        in_flight_fetch: Option<u64>,
        last_attempt_uptime_ms: Option<u64>,
        last_attempt_s: Option<i64>,
        persist: PersistState,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct State {
    current: AppVersion,
    policy: Policy,
    phase: Phase,
    check_wanted: bool,
    main_ui_shown: bool,
    playing: bool,
    uptime_ms: u64,
    next_tag: u64,
    min_valid_tag: u64,
}

/// Sans-IO machine governing update-check scheduling, caching, toast delivery, and chip dot state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateCheck {
    state: State,
}

fn is_due(
    stored: &Stored,
    uptime_ms: u64,
    last_attempt_uptime_ms: Option<u64>,
    last_attempt_s: Option<i64>,
    now_s: Option<i64>,
) -> bool {
    let wall_confirmed_since_attempt = match (now_s, stored.checked_at_s, last_attempt_s) {
        (Some(now), Some(prev), Some(attempt)) => {
            now.saturating_sub(prev) >= CHECK_INTERVAL_S
                && now.saturating_sub(attempt) >= CHECK_INTERVAL_S
        }
        (Some(now), None, Some(attempt)) => now.saturating_sub(attempt) >= CHECK_INTERVAL_S,
        (Some(_), Some(_), None) | (Some(_), None, None) | (None, _, _) => false,
    };
    if !wall_confirmed_since_attempt {
        if let Some(last) = last_attempt_uptime_ms {
            if uptime_ms.saturating_sub(last) < CHECK_INTERVAL_MS {
                return false;
            }
        }
    }
    match (stored.checked_at_s, now_s) {
        (None, _) | (Some(_), None) => true,
        (Some(prev), Some(now)) => {
            now.saturating_sub(prev) >= CHECK_INTERVAL_S
                || now < prev.saturating_sub(BACKWARDS_CLOCK_SLACK_S)
        }
    }
}

fn needs_toast(
    policy: &Policy,
    stored: &Stored,
    current: AppVersion,
    main_ui_shown: bool,
    playing: bool,
) -> Option<AppVersion> {
    if !main_ui_shown || playing || !stored.enabled || !policy.checks {
        return None;
    }
    let latest = stored.latest?;
    if latest <= current {
        return None;
    }
    let unseen = match stored.toasted {
        Some(t) => t < latest,
        None => true,
    };
    if unseen {
        Some(latest)
    } else {
        None
    }
}

impl UpdateCheck {
    /// Construct a new machine in `Loading` phase and emit [`UpdateEffect::Load`].
    pub fn new(init: Init) -> (Self, Vec<UpdateEffect>) {
        let machine = Self {
            state: State {
                current: init.current,
                policy: init.policy,
                phase: Phase::Loading {
                    pending_erased: false,
                    pending_enabled: None,
                },
                check_wanted: false,
                main_ui_shown: false,
                playing: false,
                uptime_ms: 0,
                next_tag: 0,
                min_valid_tag: 0,
            },
        };
        (machine, vec![UpdateEffect::Load])
    }

    /// Advance the machine by one event, appending any effects to `fx`.
    pub fn step(&mut self, ev: Event, fx: &mut Vec<UpdateEffect>) {
        self.transition(ev, fx);
    }

    /// Whether disk state has finished loading.
    pub fn is_ready(&self) -> bool {
        match &self.state.phase {
            Phase::Loading { .. } => false,
            Phase::Ready { .. } => true,
        }
    }

    /// Effective enabled state of the user toggle (reflects pending overrides while loading).
    pub fn enabled(&self) -> bool {
        match &self.state.phase {
            Phase::Loading {
                pending_enabled, ..
            } => match pending_enabled {
                Some(on) => *on,
                None => true,
            },
            Phase::Ready { stored, .. } => stored.enabled,
        }
    }

    /// Active update offer, if loaded, enabled, allowed by build policy, and newer than `current`.
    pub fn offer(&self) -> Option<Offer> {
        match &self.state.phase {
            Phase::Loading { .. } => None,
            Phase::Ready { stored, .. } => {
                if !stored.enabled || !self.state.policy.checks {
                    return None;
                }
                let latest = stored.latest?;
                if latest <= self.state.current {
                    return None;
                }
                let dot = match stored.seen {
                    Some(seen) => seen < latest,
                    None => true,
                };
                let release_url = match &stored.release_url {
                    Some(url) => Some(url.clone()),
                    None => None,
                };
                Some(Offer {
                    current: self.state.current,
                    latest,
                    dot,
                    release_url,
                })
            }
        }
    }

    /// Snapshot consumed by `ScreenInputs`.
    pub fn view(&self) -> UpdateView {
        UpdateView {
            enabled: self.enabled(),
            offer: self.offer(),
        }
    }

    fn transition(&mut self, ev: Event, fx: &mut Vec<UpdateEffect>) {
        match ev {
            Event::Booted => {
                self.state.check_wanted = true;
            }
            Event::Resumed => {
                self.state.check_wanted = true;
                if let Phase::Ready {
                    stored,
                    in_flight_fetch,
                    last_attempt_uptime_ms,
                    last_attempt_s,
                    persist: PersistState::Retry { .. },
                } = &self.state.phase
                {
                    self.state.phase = Phase::Ready {
                        stored: stored.clone(),
                        in_flight_fetch: *in_flight_fetch,
                        last_attempt_uptime_ms: *last_attempt_uptime_ms,
                        last_attempt_s: *last_attempt_s,
                        persist: PersistState::Retry { wait_ms: 0 },
                    };
                }
            }
            Event::MainUi { shown, playing } => {
                self.state.main_ui_shown = shown;
                self.state.playing = playing;
                if let Phase::Ready {
                    stored,
                    in_flight_fetch,
                    last_attempt_uptime_ms,
                    last_attempt_s,
                    persist: _,
                } = &self.state.phase
                {
                    if let Some(latest) = needs_toast(
                        &self.state.policy,
                        stored,
                        self.state.current,
                        self.state.main_ui_shown,
                        self.state.playing,
                    ) {
                        let mut next_stored = stored.clone();
                        next_stored.toasted = Some(latest);
                        let in_flight = *in_flight_fetch;
                        let last_up = *last_attempt_uptime_ms;
                        let last_s = *last_attempt_s;
                        self.state.next_tag = self.state.next_tag.wrapping_add(1);
                        let tag = self.state.next_tag;
                        fx.push(UpdateEffect::Toast { latest });
                        fx.push(UpdateEffect::Persist {
                            tag,
                            stored: next_stored.clone(),
                        });
                        self.state.phase = Phase::Ready {
                            stored: next_stored,
                            in_flight_fetch: in_flight,
                            last_attempt_uptime_ms: last_up,
                            last_attempt_s: last_s,
                            persist: PersistState::InFlight { tag },
                        };
                    }
                }
            }
            Event::Loaded(disk) => {
                let (pending_erased, pending_enabled) = match &self.state.phase {
                    Phase::Loading {
                        pending_erased,
                        pending_enabled,
                    } => (*pending_erased, *pending_enabled),
                    Phase::Ready { .. } => return,
                };
                let mut resolved = if pending_erased {
                    Stored::default()
                } else {
                    Stored {
                        release_url: disk.release_url.as_deref().and_then(sanitize_release_url),
                        ..disk
                    }
                };
                let mut should_persist = false;
                if let Some(en) = pending_enabled {
                    if resolved.enabled != en || pending_erased {
                        should_persist = true;
                    }
                    resolved.enabled = en;
                }
                if let Some(latest) = needs_toast(
                    &self.state.policy,
                    &resolved,
                    self.state.current,
                    self.state.main_ui_shown,
                    self.state.playing,
                ) {
                    resolved.toasted = Some(latest);
                    fx.push(UpdateEffect::Toast { latest });
                    should_persist = true;
                }
                let persist = if should_persist {
                    self.state.next_tag = self.state.next_tag.wrapping_add(1);
                    let tag = self.state.next_tag;
                    fx.push(UpdateEffect::Persist {
                        tag,
                        stored: resolved.clone(),
                    });
                    PersistState::InFlight { tag }
                } else {
                    PersistState::Clean
                };
                self.state.phase = Phase::Ready {
                    stored: resolved,
                    in_flight_fetch: None,
                    last_attempt_uptime_ms: None,
                    last_attempt_s: None,
                    persist,
                };
            }
            Event::Tick { dt_ms, now_s } => {
                self.state.uptime_ms = self.state.uptime_ms.saturating_add(u64::from(dt_ms));
                let Phase::Ready {
                    stored,
                    in_flight_fetch,
                    last_attempt_uptime_ms,
                    last_attempt_s,
                    persist,
                } = &self.state.phase
                else {
                    return;
                };
                let mut next_persist = *persist;
                let mut persist_changed = false;
                let mut next_in_flight = *in_flight_fetch;
                let mut next_last_up = *last_attempt_uptime_ms;
                let mut next_last_s = *last_attempt_s;
                let next_stored = stored.clone();

                match next_persist {
                    PersistState::Clean | PersistState::InFlight { .. } => {}
                    PersistState::Retry { wait_ms } => {
                        let remaining = wait_ms.saturating_sub(dt_ms);
                        if remaining == 0 {
                            self.state.next_tag = self.state.next_tag.wrapping_add(1);
                            let tag = self.state.next_tag;
                            next_persist = PersistState::InFlight { tag };
                            persist_changed = true;
                            fx.push(UpdateEffect::Persist {
                                tag,
                                stored: next_stored.clone(),
                            });
                        } else {
                            next_persist = PersistState::Retry { wait_ms: remaining };
                            persist_changed = true;
                        }
                    }
                }

                let mut fetch_started = false;
                if self.state.check_wanted {
                    let should_fetch = stored.enabled
                        && self.state.policy.checks
                        && in_flight_fetch.is_none()
                        && is_due(
                            stored,
                            self.state.uptime_ms,
                            *last_attempt_uptime_ms,
                            *last_attempt_s,
                            now_s,
                        );
                    self.state.check_wanted = false;
                    if should_fetch {
                        self.state.next_tag = self.state.next_tag.wrapping_add(1);
                        let tag = self.state.next_tag;
                        next_in_flight = Some(tag);
                        next_last_up = Some(self.state.uptime_ms);
                        next_last_s = now_s;
                        fetch_started = true;
                        fx.push(UpdateEffect::Fetch {
                            tag,
                            url: self.state.policy.endpoint.clone(),
                        });
                    }
                }

                if persist_changed || fetch_started {
                    self.state.phase = Phase::Ready {
                        stored: next_stored,
                        in_flight_fetch: next_in_flight,
                        last_attempt_uptime_ms: next_last_up,
                        last_attempt_s: next_last_s,
                        persist: next_persist,
                    };
                }
            }
            Event::Fetched { tag, now_s, result } => {
                let (mut next_stored, last_up, mut next_last_s, current_persist) =
                    match &self.state.phase {
                        Phase::Loading { .. } => return,
                        Phase::Ready {
                            stored,
                            in_flight_fetch,
                            last_attempt_uptime_ms,
                            last_attempt_s,
                            persist,
                        } => {
                            if *in_flight_fetch != Some(tag) || tag <= self.state.min_valid_tag {
                                return;
                            }
                            (
                                stored.clone(),
                                *last_attempt_uptime_ms,
                                *last_attempt_s,
                                *persist,
                            )
                        }
                    };
                let mut changed = false;
                if let Some(t) = now_s {
                    next_last_s = Some(t);
                    if next_stored.checked_at_s != Some(t) {
                        next_stored.checked_at_s = Some(t);
                        changed = true;
                    }
                }
                match result {
                    Ok(FeedAnswer::Latest(feed)) => {
                        let sanitized_url =
                            feed.release_url.as_deref().and_then(sanitize_release_url);
                        if matches!(feed.version.pre, Pre::Release)
                            && (next_stored.latest != Some(feed.version)
                                || next_stored.release_url != sanitized_url)
                        {
                            next_stored.latest = Some(feed.version);
                            next_stored.release_url = sanitized_url;
                            changed = true;
                        }
                    }
                    Ok(FeedAnswer::NotAvailable)
                    | Err(
                        FetchFailure::Transport
                        | FetchFailure::HttpStatus(_)
                        | FetchFailure::Malformed,
                    ) => {}
                }
                if let Some(latest) = needs_toast(
                    &self.state.policy,
                    &next_stored,
                    self.state.current,
                    self.state.main_ui_shown,
                    self.state.playing,
                ) {
                    next_stored.toasted = Some(latest);
                    fx.push(UpdateEffect::Toast { latest });
                    changed = true;
                }
                let next_persist = if changed {
                    self.state.next_tag = self.state.next_tag.wrapping_add(1);
                    let persist_tag = self.state.next_tag;
                    fx.push(UpdateEffect::Persist {
                        tag: persist_tag,
                        stored: next_stored.clone(),
                    });
                    PersistState::InFlight { tag: persist_tag }
                } else {
                    current_persist
                };
                self.state.phase = Phase::Ready {
                    stored: next_stored,
                    in_flight_fetch: None,
                    last_attempt_uptime_ms: last_up,
                    last_attempt_s: next_last_s,
                    persist: next_persist,
                };
            }
            Event::MenuShown => {
                if !self.state.policy.checks {
                    return;
                }
                let (next_stored, in_flight, last_up, last_s) = match &self.state.phase {
                    Phase::Loading { .. } => return,
                    Phase::Ready {
                        stored,
                        in_flight_fetch,
                        last_attempt_uptime_ms,
                        last_attempt_s,
                        persist: _,
                    } => {
                        if !stored.enabled {
                            return;
                        }
                        let Some(latest) = stored.latest else {
                            return;
                        };
                        if latest <= self.state.current {
                            return;
                        }
                        let unseen = match stored.seen {
                            Some(seen) => seen < latest,
                            None => true,
                        };
                        if !unseen {
                            return;
                        }
                        let mut next = stored.clone();
                        next.seen = Some(latest);
                        (next, *in_flight_fetch, *last_attempt_uptime_ms, *last_attempt_s)
                    }
                };
                self.state.next_tag = self.state.next_tag.wrapping_add(1);
                let tag = self.state.next_tag;
                fx.push(UpdateEffect::Persist {
                    tag,
                    stored: next_stored.clone(),
                });
                self.state.phase = Phase::Ready {
                    stored: next_stored,
                    in_flight_fetch: in_flight,
                    last_attempt_uptime_ms: last_up,
                    last_attempt_s: last_s,
                    persist: PersistState::InFlight { tag },
                };
            }
            Event::Enabled(on) => match &self.state.phase {
                Phase::Loading { pending_erased, .. } => {
                    let erased = *pending_erased;
                    self.state.phase = Phase::Loading {
                        pending_erased: erased,
                        pending_enabled: Some(on),
                    };
                }
                Phase::Ready {
                    stored,
                    in_flight_fetch,
                    last_attempt_uptime_ms,
                    last_attempt_s,
                    persist: _,
                } => {
                    if stored.enabled == on {
                        return;
                    }
                    let mut next_stored = stored.clone();
                    next_stored.enabled = on;
                    let last_up = *last_attempt_uptime_ms;
                    let last_s = *last_attempt_s;
                    let next_in_flight = if !on {
                        self.state.min_valid_tag = self.state.next_tag;
                        self.state.check_wanted = false;
                        None
                    } else {
                        self.state.check_wanted = true;
                        if let Some(latest) = needs_toast(
                            &self.state.policy,
                            &next_stored,
                            self.state.current,
                            self.state.main_ui_shown,
                            self.state.playing,
                        ) {
                            next_stored.toasted = Some(latest);
                            fx.push(UpdateEffect::Toast { latest });
                        }
                        *in_flight_fetch
                    };
                    self.state.next_tag = self.state.next_tag.wrapping_add(1);
                    let tag = self.state.next_tag;
                    fx.push(UpdateEffect::Persist {
                        tag,
                        stored: next_stored.clone(),
                    });
                    self.state.phase = Phase::Ready {
                        stored: next_stored,
                        in_flight_fetch: next_in_flight,
                        last_attempt_uptime_ms: last_up,
                        last_attempt_s: last_s,
                        persist: PersistState::InFlight { tag },
                    };
                }
            },
            Event::Erased => match &self.state.phase {
                Phase::Loading { .. } => {
                    self.state.phase = Phase::Loading {
                        pending_erased: true,
                        pending_enabled: None,
                    };
                    self.state.check_wanted = false;
                }
                Phase::Ready { .. } => {
                    self.state.phase = Phase::Ready {
                        stored: Stored::default(),
                        in_flight_fetch: None,
                        last_attempt_uptime_ms: None,
                        last_attempt_s: None,
                        persist: PersistState::Clean,
                    };
                    self.state.min_valid_tag = self.state.next_tag;
                    self.state.check_wanted = false;
                }
            },
            Event::Persisted { tag, ok } => {
                if let Phase::Ready {
                    stored,
                    in_flight_fetch,
                    last_attempt_uptime_ms,
                    last_attempt_s,
                    persist: PersistState::InFlight { tag: cur },
                } = &self.state.phase
                {
                    if *cur == tag {
                        let next_persist = if ok {
                            PersistState::Clean
                        } else {
                            PersistState::Retry {
                                wait_ms: PERSIST_RETRY_MS,
                            }
                        };
                        self.state.phase = Phase::Ready {
                            stored: stored.clone(),
                            in_flight_fetch: *in_flight_fetch,
                            last_attempt_uptime_ms: *last_attempt_uptime_ms,
                            last_attempt_s: *last_attempt_s,
                            persist: next_persist,
                        };
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> AppVersion {
        AppVersion::parse(s).expect("valid test version")
    }

    fn policy(checks: bool) -> Policy {
        Policy {
            checks,
            endpoint: DEFAULT_ENDPOINT.to_owned(),
        }
    }

    fn boot_ready(current: &str, checks: bool, disk: Stored) -> UpdateCheck {
        let (mut m, fx) = UpdateCheck::new(Init {
            current: v(current),
            policy: policy(checks),
        });
        assert_eq!(fx, vec![UpdateEffect::Load]);
        assert!(!m.is_ready());
        assert_eq!(m.offer(), None);
        let mut out = Vec::new();
        m.step(Event::Loaded(disk), &mut out);
        assert!(m.is_ready());
        assert!(out.is_empty());
        m
    }

    #[test]
    fn app_version_parses_all_four_shipped_shapes_and_round_trips() {
        let cases = [
            ("0.10.0", Channel::Stable, true, Pre::Release),
            ("0.10.0-rc.1", Channel::Rc, true, Pre::Rc(1)),
            ("0.10.0-rc.12", Channel::Rc, true, Pre::Rc(12)),
            (
                "0.11.0-nightly-20261215",
                Channel::Nightly,
                false,
                Pre::Nightly(20261215),
            ),
            ("0.11.0-dev", Channel::Dev, false, Pre::Dev),
            ("0.0.0", Channel::Stable, true, Pre::Release),
        ];
        for (raw, chan, checks, pre) in cases {
            let parsed = AppVersion::parse(raw).expect(raw);
            assert_eq!(parsed.channel(), chan, "{raw}");
            assert_eq!(parsed.checks_by_default(), checks, "{raw}");
            assert_eq!(parsed.pre, pre, "{raw}");
            assert_eq!(parsed.to_string(), raw);
        }
    }

    #[test]
    fn app_version_rejects_malformed_shapes() {
        let bad = [
            "",
            "0.10",
            "0.10.0.1",
            "01.10.0",
            "0.01.0",
            "0.10.00",
            "0.10.0+meta",
            " 0.10.0",
            "0.10.0 ",
            "v0.10.0",
            "0.10.0-rc.0",
            "0.10.0-rc.01",
            "0.10.0-rc.12345",
            "0.10.0-rc.",
            "0.10.0-nightly-2026121",
            "0.10.0-nightly-202612150",
            "0.10.0-nightly-2026-12-15",
            "0.10.0-alpha.1",
            "0.10.0-dev.1",
        ];
        for raw in bad {
            assert_eq!(AppVersion::parse(raw), None, "should reject {raw:?}");
        }
        assert_eq!(AppVersion::parse_release("0.10.0-rc.1"), None);
        assert_eq!(AppVersion::parse_release("0.10.0-dev"), None);
        assert_eq!(AppVersion::parse_release("0.10.0-nightly-20261215"), None);
        assert_eq!(AppVersion::parse_release("0.10.0"), Some(v("0.10.0")));
    }

    #[test]
    fn app_version_ordering_follows_semver_precedence() {
        let ordered = [
            "0.10.0-dev",
            "0.10.0-nightly-20261214",
            "0.10.0-nightly-20261215",
            "0.10.0-rc.1",
            "0.10.0-rc.2",
            "0.10.0",
            "0.10.1-rc.1",
            "0.10.1",
            "0.11.0",
        ];
        for pair in ordered.windows(2) {
            let a = v(pair[0]);
            let b = v(pair[1]);
            assert!(a < b, "expected {} < {}", pair[0], pair[1]);
        }
    }

    #[test]
    fn feed_parse_and_url_allowlist() {
        let valid = br#"{"schema":1,"channel":"stable","version":"0.11.0","tag":"v0.11.0","published_at":"2026-12-10T00:00:00Z","release_url":"https://github.com/plyn-tv/plyn/releases/tag/v0.11.0","extra":42}"#;
        assert_eq!(
            Feed::parse(valid),
            Some(FeedAnswer::Latest(Feed {
                version: v("0.11.0"),
                release_url: Some("https://github.com/plyn-tv/plyn/releases/tag/v0.11.0".into()),
            }))
        );

        let unavail = br#"{"schema":1,"available":false}"#;
        assert_eq!(Feed::parse(unavail), Some(FeedAnswer::NotAvailable));

        let bad_url = br#"{"schema":1,"version":"0.11.0","release_url":"https://evil.example/v0.11.0"}"#;
        assert_eq!(
            Feed::parse(bad_url),
            Some(FeedAnswer::Latest(Feed {
                version: v("0.11.0"),
                release_url: None,
            }))
        );

        let wrong_schema = br#"{"schema":2,"version":"0.11.0"}"#;
        assert_eq!(Feed::parse(wrong_schema), None);

        let prerelease = br#"{"schema":1,"version":"0.11.0-rc.1"}"#;
        assert_eq!(Feed::parse(prerelease), None);

        let too_big = vec![b' '; FEED_BYTE_LIMIT + 1];
        assert_eq!(Feed::parse(&too_big), None);

        for good in [
            "https://plyn.tv",
            "https://plyn.tv/install/",
            "https://github.com/plyn-tv/plyn/releases",
            "https://github.com/plyn-tv/plyn/releases/tag/v0.11.0",
        ] {
            assert_eq!(sanitize_release_url(good), Some(good.to_owned()), "{good}");
        }
        for rejected in [
            "http://plyn.tv/install/",
            "https://evil-plyn.tv/",
            "https://plyn.tv.evil.com/",
            "https://plyn.tv@evil.com/",
            "https://github.com:8443/plyn-tv/plyn/releases/tag/v0.11.0",
            "https://github.com/other/repo/releases/tag/v1.0.0",
            "https://github.com/plyn-tv/plyn/issues/1",
            "https://github.com/plyn-tv/plyn/releases-evil/v1.0.0",
            "https://github.com/plyn-tv/plyn/releases/../other",
            "https://github.com/plyn-tv/plyn/releases/%2e%2e/other",
            "https://plyn.tv/install\n",
            "https://plyn.tv/install path",
            "https://plyn.tv/install\"quote",
        ] {
            assert_eq!(sanitize_release_url(rejected), None, "{rejected}");
        }

        // Oversized URL inside an otherwise valid <= 4 KiB feed is dropped so Stored::to_json
        // can never exceed STORED_BYTE_LIMIT and wipe saved preferences on reload.
        let huge_url = format!("https://plyn.tv/{}", "a".repeat(4_000));
        let huge_feed = format!(r#"{{"schema":1,"version":"0.11.0","release_url":"{huge_url}"}}"#);
        assert!(huge_feed.len() <= FEED_BYTE_LIMIT);
        assert_eq!(
            Feed::parse(huge_feed.as_bytes()),
            Some(FeedAnswer::Latest(Feed {
                version: v("0.11.0"),
                release_url: None,
            }))
        );

        let max_url = format!(
            "https://plyn.tv/{}",
            "a".repeat(RELEASE_URL_BYTE_LIMIT - "https://plyn.tv/".len())
        );
        assert_eq!(max_url.len(), RELEASE_URL_BYTE_LIMIT);
        assert_eq!(sanitize_release_url(&max_url), Some(max_url.clone()));
        let over_max_url = format!("{max_url}a");
        assert_eq!(sanitize_release_url(&over_max_url), None);

        let full_stored = Stored {
            enabled: false,
            checked_at_s: Some(1_765_000_000),
            latest: Some(v("0.11.0")),
            release_url: Some(max_url),
            toasted: Some(v("0.11.0")),
            seen: Some(v("0.11.0")),
        };
        let encoded = full_stored.to_json();
        assert!(encoded.len() <= STORED_BYTE_LIMIT);
        assert_eq!(Stored::from_json(&encoded), full_stored);

        // Even an unsanitized huge URL on Stored::to_json is dropped instead of breaking reload.
        let bad_stored = Stored {
            enabled: false,
            checked_at_s: Some(1_765_000_000),
            latest: Some(v("0.11.0")),
            release_url: Some(huge_url),
            toasted: Some(v("0.11.0")),
            seen: Some(v("0.11.0")),
        };
        let encoded_bad = bad_stored.to_json();
        assert!(encoded_bad.len() <= STORED_BYTE_LIMIT);
        let decoded_bad = Stored::from_json(&encoded_bad);
        assert!(!decoded_bad.enabled);
        assert_eq!(decoded_bad.release_url, None);
    }

    #[test]
    fn stored_json_round_trips_and_softly_recovers_garbled_fields() {
        let orig = Stored {
            enabled: false,
            checked_at_s: Some(1_765_000_000),
            latest: Some(v("0.11.0")),
            release_url: Some("https://github.com/plyn-tv/plyn/releases/tag/v0.11.0".into()),
            toasted: Some(v("0.11.0")),
            seen: Some(v("0.10.9")),
        };
        let encoded = orig.to_json();
        assert_eq!(Stored::from_json(&encoded), orig);

        assert_eq!(Stored::from_json(b""), Stored::default());
        assert_eq!(Stored::from_json(b"{not json"), Stored::default());
        assert_eq!(Stored::from_json(br#"{"version":2,"enabled":false}"#), Stored::default());
        let oversized = vec![b' '; STORED_BYTE_LIMIT + 1];
        assert_eq!(Stored::from_json(&oversized), Stored::default());

        let partial = br#"{
            "version": 1,
            "enabled": "bad",
            "checked_at_s": 1765000123,
            "latest": "0.12.0-rc.1",
            "release_url": "http://insecure.invalid/",
            "toasted": 123,
            "seen": "0.11.0"
        }"#;
        assert_eq!(
            Stored::from_json(partial),
            Stored {
                enabled: true,
                checked_at_s: Some(1_765_000_123),
                latest: None,
                release_url: None,
                toasted: None,
                seen: Some(v("0.11.0")),
            }
        );
    }

    #[test]
    fn nothing_happens_before_loaded_and_latched_boot_fetches_after_load() {
        let (mut m, mut fx) = UpdateCheck::new(Init {
            current: v("0.10.0"),
            policy: policy(true),
        });
        assert_eq!(fx, vec![UpdateEffect::Load]);
        fx.clear();

        m.step(Event::Booted, &mut fx);
        m.step(Event::MainUi { shown: true, playing: false }, &mut fx);
        m.step(Event::Tick { dt_ms: 16, now_s: Some(1_000_000) }, &mut fx);
        assert!(fx.is_empty());

        m.step(Event::Loaded(Stored::default()), &mut fx);
        assert!(fx.is_empty());

        m.step(Event::Tick { dt_ms: 16, now_s: Some(1_000_001) }, &mut fx);
        assert_eq!(
            fx,
            vec![UpdateEffect::Fetch {
                tag: 1,
                url: DEFAULT_ENDPOINT.to_owned(),
            }]
        );
    }

    #[test]
    fn loading_overrides_win_over_disk_file() {
        // Enabled(false) before Loaded overrides disk enabled=true.
        let (mut m, mut fx) = UpdateCheck::new(Init {
            current: v("0.10.0"),
            policy: policy(true),
        });
        fx.clear();
        m.step(Event::Enabled(false), &mut fx);
        assert!(!m.enabled());
        assert!(fx.is_empty());
        m.step(
            Event::Loaded(Stored {
                enabled: true,
                latest: Some(v("0.11.0")),
                ..Stored::default()
            }),
            &mut fx,
        );
        assert!(!m.enabled());
        assert_eq!(m.offer(), None);
        assert_eq!(
            fx,
            vec![UpdateEffect::Persist {
                tag: 1,
                stored: Stored {
                    enabled: false,
                    latest: Some(v("0.11.0")),
                    ..Stored::default()
                },
            }]
        );

        // Erased while Loading discards stale disk file.
        let (mut m2, mut fx2) = UpdateCheck::new(Init {
            current: v("0.10.0"),
            policy: policy(true),
        });
        fx2.clear();
        m2.step(Event::Erased, &mut fx2);
        m2.step(
            Event::Loaded(Stored {
                enabled: false,
                checked_at_s: Some(1234),
                latest: Some(v("0.11.0")),
                toasted: Some(v("0.11.0")),
                seen: Some(v("0.11.0")),
                release_url: Some("https://plyn.tv/install/".into()),
            }),
            &mut fx2,
        );
        assert!(m2.enabled());
        assert_eq!(m2.offer(), None);
        assert!(fx2.is_empty());

        // Erased then Enabled(false) while Loading keeps default with enabled=false and persists.
        let (mut m3, mut fx3) = UpdateCheck::new(Init {
            current: v("0.10.0"),
            policy: policy(true),
        });
        fx3.clear();
        m3.step(Event::Erased, &mut fx3);
        m3.step(Event::Enabled(false), &mut fx3);
        m3.step(
            Event::Loaded(Stored {
                latest: Some(v("0.11.0")),
                ..Stored::default()
            }),
            &mut fx3,
        );
        assert!(!m3.enabled());
        assert_eq!(
            fx3,
            vec![UpdateEffect::Persist {
                tag: 1,
                stored: Stored {
                    enabled: false,
                    ..Stored::default()
                },
            }]
        );
    }

    #[test]
    fn throttle_wall_edges_backwards_clock_and_monotonic_guard() {
        let prev = 1_700_000_000;
        let mut m = boot_ready(
            "0.10.0",
            true,
            Stored {
                checked_at_s: Some(prev),
                ..Stored::default()
            },
        );
        let mut fx = Vec::new();

        // 12h - 1s: not due.
        m.step(Event::Booted, &mut fx);
        m.step(
            Event::Tick {
                dt_ms: 16,
                now_s: Some(prev + CHECK_INTERVAL_S - 1),
            },
            &mut fx,
        );
        assert!(fx.is_empty());

        // Backwards within slack: still not due.
        m.step(Event::Resumed, &mut fx);
        m.step(
            Event::Tick {
                dt_ms: 16,
                now_s: Some(prev - BACKWARDS_CLOCK_SLACK_S),
            },
            &mut fx,
        );
        assert!(fx.is_empty());

        // Exactly 12h: due. Duplicate Resumed while in flight does not start a second fetch.
        m.step(Event::Resumed, &mut fx);
        m.step(
            Event::Tick {
                dt_ms: 16,
                now_s: Some(prev + CHECK_INTERVAL_S),
            },
            &mut fx,
        );
        assert_eq!(fx.len(), 1);
        assert!(matches!(fx[0], UpdateEffect::Fetch { tag: 1, .. }));
        fx.clear();

        m.step(Event::Resumed, &mut fx);
        m.step(
            Event::Tick {
                dt_ms: 16,
                now_s: Some(prev + CHECK_INTERVAL_S + 5),
            },
            &mut fx,
        );
        assert!(fx.is_empty());

        m.step(
            Event::Fetched {
                tag: 1,
                now_s: Some(prev + CHECK_INTERVAL_S + 5),
                result: Ok(FeedAnswer::NotAvailable),
            },
            &mut fx,
        );
        assert_eq!(fx.len(), 1);
        assert!(matches!(fx[0], UpdateEffect::Persist { .. }));
        fx.clear();

        // Clock jumps backwards past slack right away: monotonic 12h guard still blocks retry.
        m.step(Event::Resumed, &mut fx);
        m.step(
            Event::Tick {
                dt_ms: 1_000,
                now_s: Some(1_000),
            },
            &mut fx,
        );
        assert!(fx.is_empty());

        // After 12h of monotonic uptime, backwards clock triggers one attempt.
        m.step(Event::Resumed, &mut fx);
        m.step(
            Event::Tick {
                dt_ms: CHECK_INTERVAL_MS as u32,
                now_s: Some(1_000),
            },
            &mut fx,
        );
        assert!(matches!(fx.as_slice(), [UpdateEffect::Fetch { tag: 3, .. }]));

        // Without wall clock (`now_s: None`), fetches once and throttles via monotonic guard without
        // wiping existing `checked_at_s`.
        let mut no_clock = boot_ready(
            "0.10.0",
            true,
            Stored {
                checked_at_s: Some(prev),
                ..Stored::default()
            },
        );
        fx.clear();
        no_clock.step(Event::Booted, &mut fx);
        no_clock.step(Event::Tick { dt_ms: 16, now_s: None }, &mut fx);
        assert_eq!(
            fx,
            vec![UpdateEffect::Fetch {
                tag: 1,
                url: DEFAULT_ENDPOINT.to_owned(),
            }]
        );
        fx.clear();
        no_clock.step(
            Event::Fetched {
                tag: 1,
                now_s: None,
                result: Err(FetchFailure::Transport),
            },
            &mut fx,
        );
        assert!(fx.is_empty());
        no_clock.step(Event::Resumed, &mut fx);
        no_clock.step(Event::Tick { dt_ms: 60_000, now_s: None }, &mut fx);
        assert!(fx.is_empty());
    }

    #[test]
    fn not_available_and_errors_preserve_cached_offer_and_cycle_on_newer() {
        let mut m = boot_ready("0.10.0-rc.1", true, Stored::default());
        let mut fx = Vec::new();

        m.step(Event::Booted, &mut fx);
        m.step(Event::Tick { dt_ms: 16, now_s: Some(100) }, &mut fx);
        fx.clear();

        // First fetch learns 0.10.0 (newer than 0.10.0-rc.1!).
        m.step(
            Event::Fetched {
                tag: 1,
                now_s: Some(101),
                result: Ok(FeedAnswer::Latest(Feed {
                    version: v("0.10.0"),
                    release_url: Some("https://github.com/plyn-tv/plyn/releases/tag/v0.10.0".into()),
                })),
            },
            &mut fx,
        );
        // Not in MainUi yet, so only Persist is emitted.
        assert_eq!(fx.len(), 1);
        assert!(matches!(fx[0], UpdateEffect::Persist { .. }));
        assert_eq!(
            m.offer(),
            Some(Offer {
                current: v("0.10.0-rc.1"),
                latest: v("0.10.0"),
                dot: true,
                release_url: Some("https://github.com/plyn-tv/plyn/releases/tag/v0.10.0".into()),
            })
        );
        fx.clear();

        // Still on login/playing: no toast.
        m.step(Event::MainUi { shown: true, playing: true }, &mut fx);
        assert!(fx.is_empty());

        // Leaves playback into main UI -> toast once + persist toasted.
        m.step(Event::MainUi { shown: true, playing: false }, &mut fx);
        assert_eq!(fx.len(), 2);
        assert_eq!(fx[0], UpdateEffect::Toast { latest: v("0.10.0") });
        assert!(matches!(fx[1], UpdateEffect::Persist { .. }));
        fx.clear();

        // Re-entering MainUi does not toast again.
        m.step(Event::MainUi { shown: false, playing: false }, &mut fx);
        m.step(Event::MainUi { shown: true, playing: false }, &mut fx);
        assert!(fx.is_empty());

        // Opening AccountMenu clears the dot while keeping the offer row.
        m.step(Event::MenuShown, &mut fx);
        assert_eq!(fx.len(), 1);
        assert!(!m.offer().unwrap().dot);
        fx.clear();
        m.step(Event::MenuShown, &mut fx);
        assert!(fx.is_empty());

        // Later NotAvailable / HttpStatus(500) preserves cached 0.10.0 offer, only updates checked_at_s.
        m.step(Event::Resumed, &mut fx);
        m.step(
            Event::Tick {
                dt_ms: CHECK_INTERVAL_MS as u32,
                now_s: Some(101 + CHECK_INTERVAL_S),
            },
            &mut fx,
        );
        let tag2 = match fx.as_slice() {
            [UpdateEffect::Fetch { tag, .. }] => *tag,
            other => panic!("unexpected fx: {other:?}"),
        };
        fx.clear();
        m.step(
            Event::Fetched {
                tag: tag2,
                now_s: Some(102 + CHECK_INTERVAL_S),
                result: Err(FetchFailure::HttpStatus(500)),
            },
            &mut fx,
        );
        assert!(m.offer().is_some());
        assert!(!m.offer().unwrap().dot);
        fx.clear();

        m.step(Event::Resumed, &mut fx);
        m.step(
            Event::Tick {
                dt_ms: CHECK_INTERVAL_MS as u32,
                now_s: Some(102 + 2 * CHECK_INTERVAL_S),
            },
            &mut fx,
        );
        let tag3 = match fx.as_slice() {
            [UpdateEffect::Fetch { tag, .. }] => *tag,
            other => panic!("unexpected fx: {other:?}"),
        };
        fx.clear();
        m.step(
            Event::Fetched {
                tag: tag3,
                now_s: Some(103 + 2 * CHECK_INTERVAL_S),
                result: Ok(FeedAnswer::NotAvailable),
            },
            &mut fx,
        );
        assert_eq!(m.offer().unwrap().latest, v("0.10.0"));
        fx.clear();

        // A newer version restarts both dot and toast cycle.
        m.step(Event::Resumed, &mut fx);
        m.step(
            Event::Tick {
                dt_ms: CHECK_INTERVAL_MS as u32,
                now_s: Some(103 + 3 * CHECK_INTERVAL_S),
            },
            &mut fx,
        );
        let tag4 = match fx.as_slice() {
            [UpdateEffect::Fetch { tag, .. }] => *tag,
            other => panic!("unexpected fx: {other:?}"),
        };
        fx.clear();
        m.step(
            Event::Fetched {
                tag: tag4,
                now_s: Some(104 + 3 * CHECK_INTERVAL_S),
                result: Ok(FeedAnswer::Latest(Feed {
                    version: v("0.11.0"),
                    release_url: None,
                })),
            },
            &mut fx,
        );
        assert_eq!(fx[0], UpdateEffect::Toast { latest: v("0.11.0") });
        let offer = m.offer().unwrap();
        assert!(offer.dot);
        assert_eq!(offer.url_or_fallback(), FALLBACK_RELEASE_URL);
    }

    #[test]
    fn disable_erase_upgrade_and_policy_off_rules() {
        // Toggle off hides offer, ignores late fetch by tag, and emits no fetches.
        let mut m = boot_ready("0.10.0", true, Stored::default());
        let mut fx = Vec::new();
        m.step(Event::Booted, &mut fx);
        m.step(Event::Tick { dt_ms: 16, now_s: Some(100) }, &mut fx);
        assert!(matches!(fx.as_slice(), [UpdateEffect::Fetch { tag: 1, .. }]));
        fx.clear();

        m.step(Event::Enabled(false), &mut fx);
        assert!(!m.enabled());
        assert!(matches!(fx.as_slice(), [UpdateEffect::Persist { .. }]));
        fx.clear();

        // Late Fetched for tag 1 must be dropped even after re-enabling before next Tick.
        m.step(Event::Enabled(true), &mut fx);
        fx.clear();
        m.step(
            Event::Fetched {
                tag: 1,
                now_s: Some(101),
                result: Ok(FeedAnswer::Latest(Feed {
                    version: v("0.11.0"),
                    release_url: None,
                })),
            },
            &mut fx,
        );
        assert!(fx.is_empty());
        assert_eq!(m.offer(), None);

        // Re-enabling within the 12h monotonic guard does not fetch again right away.
        m.step(Event::Tick { dt_ms: 16, now_s: Some(200) }, &mut fx);
        assert!(fx.is_empty());

        // Past the 12h monotonic + wall intervals, a resume check starts; Erased resets to
        // Stored::default() and drops the in-flight reply with zero effects.
        m.step(Event::Resumed, &mut fx);
        m.step(
            Event::Tick {
                dt_ms: CHECK_INTERVAL_MS as u32,
                now_s: Some(100 + CHECK_INTERVAL_S),
            },
            &mut fx,
        );
        let tag_in_flight = match fx.as_slice() {
            [UpdateEffect::Fetch { tag, .. }] => *tag,
            other => panic!("unexpected fx: {other:?}"),
        };
        fx.clear();
        m.step(Event::Erased, &mut fx);
        assert!(fx.is_empty());
        m.step(
            Event::Fetched {
                tag: tag_in_flight,
                now_s: Some(201),
                result: Ok(FeedAnswer::Latest(Feed {
                    version: v("0.11.0"),
                    release_url: None,
                })),
            },
            &mut fx,
        );
        assert!(fx.is_empty());
        assert_eq!(m.offer(), None);

        // Upgraded current >= latest hides offer.
        let upgraded = boot_ready(
            "0.11.0",
            true,
            Stored {
                latest: Some(v("0.11.0")),
                ..Stored::default()
            },
        );
        assert_eq!(upgraded.offer(), None);

        // Policy checks=false (nightly/dev) never fetches, offers, or toasts.
        let mut nightly = boot_ready(
            "0.11.0-nightly-20261215",
            false,
            Stored {
                latest: Some(v("0.12.0")),
                ..Stored::default()
            },
        );
        nightly.step(Event::Booted, &mut fx);
        nightly.step(Event::MainUi { shown: true, playing: false }, &mut fx);
        nightly.step(Event::Tick { dt_ms: 16, now_s: Some(1_000) }, &mut fx);
        assert!(fx.is_empty());
        assert_eq!(nightly.offer(), None);
    }

    #[test]
    fn resume_after_suspend_checks_when_wall_time_passes_despite_short_uptime() {
        let t0 = 1_700_000_000;
        let mut m = boot_ready("0.10.0", true, Stored::default());
        let mut fx = Vec::new();

        // Boot check succeeds at T0+2.
        m.step(Event::Booted, &mut fx);
        m.step(Event::Tick { dt_ms: 16, now_s: Some(t0) }, &mut fx);
        assert_eq!(fx.len(), 1);
        fx.clear();
        m.step(
            Event::Fetched {
                tag: 1,
                now_s: Some(t0 + 2),
                result: Ok(FeedAnswer::NotAvailable),
            },
            &mut fx,
        );
        fx.clear();

        // 1h awake + short 1h suspend (< 12h): still not due.
        m.step(Event::Resumed, &mut fx);
        m.step(
            Event::Tick {
                dt_ms: 3_600_000,
                now_s: Some(t0 + 7_200),
            },
            &mut fx,
        );
        assert!(fx.is_empty());

        // Overnight Quick Start+ suspend: wall clock moved 24h while monotonic uptime only moved ~1h.
        m.step(Event::Resumed, &mut fx);
        m.step(
            Event::Tick {
                dt_ms: 16,
                now_s: Some(t0 + 86_400),
            },
            &mut fx,
        );
        assert!(matches!(fx.as_slice(), [UpdateEffect::Fetch { tag: 3, .. }]));
        fx.clear();

        // Offline failure (`now_s: None` on Fetched) still wakes cleanly after 24h suspend, while
        // short retries are still blocked.
        let mut failed = boot_ready("0.10.0", true, Stored::default());
        failed.step(Event::Booted, &mut fx);
        failed.step(Event::Tick { dt_ms: 16, now_s: Some(t0) }, &mut fx);
        assert_eq!(fx.len(), 1);
        fx.clear();
        failed.step(
            Event::Fetched {
                tag: 1,
                now_s: None,
                result: Err(FetchFailure::Transport),
            },
            &mut fx,
        );
        failed.step(Event::Resumed, &mut fx);
        failed.step(Event::Tick { dt_ms: 16, now_s: Some(t0 + 5) }, &mut fx);
        assert!(fx.is_empty());
        failed.step(Event::Resumed, &mut fx);
        failed.step(
            Event::Tick {
                dt_ms: 16,
                now_s: Some(t0 + 86_400),
            },
            &mut fx,
        );
        assert!(matches!(fx.as_slice(), [UpdateEffect::Fetch { tag: 2, .. }]));
        fx.clear();

        // Attempt without wall timestamp keeps monotonic cooldown even when disk checked_at_s is old.
        let mut no_attempt_clock = boot_ready(
            "0.10.0",
            true,
            Stored {
                checked_at_s: Some(t0 - 86_400),
                ..Stored::default()
            },
        );
        no_attempt_clock.step(Event::Booted, &mut fx);
        no_attempt_clock.step(Event::Tick { dt_ms: 16, now_s: None }, &mut fx);
        assert_eq!(fx.len(), 1);
        fx.clear();
        no_attempt_clock.step(
            Event::Fetched {
                tag: 1,
                now_s: None,
                result: Err(FetchFailure::Transport),
            },
            &mut fx,
        );
        no_attempt_clock.step(Event::Resumed, &mut fx);
        no_attempt_clock.step(
            Event::Tick {
                dt_ms: 5_000,
                now_s: Some(t0),
            },
            &mut fx,
        );
        assert!(fx.is_empty());

        // Erased clears both monotonic and wall attempt cooldowns.
        failed.step(Event::Erased, &mut fx);
        assert!(fx.is_empty());
        failed.step(Event::Resumed, &mut fx);
        failed.step(
            Event::Tick {
                dt_ms: 16,
                now_s: Some(t0 + 86_405),
            },
            &mut fx,
        );
        assert!(matches!(fx.as_slice(), [UpdateEffect::Fetch { .. }]));
    }

    #[test]
    fn failed_persist_retries_unsaved_opt_out_after_backoff_until_ok() {
        let mut m = boot_ready("0.10.0", true, Stored::default());
        let mut fx = Vec::new();
        m.step(Event::Enabled(false), &mut fx);
        assert_eq!(fx.len(), 1);
        let first_tag = match &fx[0] {
            UpdateEffect::Persist { tag, stored } => {
                assert!(!stored.enabled);
                *tag
            }
            other @ (UpdateEffect::Load
            | UpdateEffect::Fetch { .. }
            | UpdateEffect::Toast { .. }) => panic!("unexpected effect: {other:?}"),
        };
        fx.clear();

        // Stale tag is ignored; real failure starts backoff retry timer even with check_wanted = false.
        m.step(Event::Persisted { tag: first_tag + 99, ok: false }, &mut fx);
        m.step(Event::Tick { dt_ms: PERSIST_RETRY_MS, now_s: None }, &mut fx);
        assert!(fx.is_empty());

        m.step(Event::Persisted { tag: first_tag, ok: false }, &mut fx);
        m.step(Event::Tick { dt_ms: PERSIST_RETRY_MS - 1, now_s: None }, &mut fx);
        assert!(fx.is_empty(), "must wait full backoff before retrying");
        m.step(Event::Tick { dt_ms: 1, now_s: None }, &mut fx);
        let retry_tag = match fx.as_slice() {
            [UpdateEffect::Persist { tag, stored }] => {
                assert!(!stored.enabled);
                *tag
            }
            other => panic!("expected retry Persist, got {other:?}"),
        };
        fx.clear();

        // Once retry succeeds, no more Persist retries fire.
        m.step(Event::Persisted { tag: retry_tag, ok: true }, &mut fx);
        m.step(Event::Tick { dt_ms: PERSIST_RETRY_MS, now_s: None }, &mut fx);
        assert!(fx.is_empty());

        // Resumed accelerates an active Retry to the next Tick, while Erased cancels any retry.
        m.step(Event::Enabled(true), &mut fx);
        let tag_on = match fx.as_slice() {
            [UpdateEffect::Persist { tag, .. }] => *tag,
            other => panic!("expected Persist, got {other:?}"),
        };
        fx.clear();
        m.step(Event::Persisted { tag: tag_on, ok: false }, &mut fx);
        m.step(Event::Resumed, &mut fx);
        m.step(Event::Tick { dt_ms: 16, now_s: None }, &mut fx);
        assert!(fx.iter().any(|e| matches!(e, UpdateEffect::Persist { stored, .. } if stored.enabled)));
        fx.clear();

        m.step(Event::Erased, &mut fx);
        m.step(Event::Tick { dt_ms: PERSIST_RETRY_MS, now_s: None }, &mut fx);
        assert!(fx.is_empty());
    }
}
