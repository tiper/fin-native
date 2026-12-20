//! Which sound output the television is playing through (`tv_speaker`, `bt_soundbar`, ...), as
//! everything outside the port sees it. The bus call itself is the port's (`webos::sound_output`);
//! this is the vocabulary it answers in, the parse, and the one door callers go through.
//!
//! **Blocking.** One platform round trip, so [`output`] must run on a worker, never on the frame
//! thread; it asserts that itself (`plx_base::task::assert_may_block`). The playback engine reads
//! it from the Load thread, once per PCM Load, only on a stack whose lead follows the output
//! (`liblxa`, `audiosink_new`; see `plx_play_feed::pcm_lead::pcm_lead_plan`); other stacks never ask.
//!
//! **Not a bounded wait.** The call has a 300 ms budget; the bus registration before it and the
//! unregistration after it do not (`webos::ls2`), so a wedged luna hub delays the caller by as long
//! as the hub takes, not by 300 ms.

/// What the platform's settings service said. [`parse_output`] owns the reading of it.
pub enum Reply { NoPlatform, Unavailable, Reply(String) }

/// The active sound output's name as the firmware spells it, or `None` when there is no platform,
/// the call failed, or the answer was not one. Blocks.
pub fn output() -> Option<String> {
    let _block = plx_base::task::assert_may_block(const { &plx_base::task::BlockingLabel::new("LS2 sound output") });
    let started = std::time::Instant::now();
    match (super::services().identity.sound_output)() {
        Reply::NoPlatform => None,
        Reply::Unavailable => {
            plx_base::eventlog::log(&format!("sound: output unavailable after {}ms", started.elapsed().as_millis()));
            None
        }
        Reply::Reply(raw) => {
            let name = parse_output(&raw);
            plx_base::eventlog::log(&format!(
                "sound: output {} read in {}ms",
                name.as_deref().unwrap_or("unreadable"),
                started.elapsed().as_millis()
            ));
            name
        }
    }
}

/// `getSystemSettings {"category":"sound","keys":["soundOutput"]}`'s reply, reduced to the output's
/// name. PURE.
pub fn parse_output(raw: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    if v["returnValue"].as_bool() != Some(true) {
        return None;
    }
    valid_output_name(v["settings"]["soundOutput"].as_str()?)
}

/// `com.webos.service.audio/getSoundOutput`'s reply, reduced to the active output's name. PURE.
pub fn parse_active_output(raw: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    if v["returnValue"].as_bool() != Some(true) {
        return None;
    }
    valid_output_name(v["soundOutput"].as_str()?)
}

/// Whether an LS2 reply JSON explicitly answered `"returnValue": false`. PURE.
pub fn reply_refused(raw: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|v| v["returnValue"].as_bool())
        == Some(false)
}

fn valid_output_name(name: &str) -> Option<String> {
    let spelled_like_one = (1..=32).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    spelled_like_one.then(|| name.to_string())
}

/// Whether `name` is an HDMI ARC / eARC sound output (including LG active-output variants such as
/// `external_arc_bno`, `external_arc_sound_alive`, `external_arc_sound_mode_sync`).
/// Simultaneous speaker outputs like `tv_speaker_optical_arc` are excluded. PURE.
pub fn arc_output(name: &str) -> bool {
    name == "external_arc" || name.starts_with("external_arc_")
}

/// Whether `name` is a dedicated external digital receiver output (ARC/eARC or optical).
/// Never matches TV speaker or simultaneous speaker+optical/ARC outputs (`tv_speaker_optical_arc`). PURE.
pub fn receiver_output(name: &str) -> bool {
    arc_output(name) || name == "external_optical"
}

/// Which receiver passthrough tier this television platform offers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReceiverOffer {
    /// Receiver passthrough is not offered on this platform/firmware; Settings hides the row.
    #[default]
    None,
    /// DTS 5.1 core passthrough over ARC/optical (webOS 5 & 6 `liblxa` ARM).
    DtsCore,
}

impl ReceiverOffer {
    pub const fn is_offered(self) -> bool {
        !matches!(self, Self::None)
    }

    pub const fn supports_dts_core(self) -> bool {
        matches!(self, Self::DtsCore)
    }
}

/// Pure offer decision from probed audio stack, firmware major, and target architecture.
/// DTS 5.1 core passthrough is offered on webOS 5 and 6 `liblxa` ARM sets.
pub const fn offer(stack: crate::devcaps::AudioStack, major: u32, arm: bool) -> ReceiverOffer {
    if arm && matches!(stack, crate::devcaps::AudioStack::Liblxa) && matches!(major, 5 | 6) {
        ReceiverOffer::DtsCore
    } else {
        ReceiverOffer::None
    }
}

/// The offer for this television, computed once by the Bridge after device/capability probing.
/// Debug builds honour the `receiveroffer` devtrigger (`core` / `none`) for host/W19H testing.
pub fn current_offer() -> ReceiverOffer {
    #[cfg(feature = "devtriggers")]
    if let Some(raw) = plx_base::devtrig::read("receiveroffer") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "core" | "dtscore" | "dts_core" => return ReceiverOffer::DtsCore,
            "none" | "off" => return ReceiverOffer::None,
            _ => {}
        }
    }
    offer(
        crate::devcaps::audio_stack(),
        crate::tv::device::info().major,
        cfg!(target_arch = "arm"),
    )
}

/// Result of starting the active sound-output subscription (`start_watch`).
/// Fails closed: anything other than `Active(name)` refuses passthrough admission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchStart {
    /// Subscription confirmed active with this initial output name.
    Active(String),
    /// The bus or service explicitly refused the subscription.
    Refused,
    /// The watcher stopped or lost its bus connection before delivering an active output.
    Disconnected,
    /// No watcher on this platform/firmware, or the initial reply timed out.
    Unavailable,
}

/// Result of polling a running sound-output subscription (`poll_watch`).
/// Fails closed: `Refused` and `Disconnected` are distinct from `Unchanged`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchStatus {
    /// The active sound output changed to this name.
    Active(String),
    /// Subscription is still live and the active output has not changed.
    Unchanged,
    /// The service refused or sent an invalid/error notification on the subscription.
    Refused,
    /// No active subscription or the subscription worker terminated.
    Disconnected,
}

static NEXT_WATCH_TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Mint a unique non-zero token identifying one sound-output watch lifecycle.
pub fn next_watch_token() -> u64 {
    loop {
        let token = NEXT_WATCH_TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if token != 0 {
            return token;
        }
    }
}

/// Start watching the television's active sound output under `token` and wait (bounded, 300 ms)
/// for the initial confirmed output name. Blocks; must run on a worker thread (e.g. the resolve
/// worker). If `stop_watch(token)` or a newer `start_watch` supersedes `token` while waiting,
/// the started subscription is dropped immediately and `WatchStart::Unavailable` is returned.
pub fn start_watch(token: u64) -> WatchStart {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(mock) = watch_test_support::try_start(token) {
        return mock;
    }
    let _block = plx_base::task::assert_may_block(
        const { &plx_base::task::BlockingLabel::new("LS2 sound output watch") },
    );
    (super::services().legacy_webos_media.start_sound_output_watch)(token)
}

/// Stop the active (or in-flight starting) sound-output subscription ONLY if it belongs to
/// `token`. Non-blocking; safe to call from the main thread; never affects a newer token's watch.
pub fn stop_watch(token: u64) {
    #[cfg(any(test, feature = "test-support"))]
    if watch_test_support::try_stop(token) {
        return;
    }
    (super::services().legacy_webos_media.stop_sound_output_watch)(token)
}

/// Non-blocking poll of the running sound-output subscription.
pub fn poll_watch() -> WatchStatus {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(mock) = watch_test_support::try_poll() {
        return mock;
    }
    (super::services().legacy_webos_media.poll_sound_output)()
}

#[cfg(any(test, feature = "test-support"))]
pub use watch_test_support::{PollMock, StartMock, WatchSpyGuard};

#[cfg(any(test, feature = "test-support"))]
mod watch_test_support {
    use super::{WatchStart, WatchStatus};
    use std::sync::Mutex;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum StartMock {
        Active(&'static str),
        Refused,
        Disconnected,
        Unavailable,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum PollMock {
        Active(&'static str),
        Unchanged,
        Refused,
        Disconnected,
    }

    struct SpyState {
        start: StartMock,
        poll: PollMock,
        high_water: u64,
        active_token: Option<u64>,
        starts: u32,
        stops: u32,
        stale_stops: u32,
    }

    static SPY: Mutex<Option<SpyState>> = Mutex::new(None);

    pub struct WatchSpyGuard {
        _private: (),
    }

    impl WatchSpyGuard {
        /// Intercept [`super::start_watch`], [`super::stop_watch`], and [`super::poll_watch`]
        /// until this guard drops. Enforces the same single-mutex token ownership as the webOS
        /// backend (`sound_watch`). Callers must hold `plx_base::testlock::serial()`.
        pub fn install(start: StartMock, poll: PollMock) -> Self {
            *SPY.lock().unwrap_or_else(|e| e.into_inner()) = Some(SpyState {
                start,
                poll,
                high_water: 0,
                active_token: None,
                starts: 0,
                stops: 0,
                stale_stops: 0,
            });
            Self { _private: () }
        }

        pub fn set_poll(&self, poll: PollMock) {
            if let Some(s) = SPY.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                s.poll = poll;
            }
        }

        pub fn counts(&self) -> (u32, u32) {
            SPY.lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map_or((0, 0), |s| (s.starts, s.stops))
        }

        pub fn active_token(&self) -> Option<u64> {
            SPY.lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .and_then(|s| s.active_token)
        }

        pub fn stale_stops(&self) -> u32 {
            SPY.lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map_or(0, |s| s.stale_stops)
        }
    }

    impl Drop for WatchSpyGuard {
        fn drop(&mut self) {
            *SPY.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }

    pub(super) fn try_start(token: u64) -> Option<WatchStart> {
        let mut g = SPY.lock().unwrap_or_else(|e| e.into_inner());
        let s = g.as_mut()?;
        if token == 0 || token <= s.high_water {
            return Some(WatchStart::Unavailable);
        }
        s.starts += 1;
        s.high_water = token;
        let reply = match s.start {
            StartMock::Active(o) => {
                s.active_token = Some(token);
                WatchStart::Active(o.to_string())
            }
            StartMock::Refused => {
                s.active_token = None;
                WatchStart::Refused
            }
            StartMock::Disconnected => {
                s.active_token = None;
                WatchStart::Disconnected
            }
            StartMock::Unavailable => {
                s.active_token = None;
                WatchStart::Unavailable
            }
        };
        Some(reply)
    }

    pub(super) fn try_stop(token: u64) -> bool {
        let mut g = SPY.lock().unwrap_or_else(|e| e.into_inner());
        let Some(s) = g.as_mut() else { return false };
        if token == 0 {
            s.stale_stops += 1;
            return true;
        }
        let pre_cancel = token > s.high_water;
        if pre_cancel {
            s.high_water = token;
        }
        let matched_active = s.active_token == Some(token);
        if matched_active {
            s.active_token = None;
        }
        if matched_active || pre_cancel {
            s.stops += 1;
        } else {
            s.stale_stops += 1;
        }
        true
    }

    pub(super) fn try_poll() -> Option<WatchStatus> {
        let g = SPY.lock().unwrap_or_else(|e| e.into_inner());
        let s = g.as_ref()?;
        Some(match s.poll {
            PollMock::Active(o) => WatchStatus::Active(o.to_string()),
            PollMock::Unchanged => WatchStatus::Unchanged,
            PollMock::Refused => WatchStatus::Refused,
            PollMock::Disconnected => WatchStatus::Disconnected,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devcaps::AudioStack;

    #[test]
    fn the_verified_replies_name_their_output() {
        let speaker = r#"{"category":"sound","method":"getSystemSettings","settings":{"soundOutput":"tv_speaker"},"returnValue":true}"#;
        let headphones = r#"{"category":"sound","method":"getSystemSettings","settings":{"soundOutput":"bt_soundbar"},"returnValue":true}"#;
        assert_eq!(parse_output(speaker).as_deref(), Some("tv_speaker"));
        assert_eq!(parse_output(headphones).as_deref(), Some("bt_soundbar"));
    }

    #[test]
    fn active_output_reply_parses_top_level_sound_output() {
        let arc = r#"{"returnValue":true,"soundOutput":"external_arc"}"#;
        let arc_last = r#"{"returnValue":true,"soundOutput":"external_arc_bno","lastSoundOutput":"tv_speaker"}"#;
        let refused = r#"{"returnValue":false,"errorText":"denied"}"#;
        let settings_shape = r#"{"settings":{"soundOutput":"external_arc"},"returnValue":true}"#;
        assert_eq!(parse_active_output(arc).as_deref(), Some("external_arc"));
        assert_eq!(parse_active_output(arc_last).as_deref(), Some("external_arc_bno"));
        assert_eq!(parse_active_output(refused), None);
        assert_eq!(parse_active_output(settings_shape), None);
        assert!(reply_refused(refused));
        assert!(!reply_refused(arc));
        assert!(!reply_refused("not json"));
    }

    #[test]
    fn receiver_and_arc_predicates_match_firmware_vocabulary() {
        for name in ["external_arc", "external_arc_bno", "external_arc_sound_alive", "external_arc_sound_mode_sync"] {
            assert!(arc_output(name), "{name} should be arc");
            assert!(receiver_output(name), "{name} should be receiver");
        }
        assert!(!arc_output("external_optical"));
        assert!(receiver_output("external_optical"));
        for non_receiver in [
            "tv_speaker",
            "tv_speaker_optical_arc",
            "tv_speaker_bluetooth",
            "external_arcade",
            "bt_soundbar",
            "lineout",
            "headphone",
            "",
        ] {
            assert!(!arc_output(non_receiver), "{non_receiver} must not be arc");
            assert!(!receiver_output(non_receiver), "{non_receiver} must not be receiver");
        }
    }

    #[test]
    fn offer_only_enables_dts_core_on_webos_5_and_6_liblxa_arm() {
        assert_eq!(offer(AudioStack::Liblxa, 5, true), ReceiverOffer::DtsCore);
        assert_eq!(offer(AudioStack::Liblxa, 6, true), ReceiverOffer::DtsCore);
        assert_eq!(offer(AudioStack::Liblxa, 4, true), ReceiverOffer::None);
        assert_eq!(offer(AudioStack::Liblxa, 7, true), ReceiverOffer::None);
        assert_eq!(offer(AudioStack::Liblxa, 8, true), ReceiverOffer::None);
        assert_eq!(offer(AudioStack::Liblxa, 5, false), ReceiverOffer::None);
        assert_eq!(offer(AudioStack::Liblxa, 6, false), ReceiverOffer::None);
        assert_eq!(offer(AudioStack::LgAudioSink, 6, true), ReceiverOffer::None);
        assert_eq!(offer(AudioStack::AudioSinkNew, 5, true), ReceiverOffer::None);
        assert_eq!(offer(AudioStack::Unknown, 6, true), ReceiverOffer::None);
    }

    #[test]
    fn a_reply_that_is_not_an_answer_names_nothing() {
        for (why, raw) in [
            ("no key", r#"{"category":"sound","settings":{},"returnValue":true}"#),
            ("no settings", r#"{"returnValue":true}"#),
            ("refused", r#"{"returnValue":false,"errorText":"denied"}"#),
            ("refused with a value", r#"{"settings":{"soundOutput":"tv_speaker"},"returnValue":false}"#),
            ("no returnValue", r#"{"settings":{"soundOutput":"tv_speaker"}}"#),
            ("not a string", r#"{"settings":{"soundOutput":3},"returnValue":true}"#),
            ("empty", r#"{"settings":{"soundOutput":""},"returnValue":true}"#),
            ("garbage", "not json at all"),
            ("empty body", ""),
            ("an array", "[1,2]"),
        ] {
            assert_eq!(parse_output(raw), None, "{why}");
        }
    }

    #[test]
    fn a_name_that_could_not_be_an_output_is_refused() {
        let wrap = |name: &str| format!(r#"{{"settings":{{"soundOutput":"{name}"}},"returnValue":true}}"#);
        assert_eq!(parse_output(&wrap("external_arc")).as_deref(), Some("external_arc"));
        assert_eq!(parse_output(&wrap("tv speaker")), None, "a space");
        assert_eq!(parse_output(&wrap("TV_Speaker")), None, "upper case is not how the firmware spells one");
        assert_eq!(parse_output(&wrap(&"a".repeat(33))), None, "longer than any output name");
        assert_eq!(parse_output(&wrap(&"a".repeat(32))).as_deref(), Some(&*"a".repeat(32)));
    }

    #[test]
    fn off_device_no_bus_is_touched() {
        assert_eq!(output(), None);
        assert_eq!(start_watch(1), WatchStart::Unavailable);
        assert_eq!(poll_watch(), WatchStatus::Disconnected);
        stop_watch(1);
    }
}
