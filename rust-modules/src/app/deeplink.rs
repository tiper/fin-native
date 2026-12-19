//! **Open a title another app asked for** — a launcher's Continue Watching row, say.
//!
//! The contract, as a caller writes it (`docs/launch-links.md` is the caller's copy):
//!
//! ```text
//! luna://com.webos.applicationManager/launch
//! {"id":"com.beb.plxnative","params":{"plex":{"server":"<machineIdentifier>","ratingKey":"12345","action":"open"}}}
//! ```
//!
//! - `ratingKey` (required): the item to open, exactly as given. A string or a number, digits only.
//! - `server` (optional): the server's `machineIdentifier`. Without it, the signed-in current server.
//! - `action` (optional): `open` (the default) lands on the item's detail page; `play` starts it
//!   where Resume would. Anything else is `open`.
//! - `media` (optional): the version to use, PMS's `Media.id` (a string or a number, digits only).
//!   `play` starts that version, which (as any play of a named version does) makes it this
//!   profile's chosen version for the item; `open` only chooses it, as Select Version does. Either
//!   way the page's Play and Resume start it from then on. An id the item does not have, an item
//!   with no choice of versions, or a malformed value is ignored: the item starts as its Play would.
//! - Companion remote-control launches (`Link::for_companion_play`) additionally carry optional
//!   `offset_ns` (explicit start/resume override), `play_queue_id` (server PlayQueue adoption),
//!   `preflight` (`TransientPreflight` for an unknown server reachable over HTTPS `/identity`
//!   verified with a `transient-...` token), and `dismiss_non_consent_modals`.
//! - Unknown keys are ignored. No `plex` object at all is an ordinary launch.
//! - A launch while the app runs carries the link too, where LG's SDL lets the app read relaunch
//!   payloads (`system::tap_relaunch_payloads`, webOS 7.4 on); the page then replaces wherever
//!   the app was. Elsewhere (webOS 4.x to 6.x) only a cold launch does, and a caller closes the app first
//!   (`com.webos.applicationManager/closeByAppId`), then launches. Companion HTTP launches enqueue
//!   links onto [`super::adapters::deeplink_preflight::DeeplinkPreflightDriver`].
//!
//! The payload arrives raw through `plx_os::tv::launch` (`argv[1]`, or a relaunch event), or via
//! [`super::adapters::deeplink_preflight::DeeplinkPreflightDriver::enqueue_external_link`]. This
//! module waits until there is a signed-in profile with Home at the root, verifies any
//! `transient-...` target off-frame through `DeeplinkPreflightDriver`, makes sure Home is alone
//! on the stack, asks for the item's metadata and hands the landing to the shared menu-play wait
//! (`input::MenuPlayAwait::for_link` / `input::MenuPlayAwait::for_external_launch`), which opens
//! or plays it; a key the server does not know leaves Home in place (and a line in the event
//! log), never a blank page.
//!
//! **When it acts.** The link is a pure step ([`DeepLink::step`], driven via
//! [`step_with_driver`]): one event and the read-only facts of the frame in ([`link_inputs`] is
//! the only reader of the outside world; whether a playback session stands is the one fact the
//! caller hands it, read from the player by `run.rs`), effect values out ([`LinkOut`], performed
//! by [`perform_with_driver`] / [`perform_all`], which decide nothing and dispatch off-frame TLS
//! `/identity` preflight work to [`super::adapters::deeplink_preflight::DeeplinkPreflightDriver`]).
//! Its landing waits, and never interrupts, behind sign-in, the profile picker and onboarding (the
//! root is not Home), behind the first-run consent question (`LinkEnv::consent_up`), and while the
//! window is backgrounded. When `Link::dismiss_non_consent_modals` is true, non-consent modal
//! surfaces (`LinkEnv::dismissible_surfaces`) are actively dismissed via `NavOp::Dismiss` once
//! Home is the root and playback is no longer standing; ordinary launcher links
//! (`dismiss_non_consent_modals: false`) wait behind any open modal surface.
//! Ending playback waits only for the window (see "Leaving playback" below).
//! When a `TransientPreflight` target matches an already-known permanent server
//! (`roster.by_machine`), preflight is bypassed and the known slot is used directly. Otherwise
//! `DeeplinkPreflightDriver` verifies TLS `/identity` off-frame once per link (`preflight_verified`
//! across `Leaving`; `Root::Login` / `Root::Other` resets `PreflightPhase`), and
//! `perform_with_driver` registers the ephemeral Companion slot on the main thread only when
//! arming the landing (skipping superseded arms in the same frame batch).
//! A link that names a server survives a sign-in and resolves against the roster of the account
//! that signed in (the wait for the server starts the first frame Home is the root, and ends
//! after `SERVER_WAIT_MS`); a link that names none means "the signed-in server" and, having waited
//! across a sign-in, cannot know which account it was meant for: it is dropped.
//!
//! **Leaving playback.** Once the link resolves (so a link that can never open never stops the
//! viewer's film), a standing session (`LinkEnv::session_stands`: a player page, a parked restore,
//! or a live engine that is not a preview) moves it to `Leaving`: the step emits one
//! `Fx::App(AppFx::Player(PlayerReq::Exit))` and sets `LinkOut::leaves_playback`. The Exit goes
//! through the dispatcher to the player's exit ritual (`Superseded(Exit)` and all), never a nav pop
//! and never a direct call. It waits for the window to be foregrounded (an Exit drained while hidden
//! would tear the session down, with its server writes, before the DID's network and reread resume,
//! and could race the DID's restore) and, once it is, goes ahead over the player's own overlays; the
//! DID steps the link with the window up, so the Exit and the superseding DID land together. `Leaving` emits nothing more; it returns to `Waiting` once the
//! session is gone and the stack has settled, and gives up after `LEAVE_WAIT_MS` (the engine that
//! never dies). A newer link replaces the one on its way out without a second Exit.
//!
//! **How the DID composes it.** The warm launch's DID foreground (`run.rs`,
//! `did_foreground_with_link`) steps the link first with the same inputs and lets its output pick
//! the lifecycle's input: `leaves_playback` makes it `DidForegroundSuperseded` (claims nothing,
//! so the parked film is not restored just to be stopped), otherwise `DidForeground`. The parent
//! reads no child's state. The landing itself plays through the shared play door
//! (`content::clear_engine_for_play`) in `input::menu_play_tick`, bounded by the wait's deadline.
use plx_machine::machine::{Fx, LogLine, MachineId, NavOp};
use plx_plex::plex::ServerId;
use plx_screens::registry::{AppArg, AppFx, PlayerReq};

use super::bridge::AppHost;

/// What the launch asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action { Open, Play }

/// Off-frame HTTPS `/identity` preflight target for a `transient-...` Companion guest server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TransientPreflight {
    pub(crate) machine_id: String,
    pub(crate) origin: plx_plex::plex::Origin,
    pub(crate) token: String,
    pub(crate) pin: Option<plx_plex::plex::ResolvePin>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Link {
    pub(crate) server: Option<String>,
    pub(crate) rk: String,
    pub(crate) action: Action,
    pub(crate) offset_ns: Option<i64>,
    pub(crate) play_queue_id: Option<i64>,
    pub(crate) preflight: Option<TransientPreflight>,
    pub(crate) dismiss_non_consent_modals: bool,
    pub(crate) from_companion: bool,
    /// The version the caller named (`media`), checked against the item's versions only once its
    /// metadata has landed (`input::menu_play_tick`).
    pub(crate) version: Option<plx_plex::plex::MediaId>,
}

impl Link {
    pub(crate) fn simple(server: Option<String>, rk: String, action: Action) -> Self {
        Self {
            server,
            rk,
            action,
            offset_ns: None,
            play_queue_id: None,
            preflight: None,
            dismiss_non_consent_modals: false,
            from_companion: false,
            version: None,
        }
    }

    /// Build a Companion `playMedia` launch link. When `preflight` is `Some(target)`, enforces
    /// `server.as_deref() == Some(target.machine_id.as_str())`, TLS origin, and `transient-` token.
    pub(crate) fn for_companion_play(
        server: Option<String>,
        rk: String,
        offset_ns: Option<i64>,
        play_queue_id: Option<i64>,
        preflight: Option<TransientPreflight>,
        dismiss_non_consent_modals: bool,
    ) -> Option<Self> {
        if rk.is_empty() || server.as_deref().is_some_and(str::is_empty) {
            return None;
        }
        if let Some(target) = &preflight {
            if server.as_deref() != Some(target.machine_id.as_str())
                || target.machine_id.is_empty()
                || !target.origin.is_tls()
                || !target.token.starts_with("transient-")
            {
                return None;
            }
        }
        Some(Self {
            server,
            rk,
            action: Action::Play,
            offset_ns,
            play_queue_id,
            preflight,
            dismiss_non_consent_modals,
            from_companion: true,
            version: None,
        })
    }

    /// Build a Companion `mirror/details` launch link (`Action::Open`). Rejects empty `rk` or `Some("")` server.
    pub(crate) fn for_companion_open(server: Option<String>, rk: String) -> Option<Self> {
        if rk.is_empty() || server.as_deref().is_some_and(str::is_empty) {
            return None;
        }
        Some(Self {
            server,
            rk,
            action: Action::Open,
            offset_ns: None,
            play_queue_id: None,
            preflight: None,
            dismiss_non_consent_modals: true,
            from_companion: true,
            version: None,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Parsed {
    /// No `plex` object: an ordinary launch.
    None,
    /// A `plex` object that names nothing openable.
    Bad,
    Link(Link),
}

/// Read a launch payload: SAM puts the caller's params under `parameters` in `argv[1]`.
pub(crate) fn parse(raw: &str) -> Parsed {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else { return Parsed::None };
    let Some(plex) = v.get("parameters").and_then(|p| p.get("plex")) else {
        return Parsed::None;
    };
    let rk = match plex.get("ratingKey") {
        Some(serde_json::Value::String(s)) => s.trim().to_owned(),
        Some(serde_json::Value::Number(n)) if n.is_u64() => n.to_string(),
        _ => return Parsed::Bad,
    };
    // Letters, digits and dashes: whatever a server keys its items by, and nothing that could
    // change the request path the key is spliced into (`/`, `?`, `&`, `%`, `..`).
    if rk.is_empty() || rk.len() > 64 || !rk.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Parsed::Bad;
    }
    let server = plex.get("server").and_then(|s| s.as_str()).map(str::trim)
        .filter(|s| !s.is_empty()).map(str::to_owned);
    let action = match plex.get("action").and_then(|a| a.as_str()) {
        Some("play") => Action::Play,
        _ => Action::Open,
    };
    let mut link = Link::simple(server, rk, action);
    link.version = plex.get("media").and_then(media_id);
    Parsed::Link(link)
}

/// A link's `media`: a positive whole number, written as a number or as a string of digits.
/// Anything else names no version: the item starts as its Play would.
fn media_id(v: &serde_json::Value) -> Option<plx_plex::plex::MediaId> {
    let id = match v {
        serde_json::Value::String(s) => {
            let s = s.trim();
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            s.parse::<i64>().ok()?
        }
        serde_json::Value::Number(n) => n.as_i64()?,
        _ => return None,
    };
    (id > 0).then_some(plx_plex::plex::MediaId(id))
}

/// How long a link waits for its server to appear in the roster once Home is up: shared servers
/// are discovered after Home mounts. The metadata wait after it is `MenuPlayAwait`'s own ceiling.
const SERVER_WAIT_MS: u32 = 15_000;

/// How long a link waits for the playback it asked to end to be gone (the engine released, the
/// player page popped) before it gives up. The ritual finishes within a few frames and the return
/// hold is `CW_RETURN_HOLD_MS` (300 ms); this bounds an engine that never dies.
const LEAVE_WAIT_MS: u32 = 5_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreflightReq {
    pub(crate) gen: u32,
    pub(crate) target: TransientPreflight,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PreflightOutcome {
    /// Off-frame TLS `/identity` succeeded for `target.machine_id` (no slot registered yet).
    Verified,
    /// Validation or TLS `/identity` failed.
    Failed(String),
}

/// What one frame brings the link: a payload that arrived (already read by pure [`parse`]), an
/// off-frame preflight completion, or nothing new.
pub(crate) enum LinkEvent {
    Arrived(Parsed),
    Preflight { gen: u32, outcome: PreflightOutcome },
    Frame,
}

/// The roster facts [`DeepLink::step`] may ask about: a synchronous read port. Production's
/// [`GlobalRoster`] is the only code that reads the servers registry for the link; tests pass a
/// fixture.
pub(crate) trait LinkRoster {
    /// The server with this `machineIdentifier`, once the roster knows it.
    fn by_machine(&self, machine: &str) -> Option<ServerId>;
    /// The signed-in current server, once there is one.
    fn current(&self) -> Option<ServerId>;
}

/// Where the stack's root stands, as the link reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Root {
    /// Sign-in: no account yet. The link waits, and remembers it waited across a sign-in.
    Login,
    /// Home: signed in and settled.
    Home,
    /// Boot, the profile picker, onboarding: nothing to act in yet.
    Other,
}

/// Read-only facts for one step, built by [`link_inputs`] alone.
pub(crate) struct LinkEnv<'a> {
    pub(crate) now: u32,
    /// The window is foregrounded (`WindowActivity::allow_present`).
    pub(crate) foreground: bool,
    pub(crate) root: Root,
    /// A surface (the consent question, a menu) is up over the stack.
    pub(crate) surface_up: bool,
    /// `AppArg::FirstRunConsent` is currently up (must never be auto-dismissed).
    pub(crate) consent_up: bool,
    /// Opening/open modal surfaces that are not `FirstRunConsent`.
    pub(crate) dismissible_surfaces: Vec<plx_machine::machine::EntryId>,
    pub(crate) nav_pending: bool,
    /// Home is the settled top with nothing above it.
    pub(crate) home_settled: bool,
    /// A playback session stands: a player page is up, a parked one awaits its restore, or an
    /// engine is live that is not a preview. See [`session_stands`].
    pub(crate) session_stands: bool,
    /// Whether Plex Companion remote control is currently enabled (`RemoteControl::On`).
    pub(crate) remote_control_on: bool,
    pub(crate) roster: &'a dyn LinkRoster,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ArmTarget {
    /// Already-known permanent server slot in roster.
    Server(ServerId),
    /// Verified transient guest server to register on the main thread when arming.
    Transient(TransientPreflight),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LinkArm {
    pub(crate) target: ArmTarget,
    pub(crate) rk: String,
    pub(crate) open: bool,
    pub(crate) offset_ns: Option<i64>,
    pub(crate) play_queue_id: Option<i64>,
    pub(crate) from_companion: bool,
    pub(crate) version: Option<plx_plex::plex::MediaId>,
}

/// What a step asks for: existing effect values, plus the app-loop outputs.
#[derive(Default)]
pub(crate) struct LinkOut {
    pub(crate) fx: Vec<Fx<AppHost>>,
    /// The wait that lands the item (`MenuPlayAwait::for_external_launch`).
    pub(crate) arm: Option<LinkArm>,
    /// This step emitted `PlayerReq::Exit`: the link is ending playback, so a DID foreground that
    /// is being composed with it must not restore the film (`ForegroundInput::DidForegroundSuperseded`).
    pub(crate) leaves_playback: bool,
    /// Start off-frame HTTPS `/identity` check for a `transient-...` guest server.
    pub(crate) preflight: Option<PreflightReq>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum PreflightPhase {
    #[default]
    None,
    Requested { gen: u32 },
    Verified,
}

/// The link not yet handed to the menu-play wait. Owned by `App`; the state is private, so only
/// [`DeepLink::step`] writes it.
pub(crate) struct DeepLink {
    state: LinkState,
    next_preflight_gen: u32,
}

impl Default for DeepLink {
    fn default() -> Self {
        Self { state: LinkState::Idle, next_preflight_gen: 1 }
    }
}

#[derive(Default)]
enum LinkState {
    #[default]
    Idle,
    /// Parsed, waiting to act. `server_deadline` is set the first frame Home is the root and
    /// bounds the wait for the link's server; `crossed_sign_in` is set when the root was the
    /// sign-in screen while the link waited.
    Waiting {
        link: Link,
        server_deadline: Option<u32>,
        crossed_sign_in: bool,
        preflight: PreflightPhase,
    },
    /// The link asked playback to end (one `Exit`, emitted on entering this state) and waits for
    /// the session to be gone. `leave_deadline` bounds an engine that never dies.
    Leaving {
        link: Link,
        crossed_sign_in: bool,
        leave_deadline: u32,
        preflight_verified: bool,
    },
}

fn expired(now: u32, deadline: u32) -> bool { now.wrapping_sub(deadline) < u32::MAX / 2 }

fn log_line(line: impl Into<String>) -> Fx<AppHost> { Fx::Log(LogLine(line.into())) }

fn mint_gen(next: &mut u32) -> u32 {
    let gen = if *next == 0 { 1 } else { *next };
    *next = gen.wrapping_add(1);
    if *next == 0 {
        *next = 1;
    }
    gen
}

fn invalid_transient_target(link: &Link) -> Option<&'static str> {
    let target = link.preflight.as_ref()?;
    if link.action == Action::Open {
        return Some("deeplink: not opened (transient server supports play only)");
    }
    if link.server.as_deref() != Some(target.machine_id.as_str())
        || target.machine_id.is_empty()
        || !target.origin.is_tls()
        || !target.token.starts_with("transient-")
    {
        return Some("deeplink: not opened (invalid transient preflight target)");
    }
    None
}

impl DeepLink {
    /// One frame of the link. Pure: no IO, no globals; every line and request is returned.
    pub(crate) fn step(&mut self, event: LinkEvent, env: &LinkEnv) -> LinkOut {
        let mut out = LinkOut::default();
        match event {
            LinkEvent::Arrived(parsed) => match parsed {
                // A launch without a link (the launcher's own icon) leaves one still waiting alone.
                Parsed::None => {}
                Parsed::Bad => out.fx.push(log_line("deeplink: not opened (bad ratingKey)")),
                Parsed::Link(link) => {
                    if let Some(reason) = invalid_transient_target(&link) {
                        self.state = LinkState::Idle;
                        out.fx.push(log_line(reason));
                        return out;
                    }
                    out.fx.push(log_line(format!(
                        "deeplink: {:?} rk={} server={}", link.action, link.rk,
                        if link.server.is_some() { "named" } else { "current" })));
                    self.state = match std::mem::take(&mut self.state) {
                        // A newer link replaces the one on its way out; the Exit is not sent twice.
                        LinkState::Leaving { crossed_sign_in, leave_deadline, .. } => LinkState::Leaving {
                            link,
                            crossed_sign_in,
                            leave_deadline,
                            preflight_verified: false,
                        },
                        _ => LinkState::Waiting {
                            link,
                            server_deadline: None,
                            crossed_sign_in: false,
                            preflight: PreflightPhase::None,
                        },
                    };
                }
            },
            LinkEvent::Preflight { gen, outcome } => {
                if let LinkState::Waiting { link, preflight, .. } = &mut self.state {
                    if *preflight == (PreflightPhase::Requested { gen }) {
                        match outcome {
                            PreflightOutcome::Verified => {
                                *preflight = PreflightPhase::Verified;
                            }
                            PreflightOutcome::Failed(reason) => {
                                if link
                                    .preflight
                                    .as_ref()
                                    .is_some_and(|t| env.roster.by_machine(&t.machine_id).is_some())
                                {
                                    *preflight = PreflightPhase::None;
                                } else {
                                    self.state = LinkState::Idle;
                                    out.fx.push(log_line(format!(
                                        "deeplink: not opened (transient server /identity failed: {reason})"
                                    )));
                                    return out;
                                }
                            }
                        }
                    }
                }
            }
            LinkEvent::Frame => {}
        }
        if matches!(self.state, LinkState::Leaving { .. }) {
            return self.leaving(env, out);
        }
        let LinkState::Waiting { link, server_deadline, crossed_sign_in, preflight } = &mut self.state else {
            return out;
        };
        match env.root {
            Root::Login => {
                *crossed_sign_in = true;
                *server_deadline = None;
                *preflight = PreflightPhase::None;
                return out;
            }
            Root::Other => {
                *server_deadline = None;
                *preflight = PreflightPhase::None;
                return out;
            }
            Root::Home => {}
        }
        if link.from_companion && !env.remote_control_on {
            self.state = LinkState::Idle;
            out.fx.push(log_line("deeplink: dropped (remote control is off)"));
            return out;
        }
        if link.server.is_none() && *crossed_sign_in {
            self.state = LinkState::Idle;
            out.fx.push(log_line("deeplink: dropped (signed in after the link arrived; it names no server)"));
            return out;
        }
        let deadline = *server_deadline.get_or_insert(env.now.wrapping_add(SERVER_WAIT_MS));
        let lookup_machine = link
            .preflight
            .as_ref()
            .map(|t| t.machine_id.as_str())
            .or(link.server.as_deref());
        let resolved = if let Some(machine) = lookup_machine {
            if let Some(perm_sid) = env.roster.by_machine(machine) {
                Some(ArmTarget::Server(perm_sid))
            } else if let Some(target) = link.preflight.clone() {
                match *preflight {
                    PreflightPhase::None => {
                        let gen = mint_gen(&mut self.next_preflight_gen);
                        *preflight = PreflightPhase::Requested { gen };
                        out.preflight = Some(PreflightReq { gen, target });
                        return out;
                    }
                    PreflightPhase::Requested { .. } => {
                        if expired(env.now, deadline) {
                            self.state = LinkState::Idle;
                            out.fx.push(log_line("deeplink: not opened (server not available)"));
                        }
                        return out;
                    }
                    PreflightPhase::Verified => Some(ArmTarget::Transient(target)),
                }
            } else {
                None
            }
        } else {
            env.roster.current().map(ArmTarget::Server)
        };
        let Some(target) = resolved else {
            if expired(env.now, deadline) {
                self.state = LinkState::Idle;
                out.fx.push(log_line("deeplink: not opened (server not available)"));
            }
            return out;
        };
        // The window comes first: an Exit drained while hidden would tear the session down (the
        // scrobble, the transcode stop, the hub refetch) before the DID's `network_changed` and
        // reread resume, and a 0x106 right behind it would find the link already leaving and
        // restore the film just to be stopped. The DID steps the link with the window up
        // (`did_foreground_with_link`), so the Exit and the superseding DID land together there.
        if !env.foreground {
            return out;
        }
        // The resolve above came first, so a link that can never open never stops the viewer's
        // film. Leaving early is good, even over the player's own overlays: the ritual closes them.
        if env.session_stands {
            let LinkState::Waiting { link, crossed_sign_in, preflight, .. } = std::mem::take(&mut self.state) else {
                return out;
            };
            self.state = LinkState::Leaving {
                link,
                crossed_sign_in,
                leave_deadline: env.now.wrapping_add(LEAVE_WAIT_MS),
                preflight_verified: matches!(preflight, PreflightPhase::Verified),
            };
            out.fx.push(Fx::App(AppFx::Player(PlayerReq::Exit)));
            out.leaves_playback = true;
            return out;
        }
        if env.surface_up {
            if link.dismiss_non_consent_modals && !env.consent_up {
                for &id in &env.dismissible_surfaces {
                    out.fx.push(Fx::Nav(NavOp::Dismiss(id)));
                }
            }
            return out;
        }
        // Home alone underneath, so BACK off the page lands there: unwind whatever stands above it
        // and wait for that to settle before asking.
        if !env.home_settled {
            if !env.nav_pending {
                out.fx.push(Fx::Nav(NavOp::SelectTab(AppArg::Home)));
            }
            return out;
        }
        let LinkState::Waiting { mut link, .. } = std::mem::take(&mut self.state) else { return out };
        // FinNative: the installed backend reads the id in the form its own rating keys take.
        if let Some(b) = plx_plex::plex::backend::active() {
            match b.item_key(&link.rk) {
                Some(rk) => link.rk = rk,
                None => {
                    out.fx.push(log_line("deeplink: not opened (the item id is not one this server's items take)"));
                    return out;
                }
            }
        }
        let open = link.action == Action::Open;
        if let ArmTarget::Server(sid) = target {
            out.fx.push(Fx::App(AppFx::Store(
                plx_data::stores::StoreId::Metadata,
                plx_data::stores::StoreCmd::Metadata(plx_data::stores::metadata::MetadataCmd::RequestDetail {
                    sid, rk: link.rk.clone() }),
            )));
            out.arm = Some(LinkArm {
                target: ArmTarget::Server(sid),
                rk: link.rk,
                open,
                offset_ns: link.offset_ns,
                play_queue_id: link.play_queue_id,
                from_companion: link.from_companion,
                version: link.version,
            });
        } else {
            out.arm = Some(LinkArm {
                target,
                rk: link.rk,
                open: false,
                offset_ns: link.offset_ns,
                play_queue_id: link.play_queue_id,
                from_companion: link.from_companion,
                version: link.version,
            });
        }
        out
    }

    /// A frame in `Leaving`: back to `Waiting` once the session is gone and the stack has
    /// settled, or give up past the deadline. Emits nothing else, so there is never a second Exit.
    fn leaving(&mut self, env: &LinkEnv, mut out: LinkOut) -> LinkOut {
        let LinkState::Leaving { link, crossed_sign_in, leave_deadline, preflight_verified } = std::mem::take(&mut self.state) else {
            return out;
        };
        if !env.session_stands && !env.nav_pending {
            if link.from_companion && !env.remote_control_on {
                out.fx.push(log_line("deeplink: dropped (remote control is off)"));
                return out;
            }
            self.state = LinkState::Waiting {
                link,
                server_deadline: None,
                crossed_sign_in,
                preflight: if preflight_verified { PreflightPhase::Verified } else { PreflightPhase::None },
            };
        } else if expired(env.now, leave_deadline) {
            out.fx.push(log_line("deeplink: not opened (playback did not end)"));
        } else {
            self.state = LinkState::Leaving {
                link,
                crossed_sign_in,
                leave_deadline,
                preflight_verified,
            };
        }
        out
    }

    /// Cancel any pending or leaving Companion-originated link without disturbing launcher links.
    pub(crate) fn cancel_companion(&mut self) {
        let is_companion = match &self.state {
            LinkState::Waiting { link, .. } | LinkState::Leaving { link, .. } => link.from_companion,
            LinkState::Idle => false,
        };
        if is_companion {
            self.state = LinkState::Idle;
        }
    }

    #[cfg(test)]
    pub(crate) fn leaving_for_test(link: Link, leave_deadline: u32) -> Self {
        DeepLink {
            state: LinkState::Leaving {
                link,
                crossed_sign_in: false,
                leave_deadline,
                preflight_verified: false,
            },
            next_preflight_gen: 1,
        }
    }

    #[cfg(test)]
    pub(crate) fn waiting_for_test(link: Link, server_deadline: Option<u32>, crossed_sign_in: bool) -> Self {
        DeepLink {
            state: LinkState::Waiting {
                link,
                server_deadline,
                crossed_sign_in,
                preflight: PreflightPhase::None,
            },
            next_preflight_gen: 1,
        }
    }

    /// The route rig's "settled" check.
    #[cfg(test)]
    pub(crate) fn is_idle(&self) -> bool { matches!(self.state, LinkState::Idle) }

    #[cfg(test)]
    pub(crate) fn is_leaving(&self) -> bool { matches!(self.state, LinkState::Leaving { .. }) }

    #[cfg(test)]
    fn leaving_rk(&self) -> Option<&str> {
        match &self.state { LinkState::Leaving { link, .. } => Some(&link.rk), _ => None }
    }

    #[cfg(test)]
    fn is_crossed(&self) -> bool {
        matches!(self.state, LinkState::Waiting { crossed_sign_in: true, .. })
    }

    #[cfg(test)]
    fn server_deadline(&self) -> Option<u32> {
        match self.state { LinkState::Waiting { server_deadline, .. } => server_deadline, _ => None }
    }
}

/// Production's roster: the one place the link reads the servers registry.
pub(crate) struct GlobalRoster;

impl LinkRoster for GlobalRoster {
    fn by_machine(&self, machine: &str) -> Option<ServerId> { plx_plex::plex::id_of_machine(machine) }
    fn current(&self) -> Option<ServerId> {
        plx_plex::plex::client_opt().map(|_| plx_plex::plex::current_server())
    }
}

/// Does a playback session stand: a player page mounted, a parked one awaiting its restore, or a
/// live engine that is not a preview? Pure over the facts `run.rs` reads.
pub(crate) fn session_stands(player_mounted: bool, awaiting_load: bool, engine_live: bool, preview: bool) -> bool {
    player_mounted || awaiting_load || (engine_live && !preview)
}

/// The payloads that arrived since the last frame, as the one event the step takes: the LAST real
/// link wins, and a payload without a `plex` object (a second tile press, the launcher sending
/// `launch` twice) does not displace one that came before it. With no link, a bad one is reported,
/// else a link-less launch is `Arrived(None)`; no payload at all is a plain frame.
fn fold_all_arrivals(raws: &[String], external: impl IntoIterator<Item = Link>) -> LinkEvent {
    let mut folded: Option<Parsed> = None;
    for raw in raws {
        let parsed = parse(raw);
        folded = match (folded, parsed) {
            (_, link @ Parsed::Link(_)) => Some(link),
            (Some(link @ Parsed::Link(_)), _) => Some(link),
            (_, other) => Some(other),
        };
    }
    for link in external {
        folded = Some(Parsed::Link(link));
    }
    folded.map_or(LinkEvent::Frame, LinkEvent::Arrived)
}

#[cfg(test)]
fn fold_arrivals(raws: &[String]) -> LinkEvent {
    fold_all_arrivals(raws, std::iter::empty())
}

fn link_env(
    pages: &plx_ui::dispatch::Dispatcher<AppHost>,
    foreground: bool,
    session_stands: bool,
    now: u32,
) -> LinkEnv<'static> {
    let root = match pages.nav.tabs.stack.entries.first().map(|e| &e.arg) {
        Some(AppArg::Login) => Root::Login,
        Some(AppArg::Home) => Root::Home,
        _ => Root::Other,
    };
    let dismissible_surfaces = pages
        .nav
        .modals
        .surfaces
        .iter()
        .filter(|s| {
            !super::bridge::is_first_run_consent(&s.entry.arg)
                && matches!(
                    s.phase,
                    plx_ui::containers::modal::Phase::Opening | plx_ui::containers::modal::Phase::Open
                )
        })
        .map(|s| s.entry.id)
        .collect();
    LinkEnv {
        now,
        foreground,
        root,
        surface_up: pages.surface_up(),
        consent_up: super::bridge::consent_up(pages),
        dismissible_surfaces,
        nav_pending: pages.has_pending_navigation(),
        home_settled: super::bridge::top_settled_on(pages, &AppArg::Home),
        session_stands,
        remote_control_on: plx_media::route::remote_control() == plx_plex::plex::session::RemoteControl::On,
        roster: &GlobalRoster,
    }
}

/// **The one function that reads the outside world for the link:** the launch slot (a payload that
/// arrived, read by pure [`parse`]), the window, the nav stack and the roster port.
#[allow(dead_code)]
pub(crate) fn link_inputs(
    pages: &plx_ui::dispatch::Dispatcher<AppHost>,
    foreground: bool,
    session_stands: bool,
    now: u32,
) -> (LinkEvent, LinkEnv<'static>) {
    let event = fold_all_arrivals(&plx_os::tv::launch::take_all(), std::iter::empty());
    (event, link_env(pages, foreground, session_stands, now))
}

/// Drain all off-frame preflight completions, OS launch payloads, and queued external links for one
/// frame, stepping [`DeepLink::step`] for each without touching IO or the main-thread registry.
pub(crate) fn step_with_driver(
    pages: &plx_ui::dispatch::Dispatcher<AppHost>,
    link: &mut DeepLink,
    mut driver: Option<&mut super::adapters::deeplink_preflight::DeeplinkPreflightDriver>,
    foreground: bool,
    session_stands: bool,
    now: u32,
) -> (Vec<LinkOut>, bool) {
    let completions = driver.as_deref_mut().map_or_else(Vec::new, |d| d.drain_completions());
    let external = driver.map_or_else(Vec::new, |d| d.drain_external_links());
    let os_raws = plx_os::tv::launch::take_all();
    let arrived = fold_all_arrivals(&os_raws, external);
    let env = link_env(pages, foreground, session_stands, now);

    let mut outs = Vec::with_capacity(completions.len() + 1);
    let mut leaves_playback = false;
    let mut stepped = false;

    if !matches!(arrived, LinkEvent::Frame) {
        let out = link.step(arrived, &env);
        leaves_playback |= out.leaves_playback;
        outs.push(out);
        stepped = true;
    }

    for (gen, outcome) in completions {
        let out = link.step(LinkEvent::Preflight { gen, outcome }, &env);
        leaves_playback |= out.leaves_playback;
        outs.push(out);
        stepped = true;
    }

    if !stepped {
        let out = link.step(LinkEvent::Frame, &env);
        leaves_playback |= out.leaves_playback;
        outs.push(out);
    }

    (outs, leaves_playback)
}

/// Hand a step's output to the executors that already exist. It makes no decisions: a structural
/// op goes through `Dispatcher::request`, any other effect through `Dispatcher::emit`, off-frame
/// preflight requests go to `driver.start`, and ephemeral guest slots register on the main thread
/// only when arming `MenuPlayAwait`.
pub(crate) fn perform_with_driver(
    out: LinkOut,
    pages: &mut plx_ui::dispatch::Dispatcher<AppHost>,
    menu_play_await: &mut Option<super::input::MenuPlayAwait>,
    driver: Option<&mut super::adapters::deeplink_preflight::DeeplinkPreflightDriver>,
    now: u32,
) {
    for fx in out.fx {
        match fx {
            Fx::Nav(op) => pages.request(MachineId::Nav, op),
            other => pages.emit(MachineId::Nav, other),
        }
    }
    if let Some(req) = out.preflight {
        if let Some(driver) = driver {
            driver.start(req);
        } else {
            plx_base::eventlog::log("deeplink: preflight requested with no driver");
        }
    }
    if let Some(arm) = out.arm {
        if !arm.open
            && !super::run::admit_door_play(pages, false, now, || {
                let (sid, transient) = match &arm.target {
                    ArmTarget::Server(sid) => (*sid, None),
                    ArmTarget::Transient(t) => (
                        plx_plex::plex::id_of_machine(&t.machine_id)
                            .unwrap_or(plx_plex::plex::ServerId::UNSET),
                        Some(t.clone()),
                    ),
                };
                Some(super::PendingExtensionPlay::ShowSeasonHero {
                    sid,
                    transient,
                    expect: arm.rk.clone(),
                    season_index: None,
                    hud_ms: plx_screens::player::input::HUD_LINGER_MS,
                    offset_ns: arm.offset_ns,
                    play_queue_id: arm.play_queue_id,
                    is_companion: arm.from_companion,
                    stay_on_miss: true,
                    version: arm.version,
                    version_from_link: arm.version.is_some(),
                })
            })
        {
            return;
        }
        super::input::retire_menu_play_await(menu_play_await);
        let sid = match arm.target {
            ArmTarget::Server(sid) => sid,
            ArmTarget::Transient(target) => {
                let sid = plx_plex::plex::id_of_machine(&target.machine_id).unwrap_or_else(|| {
                    plx_plex::plex::register_ephemeral_companion(
                        &target.machine_id,
                        &target.origin,
                        &target.token,
                        target.pin.as_ref(),
                    )
                });
                if !sid.is_set() {
                    plx_base::eventlog::log("deeplink: not opened (ephemeral slot budget exhausted)");
                    return;
                }
                pages.emit(
                    MachineId::Nav,
                    Fx::App(AppFx::Store(
                        plx_data::stores::StoreId::Metadata,
                        plx_data::stores::StoreCmd::Metadata(
                            plx_data::stores::metadata::MetadataCmd::RequestDetail {
                                sid,
                                rk: arm.rk.clone(),
                            },
                        ),
                    )),
                );
                sid
            }
        };
        *menu_play_await = Some(
            super::input::MenuPlayAwait::for_external_launch(
                sid,
                arm.rk,
                arm.open,
                arm.offset_ns,
                arm.play_queue_id,
                arm.from_companion,
                now,
            )
            .with_companion(arm.from_companion)
            .with_link_version(arm.version),
        );
    }
}

pub(crate) fn perform_all(
    outs: Vec<LinkOut>,
    pages: &mut plx_ui::dispatch::Dispatcher<AppHost>,
    menu_play_await: &mut Option<super::input::MenuPlayAwait>,
    mut driver: Option<&mut super::adapters::deeplink_preflight::DeeplinkPreflightDriver>,
    now: u32,
) {
    for out in outs {
        perform_with_driver(out, pages, menu_play_await, driver.as_deref_mut(), now);
    }
}

/// One frame of the link with an optional off-frame preflight driver, run just before `menu_play_tick`.
pub(crate) fn frame_with_driver(
    pages: &mut plx_ui::dispatch::Dispatcher<AppHost>,
    link: &mut DeepLink,
    menu_play_await: &mut Option<super::input::MenuPlayAwait>,
    mut driver: Option<&mut super::adapters::deeplink_preflight::DeeplinkPreflightDriver>,
    foreground: bool,
    session_stands: bool,
    now: u32,
) {
    let (outs, _) = step_with_driver(pages, link, driver.as_deref_mut(), foreground, session_stands, now);
    perform_all(outs, pages, menu_play_await, driver, now);
}

/// One frame of the link, run just before `menu_play_tick`: read, step, perform.
#[allow(dead_code)]
pub(crate) fn frame(
    pages: &mut plx_ui::dispatch::Dispatcher<AppHost>,
    link: &mut DeepLink,
    menu_play_await: &mut Option<super::input::MenuPlayAwait>,
    foreground: bool,
    session_stands: bool,
    now: u32,
) {
    frame_with_driver(pages, link, menu_play_await, None, foreground, session_stands, now);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(server: Option<&str>, rk: &str, action: Action) -> Parsed {
        Parsed::Link(Link::simple(server.map(str::to_owned), rk.to_owned(), action))
    }

    /// The cold-launch argument exactly as SAM wrote it on the television (webOS 9.2.2).
    #[test]
    fn reads_sams_cold_launch_argument() {
        let raw = r#"{"event":"launch","reason":"undefined","appId":"com.beb.plxnative","parameters":{"plex":{"server":"abc123","ratingKey":"12345","action":"open"}},"interfaceVersion":2,"interfaceMethod":"registerApp","@system_native_app":true}"#;
        assert_eq!(parse(raw), link(Some("abc123"), "12345", Action::Open));
    }

    #[test]
    fn reads_play() {
        let raw = r#"{"event":"launch","parameters":{"plex":{"ratingKey":"77","action":"play"}}}"#;
        assert_eq!(parse(raw), link(None, "77", Action::Play));
    }

    #[test]
    fn server_is_optional_and_unknown_keys_are_ignored() {
        let p = |plex: &str| parse(&format!(r#"{{"parameters":{{"plex":{plex}}}}}"#));
        assert_eq!(p(r#"{"ratingKey":42,"future":true}"#), link(None, "42", Action::Open));
        assert_eq!(p(r#"{"ratingKey":"9","server":""}"#), link(None, "9", Action::Open));
        assert_eq!(p(r#"{"ratingKey":"9","action":"rewind"}"#), link(None, "9", Action::Open));
        // The params object itself, outside `parameters`, is not where SAM puts it.
        assert_eq!(parse(r#"{"plex":{"ratingKey":"9"}}"#), Parsed::None);
    }

    #[test]
    fn reads_the_version_a_link_names_and_ignores_a_malformed_one() {
        let p = |plex: &str| parse(&format!(r#"{{"parameters":{{"plex":{plex}}}}}"#));
        let with = |media: Option<i64>| {
            let mut l = Link::simple(None, "9".into(), Action::Play);
            l.version = media.map(plx_plex::plex::MediaId);
            Parsed::Link(l)
        };
        assert_eq!(p(r#"{"ratingKey":"9","action":"play","media":"502"}"#), with(Some(502)));
        assert_eq!(p(r#"{"ratingKey":"9","action":"play","media":502}"#), with(Some(502)));
        assert_eq!(p(r#"{"ratingKey":"9","action":"play","media":" 7 "}"#), with(Some(7)));
        // A malformed version is not a malformed link: the version is ignored.
        for bad in [r#""""#, r#""5a""#, r#""+5""#, "0", "-3", "1.5", r#""99999999999999999999""#, "null", "[1]"] {
            assert_eq!(p(&format!(r#"{{"ratingKey":"9","action":"play","media":{bad}}}"#)), with(None), "{bad}");
        }
    }

    /// The step carries the version to the landing it arms.
    #[test]
    fn the_armed_landing_carries_the_links_version() {
        let mut dl = DeepLink::default();
        let mut l = Link::simple(None, "7".into(), Action::Open);
        l.version = Some(plx_plex::plex::MediaId(502));
        let out = dl.step(LinkEvent::Arrived(Parsed::Link(l)), &env(&KNOWN));
        assert!(matches!(out.arm, Some(LinkArm { ref rk, open: true, version: Some(plx_plex::plex::MediaId(502)), .. }) if rk == "7"),
            "{:?}", out.arm);
    }

    #[test]
    fn junk_is_bad_and_no_plex_object_is_an_ordinary_launch() {
        assert_eq!(parse("not json"), Parsed::None);
        assert_eq!(parse(r#"{"event":"launch","parameters":{}}"#), Parsed::None);
        assert_eq!(parse(r#"{"event":"launch","parameters":{"other":1}}"#), Parsed::None);
        for bad in [
            r#"{}"#,
            r#""12345""#,
            r#"{"ratingKey":""}"#,
            r#"{"ratingKey":"../library"}"#,
            r#"{"ratingKey":"1?X-Plex-Token=a"}"#,
            r#"{"ratingKey":"1/children"}"#,
            r#"{"ratingKey":"1%2F2"}"#,
            r#"{"ratingKey":"1 2"}"#,
            r#"{"ratingKey":-3}"#,
            r#"{"ratingKey":1.5}"#,
        ] {
            assert_eq!(parse(&format!(r#"{{"parameters":{{"plex":{bad}}}}}"#)), Parsed::Bad, "{bad}");
        }
    }

    #[test]
    fn a_guid_shaped_key_is_read_as_given_and_the_length_is_bounded() {
        let p = |rk: &str| parse(&format!(r#"{{"parameters":{{"plex":{{"ratingKey":"{rk}"}}}}}}"#));
        assert_eq!(p("f137a2dd21bbc1b99aa5c0f6bf02a805"),
            link(None, "f137a2dd21bbc1b99aa5c0f6bf02a805", Action::Open));
        assert_eq!(p("F137A2DD-21BB-C1B9-9AA5-C0F6BF02A805"),
            link(None, "F137A2DD-21BB-C1B9-9AA5-C0F6BF02A805", Action::Open));
        assert_eq!(p(&"7".repeat(64)), link(None, &"7".repeat(64), Action::Open));
        assert_eq!(p(&"7".repeat(65)), Parsed::Bad);
    }

    /// A Sentry crash envelope path (`main.c` hands that to the spooler first) is not a launch.
    #[test]
    fn a_sentry_envelope_path_is_not_a_link() {
        assert_eq!(parse("/tmp/plxnative/.sentry-native/abc.envelope"), Parsed::None);
    }

    // The link's pure step: a fixture roster and env, one event in, the exact state and effects out.

    struct FixedRoster {
        named: Option<(&'static str, ServerId)>,
        current: Option<ServerId>,
    }

    impl LinkRoster for FixedRoster {
        fn by_machine(&self, machine: &str) -> Option<ServerId> {
            self.named.filter(|(m, _)| *m == machine).map(|(_, sid)| sid)
        }
        fn current(&self) -> Option<ServerId> { self.current }
    }

    const KNOWN: FixedRoster = FixedRoster { named: Some(("abc", ServerId::UNSET)), current: Some(ServerId::UNSET) };
    const EMPTY: FixedRoster = FixedRoster { named: None, current: None };

    fn env(roster: &FixedRoster) -> LinkEnv<'_> {
        LinkEnv {
            now: 1_000,
            foreground: true,
            root: Root::Home,
            surface_up: false,
            consent_up: false,
            dismissible_surfaces: Vec::new(),
            nav_pending: false,
            home_settled: true,
            session_stands: false,
            remote_control_on: true,
            roster,
        }
    }

    fn fx_names(fx: &[Fx<AppHost>]) -> Vec<String> {
        fx.iter().map(|f| match f {
            Fx::Log(LogLine(line)) => format!("log:{line}"),
            Fx::Nav(NavOp::SelectTab(AppArg::Home)) => "select-home".to_owned(),
            Fx::Nav(NavOp::Dismiss(id)) => format!("dismiss:{id:?}"),
            Fx::App(AppFx::Player(PlayerReq::Exit)) => "exit".to_owned(),
            Fx::App(AppFx::Store(
                plx_data::stores::StoreId::Metadata,
                plx_data::stores::StoreCmd::Metadata(plx_data::stores::metadata::MetadataCmd::RequestDetail { rk, .. }),
            )) => format!("request-detail:{rk}"),
            _ => panic!("the link emitted an effect it must not"),
        }).collect()
    }

    fn waiting(server: Option<&str>, crossed: bool) -> DeepLink {
        DeepLink::waiting_for_test(
            Link::simple(server.map(str::to_owned), "7".into(), Action::Open), None, crossed)
    }

    #[test]
    fn link_step_login_waits_and_marks_the_sign_in() {
        let mut link = waiting(None, false);
        let mut e = env(&EMPTY);
        e.root = Root::Login;
        let out = link.step(LinkEvent::Frame, &e);
        assert!(fx_names(&out.fx).is_empty() && out.arm.is_none());
        assert!(link.is_crossed() && !link.is_idle());
    }

    #[test]
    fn link_step_the_picker_and_onboarding_wait_without_marking_a_sign_in() {
        let mut link = waiting(None, false);
        let mut e = env(&KNOWN);
        e.root = Root::Other;
        let out = link.step(LinkEvent::Frame, &e);
        assert!(fx_names(&out.fx).is_empty() && out.arm.is_none());
        assert!(!link.is_crossed() && !link.is_idle() && link.server_deadline().is_none());
    }

    #[test]
    fn link_step_a_serverless_link_that_crossed_a_sign_in_is_dropped() {
        let mut link = waiting(None, true);
        let out = link.step(LinkEvent::Frame, &env(&KNOWN));
        assert_eq!(fx_names(&out.fx),
            ["log:deeplink: dropped (signed in after the link arrived; it names no server)"]);
        assert!(out.arm.is_none() && link.is_idle());
    }

    #[test]
    fn link_step_a_named_link_that_crossed_a_sign_in_lands() {
        let mut link = waiting(Some("abc"), true);
        let out = link.step(LinkEvent::Frame, &env(&KNOWN));
        assert_eq!(fx_names(&out.fx), ["request-detail:7"]);
        assert!(matches!(out.arm, Some(LinkArm { target: ArmTarget::Server(_), ref rk, open: true, .. }) if rk == "7") && link.is_idle());
    }

    #[test]
    fn link_step_the_server_wait_starts_at_home_and_expires() {
        let mut link = waiting(Some("zzz"), false);
        let mut e = env(&KNOWN);
        let out = link.step(LinkEvent::Frame, &e);
        assert!(fx_names(&out.fx).is_empty() && !link.is_idle());
        assert_eq!(link.server_deadline(), Some(1_000 + SERVER_WAIT_MS));
        e.now = 1_000 + SERVER_WAIT_MS;
        let out = link.step(LinkEvent::Frame, &e);
        assert_eq!(fx_names(&out.fx), ["log:deeplink: not opened (server not available)"]);
        assert!(link.is_idle());
    }

    #[test]
    fn link_step_the_server_wait_runs_under_a_surface() {
        let mut link = waiting(Some("zzz"), false);
        let mut e = env(&KNOWN);
        e.surface_up = true;
        link.step(LinkEvent::Frame, &e);
        assert_eq!(link.server_deadline(), Some(1_000 + SERVER_WAIT_MS));
    }

    #[test]
    fn link_step_waits_under_a_surface_and_while_backgrounded() {
        for (surface_up, foreground) in [(true, true), (false, false), (true, false)] {
            let mut link = waiting(None, false);
            let mut e = env(&KNOWN);
            e.surface_up = surface_up;
            e.foreground = foreground;
            e.home_settled = false;
            let out = link.step(LinkEvent::Frame, &e);
            assert!(fx_names(&out.fx).is_empty() && out.arm.is_none() && !link.is_idle(),
                "surface_up={surface_up} foreground={foreground}");
        }
    }

    #[test]
    fn link_step_unwinds_to_home_once_and_waits_for_the_commit() {
        let mut link = waiting(None, false);
        let mut e = env(&KNOWN);
        e.home_settled = false;
        assert_eq!(fx_names(&link.step(LinkEvent::Frame, &e).fx), ["select-home"]);
        e.nav_pending = true;
        assert!(fx_names(&link.step(LinkEvent::Frame, &e).fx).is_empty());
        assert!(!link.is_idle());
    }

    #[test]
    fn link_step_the_landing_requests_the_item_and_arms_the_wait() {
        let mut link = waiting(None, false);
        let out = link.step(LinkEvent::Frame, &env(&KNOWN));
        assert_eq!(fx_names(&out.fx), ["request-detail:7"]);
        assert!(matches!(out.arm, Some(LinkArm { target: ArmTarget::Server(_), ref rk, open: true, .. }) if rk == "7") && link.is_idle());
    }

    #[test]
    fn link_step_an_arrival_logs_and_a_bad_key_changes_nothing() {
        let mut link = DeepLink::default();
        let mut e = env(&KNOWN);
        e.root = Root::Other;
        let arrived = LinkEvent::Arrived(Parsed::Link(Link::simple(None, "9".into(), Action::Play)));
        let out = link.step(arrived, &e);
        assert_eq!(fx_names(&out.fx), ["log:deeplink: Play rk=9 server=current"]);
        assert!(!link.is_idle());
        let out = link.step(LinkEvent::Arrived(Parsed::Bad), &e);
        assert_eq!(fx_names(&out.fx), ["log:deeplink: not opened (bad ratingKey)"]);
        let out = link.step(LinkEvent::Arrived(Parsed::None), &e);
        assert!(fx_names(&out.fx).is_empty() && !link.is_idle());
    }

    #[test]
    fn deadlines_wrap() {
        assert!(!expired(100, 200));
        assert!(expired(200, 200));
        assert!(expired(5, u32::MAX - 5));
    }

    fn standing(roster: &FixedRoster) -> LinkEnv<'_> {
        let mut e = env(roster);
        e.session_stands = true;
        e
    }

    #[test]
    fn link_step_a_standing_session_is_left_with_one_exit() {
        let mut link = waiting(None, false);
        let out = link.step(LinkEvent::Frame, &standing(&KNOWN));
        assert_eq!(fx_names(&out.fx), ["exit"]);
        assert!(out.leaves_playback && out.arm.is_none() && link.is_leaving());
        // Every later frame while it stands emits nothing, and the link stays.
        let out = link.step(LinkEvent::Frame, &standing(&KNOWN));
        assert!(fx_names(&out.fx).is_empty() && !out.leaves_playback && link.is_leaving());
    }

    #[test]
    fn link_step_an_arrival_while_leaving_replaces_the_link_without_a_second_exit() {
        let mut link = DeepLink::leaving_for_test(
            Link::simple(None, "7".into(), Action::Open), 1_000 + LEAVE_WAIT_MS);
        let arrived = LinkEvent::Arrived(Parsed::Link(Link::simple(None, "9".into(), Action::Play)));
        let out = link.step(arrived, &standing(&KNOWN));
        assert_eq!(fx_names(&out.fx), ["log:deeplink: Play rk=9 server=current"]);
        assert!(!out.leaves_playback && link.is_leaving() && link.leaving_rk() == Some("9"));
    }

    #[test]
    fn link_step_leaving_waits_while_the_session_or_the_stack_moves() {
        let mut link = DeepLink::leaving_for_test(
            Link::simple(None, "7".into(), Action::Open), 1_000 + LEAVE_WAIT_MS);
        let mut e = env(&KNOWN);
        e.nav_pending = true;
        assert!(fx_names(&link.step(LinkEvent::Frame, &e).fx).is_empty() && link.is_leaving());
        e.nav_pending = false;
        e.session_stands = true;
        assert!(fx_names(&link.step(LinkEvent::Frame, &e).fx).is_empty() && link.is_leaving());
    }

    #[test]
    fn link_step_leaving_returns_to_waiting_once_the_session_is_gone() {
        let mut link = DeepLink::leaving_for_test(
            Link::simple(None, "7".into(), Action::Open), 1_000 + LEAVE_WAIT_MS);
        let out = link.step(LinkEvent::Frame, &env(&KNOWN));
        assert!(fx_names(&out.fx).is_empty() && out.arm.is_none() && !out.leaves_playback);
        assert!(!link.is_leaving() && !link.is_idle());
        // …and the next frame lands it, in the usual order.
        let out = link.step(LinkEvent::Frame, &env(&KNOWN));
        assert_eq!(fx_names(&out.fx), ["request-detail:7"]);
        assert!(out.arm.is_some() && link.is_idle());
    }

    #[test]
    fn link_step_a_playback_that_never_ends_gives_up_at_the_leave_deadline() {
        let mut link = waiting(None, false);
        link.step(LinkEvent::Frame, &standing(&KNOWN));
        let mut e = standing(&KNOWN);
        e.now = 1_000 + LEAVE_WAIT_MS - 1;
        assert!(fx_names(&link.step(LinkEvent::Frame, &e).fx).is_empty() && link.is_leaving());
        e.now = 1_000 + LEAVE_WAIT_MS;
        let out = link.step(LinkEvent::Frame, &e);
        assert_eq!(fx_names(&out.fx), ["log:deeplink: not opened (playback did not end)"]);
        assert!(link.is_idle() && !out.leaves_playback);
    }

    #[test]
    fn link_step_an_unresolvable_server_never_stops_the_film() {
        let mut link = waiting(Some("zzz"), false);
        let out = link.step(LinkEvent::Frame, &standing(&KNOWN));
        assert!(fx_names(&out.fx).is_empty() && !out.leaves_playback && !link.is_leaving());
    }

    #[test]
    fn link_step_backgrounded_it_does_nothing_until_the_window_is_up() {
        let mut link = waiting(None, false);
        let mut e = standing(&KNOWN);
        e.foreground = false;
        e.home_settled = false;
        // A standing session is not exited while hidden, and nothing else moves either.
        let out = link.step(LinkEvent::Frame, &e);
        assert!(fx_names(&out.fx).is_empty() && out.arm.is_none() && !out.leaves_playback);
        assert!(!link.is_leaving() && !link.is_idle());
        // The DID's step has the window up: the Exit goes out then.
        e.foreground = true;
        let out = link.step(LinkEvent::Frame, &e);
        assert_eq!(fx_names(&out.fx), ["exit"]);
        assert!(out.arm.is_none() && out.leaves_playback && link.is_leaving());
    }

    #[test]
    fn fold_arrivals_keeps_the_last_real_link_and_a_linkless_launch_displaces_nothing() {
        let l = |rk: &str| format!(r#"{{"parameters":{{"plex":{{"ratingKey":"{rk}"}}}}}}"#);
        let plain = r#"{"event":"relaunch","parameters":{}}"#.to_owned();
        let bad = r#"{"parameters":{"plex":{}}}"#.to_owned();
        let rk_of = |e: LinkEvent| match e {
            LinkEvent::Arrived(Parsed::Link(link)) => link.rk,
            LinkEvent::Arrived(Parsed::Bad) => "bad".into(),
            LinkEvent::Arrived(Parsed::None) => "none".into(),
            LinkEvent::Preflight { .. } => "preflight".into(),
            LinkEvent::Frame => "frame".into(),
        };
        assert_eq!(rk_of(fold_arrivals(&[])), "frame");
        assert_eq!(rk_of(fold_arrivals(&[plain.clone()])), "none");
        assert_eq!(rk_of(fold_arrivals(&[l("1"), plain.clone()])), "1");
        assert_eq!(rk_of(fold_arrivals(&[l("1"), bad.clone(), plain.clone()])), "1");
        assert_eq!(rk_of(fold_arrivals(&[l("1"), plain.clone(), l("2")])), "2");
        assert_eq!(rk_of(fold_arrivals(&[plain, bad])), "bad");
    }

    #[test]
    fn link_step_session_stands_reads_the_player_the_park_and_a_non_preview_engine() {
        assert!(session_stands(true, false, false, false));
        assert!(session_stands(false, true, false, false));
        assert!(session_stands(false, false, true, false));
        assert!(!session_stands(false, false, true, true), "a preview is not a session");
        assert!(!session_stands(false, false, false, false));
    }

    fn transient_target(machine: &str) -> TransientPreflight {
        TransientPreflight {
            machine_id: machine.into(),
            origin: plx_plex::plex::Origin::parse("https://127.0.0.1:32443").unwrap(),
            token: "transient-guest-tok".into(),
            pin: None,
        }
    }

    #[test]
    fn parse_keeps_companion_fields_at_defaults() {
        let raw = r#"{"parameters":{"plex":{"server":"abc","ratingKey":"55","action":"play"}}}"#;
        let Parsed::Link(parsed) = parse(raw) else { panic!("expected link") };
        assert_eq!(parsed.offset_ns, None);
        assert_eq!(parsed.play_queue_id, None);
        assert_eq!(parsed.preflight, None);
        assert!(!parsed.dismiss_non_consent_modals);
        assert!(!parsed.from_companion);
    }

    #[test]
    fn for_companion_play_and_step_reject_invalid_transient_shapes() {
        let target = transient_target("m-guest");
        assert!(Link::for_companion_play(None, "7".into(), None, None, Some(target.clone()), true).is_none());
        assert!(Link::for_companion_play(Some("m-other".into()), "7".into(), None, None, Some(target.clone()), true).is_none());
        let mut non_tls = target.clone();
        non_tls.origin = plx_plex::plex::Origin::http("127.0.0.1", 32400);
        assert!(Link::for_companion_play(Some("m-guest".into()), "7".into(), None, None, Some(non_tls.clone()), true).is_none());
        let mut bad_tok = target.clone();
        bad_tok.token = "real-token".into();
        assert!(Link::for_companion_play(Some("m-guest".into()), "7".into(), None, None, Some(bad_tok.clone()), true).is_none());
        let valid = Link::for_companion_play(Some("m-guest".into()), "7".into(), Some(0), Some(99), Some(target.clone()), true).unwrap();
        assert!(valid.from_companion);

        // Step rejects absent/mismatched server, Action::Open, non-TLS, and non-transient token on arrival.
        for bad in [
            Link { server: None, rk: "7".into(), action: Action::Play, offset_ns: None, play_queue_id: None, preflight: Some(target.clone()), dismiss_non_consent_modals: true, from_companion: true, version: None },
            Link { server: Some("other".into()), rk: "7".into(), action: Action::Play, offset_ns: None, play_queue_id: None, preflight: Some(target.clone()), dismiss_non_consent_modals: true, from_companion: true, version: None },
            Link { server: Some("m-guest".into()), rk: "7".into(), action: Action::Open, offset_ns: None, play_queue_id: None, preflight: Some(target.clone()), dismiss_non_consent_modals: true, from_companion: true, version: None },
            Link { server: Some("m-guest".into()), rk: "7".into(), action: Action::Play, offset_ns: None, play_queue_id: None, preflight: Some(non_tls), dismiss_non_consent_modals: true, from_companion: true, version: None },
            Link { server: Some("m-guest".into()), rk: "7".into(), action: Action::Play, offset_ns: None, play_queue_id: None, preflight: Some(bad_tok), dismiss_non_consent_modals: true, from_companion: true, version: None },
        ] {
            let mut dl = DeepLink::default();
            let out = dl.step(LinkEvent::Arrived(Parsed::Link(bad)), &standing(&EMPTY));
            assert!(out.preflight.is_none());
            assert!(out.arm.is_none());
            assert!(!out.leaves_playback, "invalid transient link must never stop active playback");
            assert!(dl.is_idle());
        }
    }

    #[test]
    fn known_permanent_server_bypasses_transient_preflight() {
        let mut dl = DeepLink::default();
        let target = transient_target("abc");
        let link = Link::for_companion_play(Some("abc".into()), "42".into(), Some(0), Some(11), Some(target), true).unwrap();
        let out = dl.step(LinkEvent::Arrived(Parsed::Link(link)), &env(&KNOWN));
        assert!(out.preflight.is_none(), "known machine must bypass caller preflight");
        assert!(matches!(
            out.arm,
            Some(LinkArm { target: ArmTarget::Server(_), ref rk, open: false, offset_ns: Some(0), play_queue_id: Some(11), from_companion: true, version: None }) if rk == "42"
        ));
        assert!(dl.is_idle());
    }

    #[test]
    fn transient_preflight_waits_for_identity_then_leaves_playback_without_rechecking() {
        let mut dl = DeepLink::default();
        let target = transient_target("m-guest");
        let link = Link::for_companion_play(Some("m-guest".into()), "77".into(), Some(0), Some(55), Some(target.clone()), true).unwrap();

        // Starts preflight without stopping active playback.
        let out = dl.step(LinkEvent::Arrived(Parsed::Link(link)), &standing(&EMPTY));
        assert!(!out.leaves_playback);
        let req = out.preflight.expect("preflight requested");
        assert_eq!(req.gen, 1);

        // Stale gen ignored.
        let stale = dl.step(LinkEvent::Preflight { gen: 99, outcome: PreflightOutcome::Verified }, &standing(&EMPTY));
        assert!(!stale.leaves_playback && stale.arm.is_none() && !dl.is_leaving());

        // Matching gen verified -> stops standing playback, preserves preflight_verified across Leaving.
        let verified = dl.step(LinkEvent::Preflight { gen: req.gen, outcome: PreflightOutcome::Verified }, &standing(&EMPTY));
        assert!(verified.leaves_playback && dl.is_leaving());
        assert_eq!(fx_names(&verified.fx), ["exit"]);

        // Session finishes leaving -> returns to Waiting with preflight still verified.
        let left = dl.step(LinkEvent::Frame, &env(&EMPTY));
        assert!(!dl.is_leaving() && !dl.is_idle() && left.preflight.is_none());

        // Next frame arms Transient without a second preflight request.
        let armed = dl.step(LinkEvent::Frame, &env(&EMPTY));
        assert!(armed.preflight.is_none());
        assert_eq!(
            armed.arm,
            Some(LinkArm {
                target: ArmTarget::Transient(target),
                rk: "77".into(),
                open: false,
                offset_ns: Some(0),
                play_queue_id: Some(55),
                from_companion: true,
                version: None,
            })
        );
        assert!(dl.is_idle());
    }

    #[test]
    fn failed_preflight_drops_without_stopping_playback() {
        let mut dl = DeepLink::default();
        let target = transient_target("m-guest");
        let link = Link::for_companion_play(Some("m-guest".into()), "77".into(), None, None, Some(target), false).unwrap();
        let out = dl.step(LinkEvent::Arrived(Parsed::Link(link)), &standing(&EMPTY));
        let gen = out.preflight.unwrap().gen;
        let failed = dl.step(LinkEvent::Preflight { gen, outcome: PreflightOutcome::Failed("mismatch".into()) }, &standing(&EMPTY));
        assert!(!failed.leaves_playback && failed.arm.is_none() && dl.is_idle());
        assert_eq!(fx_names(&failed.fx), ["log:deeplink: not opened (transient server /identity failed: mismatch)"]);
    }

    #[test]
    fn failed_preflight_falls_back_to_permanent_server_when_learned_in_flight() {
        let mut dl = DeepLink::default();
        let target = transient_target("abc");
        let link = Link::for_companion_play(Some("abc".into()), "77".into(), Some(0), None, Some(target), true).unwrap();

        // Initially unknown in roster -> starts off-frame TLS preflight.
        let out = dl.step(LinkEvent::Arrived(Parsed::Link(link)), &env(&EMPTY));
        let gen = out.preflight.expect("preflight started").gen;

        // While TLS preflight is in flight, "abc" is learned in permanent roster; preflight then fails.
        let armed = dl.step(
            LinkEvent::Preflight { gen, outcome: PreflightOutcome::Failed("refused".into()) },
            &env(&KNOWN),
        );
        assert!(
            matches!(armed.arm, Some(LinkArm { target: ArmTarget::Server(_), ref rk, .. }) if rk == "77"),
            "permanent roster fallback must resolve instead of dropping on preflight failure"
        );
        assert!(dl.is_idle());
    }

    #[test]
    fn crossing_login_or_other_resets_preflight_and_ignores_stale_gen() {
        let mut dl = DeepLink::default();
        let target = transient_target("m-guest");
        let link = Link::for_companion_play(Some("m-guest".into()), "77".into(), None, None, Some(target), false).unwrap();
        let out = dl.step(LinkEvent::Arrived(Parsed::Link(link)), &env(&EMPTY));
        let gen1 = out.preflight.unwrap().gen;

        let mut login = env(&EMPTY);
        login.root = Root::Login;
        let _ = dl.step(LinkEvent::Frame, &login);

        // Stale gen1 arriving on Home after crossing Login must be ignored, and a fresh gen2 requested.
        let out = dl.step(LinkEvent::Preflight { gen: gen1, outcome: PreflightOutcome::Verified }, &env(&EMPTY));
        assert!(out.arm.is_none());
        let gen2 = out.preflight.expect("fresh preflight after Login reset").gen;
        assert_ne!(gen1, gen2);

        let armed = dl.step(LinkEvent::Preflight { gen: gen2, outcome: PreflightOutcome::Verified }, &env(&EMPTY));
        assert!(matches!(armed.arm, Some(LinkArm { target: ArmTarget::Transient(_), .. })));
    }

    #[test]
    fn arrival_while_leaving_keeps_pending_state_and_clears_preflight_verified() {
        let mut dl = DeepLink::default();
        let target1 = transient_target("m-guest-1");
        let link1 = Link::for_companion_play(Some("m-guest-1".into()), "10".into(), None, None, Some(target1), false).unwrap();
        let g1 = dl.step(LinkEvent::Arrived(Parsed::Link(link1)), &standing(&EMPTY)).preflight.unwrap().gen;
        let exit_out = dl.step(LinkEvent::Preflight { gen: g1, outcome: PreflightOutcome::Verified }, &standing(&EMPTY));
        assert!(exit_out.leaves_playback && dl.is_leaving());

        // Supersede with link2 while leaving.
        let target2 = transient_target("m-guest-2");
        let link2 = Link::for_companion_play(Some("m-guest-2".into()), "20".into(), None, None, Some(target2), false).unwrap();
        let sup = dl.step(LinkEvent::Arrived(Parsed::Link(link2)), &standing(&EMPTY));
        assert!(!sup.leaves_playback && dl.is_leaving() && dl.leaving_rk() == Some("20"));

        // Leaving finishes -> Waiting with preflight_verified == false -> requests fresh preflight for link2.
        let _ = dl.step(LinkEvent::Frame, &env(&EMPTY));
        let req2 = dl.step(LinkEvent::Frame, &env(&EMPTY)).preflight.expect("link2 must run its own preflight");
        assert_eq!(req2.target.machine_id, "m-guest-2");
    }

    #[test]
    fn companion_link_drops_when_remote_control_off_at_home_or_after_leaving_while_launcher_link_proceeds() {
        // 1. Companion link arriving during Login waits; once Home is reached with remote_control_on == false, it drops cleanly.
        let mut dl = DeepLink::default();
        let comp = Link::for_companion_play(Some("abc".into()), "7".into(), Some(0), None, None, true).unwrap();
        let mut login = env(&KNOWN);
        login.root = Root::Login;
        let out = dl.step(LinkEvent::Arrived(Parsed::Link(comp.clone())), &login);
        assert!(out.arm.is_none() && !dl.is_idle());

        let mut home_off = standing(&KNOWN);
        home_off.remote_control_on = false;
        let dropped = dl.step(LinkEvent::Frame, &home_off);
        assert!(!dropped.leaves_playback && dropped.arm.is_none() && dl.is_idle());
        assert_eq!(fx_names(&dropped.fx), ["log:deeplink: dropped (remote control is off)"]);

        // 2. Companion link that triggered Leaving, then remote control turns Off before Leaving settles -> drops without arming.
        let mut dl_leaving = DeepLink::leaving_for_test(comp, 1_000 + LEAVE_WAIT_MS);
        let mut settled_off = env(&KNOWN);
        settled_off.remote_control_on = false;
        let dropped_after_leave = dl_leaving.step(LinkEvent::Frame, &settled_off);
        assert!(dropped_after_leave.arm.is_none() && dl_leaving.is_idle());
        assert_eq!(fx_names(&dropped_after_leave.fx), ["log:deeplink: dropped (remote control is off)"]);

        // 3. Ordinary webOS launcher link ignores remote_control_on == false and arms normally.
        let mut dl_launcher = DeepLink::default();
        let mut launcher_off = env(&KNOWN);
        launcher_off.remote_control_on = false;
        let armed = dl_launcher.step(
            LinkEvent::Arrived(Parsed::Link(Link::simple(Some("abc".into()), "8".into(), Action::Open))),
            &launcher_off,
        );
        assert!(matches!(armed.arm, Some(LinkArm { target: ArmTarget::Server(_), ref rk, from_companion: false, .. }) if rk == "8"));
    }

    #[test]
    fn dismiss_non_consent_modals_dismisses_modals_but_never_consent() {
        let modal_id = plx_machine::machine::EntryId(42);
        let link = Link::for_companion_play(Some("abc".into()), "7".into(), None, None, None, true).unwrap();

        // Consent up: must not dismiss anything.
        let mut dl = DeepLink::default();
        let mut e = env(&KNOWN);
        e.surface_up = true;
        e.consent_up = true;
        e.dismissible_surfaces = vec![modal_id];
        let out = dl.step(LinkEvent::Arrived(Parsed::Link(link.clone())), &e);
        assert!(out.arm.is_none());
        assert!(!fx_names(&out.fx).iter().any(|s| s.starts_with("dismiss:")));

        // Non-consent modal up: emits NavOp::Dismiss for each dismissible surface.
        e.consent_up = false;
        let out = dl.step(LinkEvent::Frame, &e);
        assert!(out.arm.is_none());
        assert_eq!(fx_names(&out.fx), [format!("dismiss:{modal_id:?}")]);

        // Surface dismissed: lands!
        e.surface_up = false;
        e.dismissible_surfaces.clear();
        let out = dl.step(LinkEvent::Frame, &e);
        assert!(matches!(out.arm, Some(LinkArm { target: ArmTarget::Server(_), ref rk, .. }) if rk == "7"));
    }

    #[test]
    fn for_companion_open_validates_and_arms_open_with_modal_dismiss() {
        assert!(Link::for_companion_open(Some("abc".into()), String::new()).is_none());
        assert!(Link::for_companion_open(Some(String::new()), "7".into()).is_none());

        let link_no_srv = Link::for_companion_open(None, "7".into()).unwrap();
        assert_eq!(link_no_srv.action, Action::Open);
        assert!(link_no_srv.dismiss_non_consent_modals);
        assert!(link_no_srv.from_companion);
        assert_eq!(link_no_srv.offset_ns, None);
        assert_eq!(link_no_srv.play_queue_id, None);
        assert_eq!(link_no_srv.preflight, None);

        let link = Link::for_companion_open(Some("abc".into()), "42".into()).unwrap();
        let mut dl = DeepLink::default();
        let modal_id = plx_machine::machine::EntryId(9);
        let mut e = env(&KNOWN);
        e.surface_up = true;
        e.dismissible_surfaces = vec![modal_id];

        let out = dl.step(LinkEvent::Arrived(Parsed::Link(link)), &e);
        assert!(out.arm.is_none());
        assert_eq!(
            fx_names(&out.fx),
            ["log:deeplink: Open rk=42 server=named".into(), format!("dismiss:{modal_id:?}")],
        );

        e.surface_up = false;
        e.dismissible_surfaces.clear();
        let landed = dl.step(LinkEvent::Frame, &e);
        assert!(matches!(
            landed.arm,
            Some(LinkArm { target: ArmTarget::Server(_), ref rk, open: true, from_companion: true, .. }) if rk == "42"
        ));
        assert!(dl.is_idle());
    }

    #[test]
    fn cancel_companion_clears_companion_waiting_and_leaving_but_keeps_launcher_links() {
        // Companion Waiting -> cancelled to Idle.
        let comp = Link::for_companion_open(Some("abc".into()), "11".into()).unwrap();
        let mut dl_wait = DeepLink::waiting_for_test(comp.clone(), None, false);
        assert!(!dl_wait.is_idle());
        dl_wait.cancel_companion();
        assert!(dl_wait.is_idle());

        // Companion Leaving -> cancelled to Idle.
        let mut dl_leave = DeepLink::leaving_for_test(comp, 1_000 + LEAVE_WAIT_MS);
        assert!(dl_leave.is_leaving());
        dl_leave.cancel_companion();
        assert!(dl_leave.is_idle());

        // Launcher Waiting and Leaving -> untouched.
        let launcher = Link::simple(Some("abc".into()), "22".into(), Action::Play);
        let mut dl_l_wait = DeepLink::waiting_for_test(launcher.clone(), None, false);
        dl_l_wait.cancel_companion();
        assert!(!dl_l_wait.is_idle());

        let mut dl_l_leave = DeepLink::leaving_for_test(launcher, 1_000 + LEAVE_WAIT_MS);
        dl_l_leave.cancel_companion();
        assert!(dl_l_leave.is_leaving());
        assert_eq!(dl_l_leave.leaving_rk(), Some("22"));

        // Idle -> no-op.
        let mut dl_idle = DeepLink::default();
        dl_idle.cancel_companion();
        assert!(dl_idle.is_idle());
    }

    #[test]
    fn perform_with_driver_gates_play_links_and_allows_open_links() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("deeplink-door");
        plx_plex::plex::reset_servers_for_test();
        let sid = plx_plex::plex::register_for_test("dl-perm", "127.0.0.1", 1, "t", "cid-dl");

        #[derive(Default)]
        struct Probe {
            outcome: Option<crate::app::ExtensionGateOutcome>,
            calls: usize,
        }
        struct Ext(std::sync::Arc<std::sync::Mutex<Probe>>);
        impl crate::app::ProductExtension for Ext {
            fn on_boot(&mut self, _: &plx_os::tv::Services) {}
            fn tick(&mut self, _: u32, _: &mut Vec<plx_screens::registry::ExtensionAction>) {}
            fn admit_play(&mut self, _: bool, _: u32) -> crate::app::ExtensionGateOutcome {
                let mut p = self.0.lock().unwrap();
                p.calls += 1;
                p.outcome.unwrap_or(crate::app::ExtensionGateOutcome::Allow)
            }
            fn allow_preview(&self) -> bool { true }
            fn menu_row(&self) -> Option<plx_screens::registry::ExtensionMenuRow> { None }
            fn mount_screen(&mut self, _: u32, _: plx_machine::machine::EntryId) -> Option<Box<dyn crate::app::ExtensionScreen>> { None }
            fn before_wipe(&mut self) {}
        }

        let mut harness = crate::app::runtime_owners::Harness::new(|| 0);
        let mut rig = harness.bridge();
        let mut d = plx_ui::dispatch::Dispatcher::<AppHost>::new();
        super::super::bridge::nav_root(&mut d, AppArg::Home);
        super::super::bridge::frame(&mut d, &mut rig, plx_machine::machine::Tick::default(), vec![]);

        let probe = std::sync::Arc::new(std::sync::Mutex::new(Probe {
            outcome: Some(crate::app::ExtensionGateOutcome::BlockOpenScreen(1)),
            calls: 0,
        }));
        let mut ext = Ext(std::sync::Arc::clone(&probe));
        let mut pending_play = None;
        let mut await_slot = None;

        // Play link with Transient server when blocked: does NOT register ephemeral slot or arm MenuPlayAwait.
        let tls = plx_plex::plex::Origin::parse("https://127.0.0.1:32443").unwrap();
        let play_out = LinkOut {
            arm: Some(LinkArm {
                target: ArmTarget::Transient(TransientPreflight {
                    machine_id: "dl-transient".into(),
                    origin: tls,
                    token: "transient-tok".into(),
                    pin: None,
                }),
                rk: "55".into(),
                open: false,
                offset_ns: Some(12_000),
                play_queue_id: Some(777),
                from_companion: true,
                version: None,
            }),
            ..Default::default()
        };
        {
            let _gate = crate::app::run::ExtensionGateGuard::enter(&mut ext, &mut pending_play);
            perform_with_driver(play_out, &mut d, &mut await_slot, None, 10);
        }
        assert_eq!(probe.lock().unwrap().calls, 1);
        assert!(await_slot.is_none(), "blocked deeplink play must not arm MenuPlayAwait");
        assert!(plx_plex::plex::id_of_machine("dl-transient").is_none(), "must not register ephemeral server on block");
        assert!(matches!(
            pending_play,
            Some(crate::app::PendingExtensionPlay::ShowSeasonHero {
                ref expect,
                offset_ns: Some(12_000),
                play_queue_id: Some(777),
                is_companion: true,
                ..
            }) if expect == "55"
        ));
        assert!(d.has_pending_navigation());
        super::super::bridge::frame(&mut d, &mut rig, plx_machine::machine::Tick { ms: 16, dt_us: 16_000 }, vec![]);
        assert!(matches!(d.top_arg(), Some(AppArg::Extension(1))));

        // DeferForConsent also blocks play link without arming MenuPlayAwait.
        probe.lock().unwrap().outcome = Some(crate::app::ExtensionGateOutcome::DeferForConsent);
        pending_play = None;
        let defer_out = LinkOut {
            arm: Some(LinkArm {
                target: ArmTarget::Server(sid),
                rk: "56".into(),
                open: false,
                offset_ns: None,
                play_queue_id: None,
                from_companion: false,
                version: None,
            }),
            ..Default::default()
        };
        {
            let _gate = crate::app::run::ExtensionGateGuard::enter(&mut ext, &mut pending_play);
            perform_with_driver(defer_out, &mut d, &mut await_slot, None, 11);
        }
        assert!(await_slot.is_none());
        assert!(matches!(
            pending_play,
            Some(crate::app::PendingExtensionPlay::ShowSeasonHero { sid: s, ref expect, .. }) if s == sid && expect == "56"
        ));

        // Open link (open: true) bypasses the playback gate even under BlockOpenScreen.
        probe.lock().unwrap().outcome = Some(crate::app::ExtensionGateOutcome::BlockOpenScreen(1));
        pending_play = None;
        let calls_before = probe.lock().unwrap().calls;
        let open_out = LinkOut {
            arm: Some(LinkArm {
                target: ArmTarget::Server(sid),
                rk: "57".into(),
                open: true,
                offset_ns: None,
                play_queue_id: None,
                from_companion: false,
                version: None,
            }),
            ..Default::default()
        };
        {
            let _gate = crate::app::run::ExtensionGateGuard::enter(&mut ext, &mut pending_play);
            perform_with_driver(open_out, &mut d, &mut await_slot, None, 12);
        }
        assert_eq!(probe.lock().unwrap().calls, calls_before);
        assert!(await_slot.is_some(), "open=true deeplink must still arm MenuPlayAwait");
        assert!(pending_play.is_none());
        plx_plex::plex::reset_servers_for_test();
    }
}
