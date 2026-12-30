//! The per-profile choices for instant D-pad seeking and the playback engine.
use serde::{Deserialize, Serialize};

/// Whether Left/Right on a hidden transport jumps at once instead of first revealing the scrubber —
/// one per profile, like [`super::DeckPress`]. Absence is `Off`, the reveal-first behaviour every
/// build before the preference had.
#[derive(Serialize, Deserialize, Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstantDpadSeeking {
    #[default]
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "on")]
    On,
}

impl InstantDpadSeeking {
    /// Every option, the order the picker lists them in.
    pub const LADDER: [InstantDpadSeeking; 2] = [InstantDpadSeeking::Off, InstantDpadSeeking::On];

    /// An in-memory index back to an option — out of range is the default, for the reason
    /// [`super::SubtitleTone::from_index`] gives: the ladder can grow or shrink.
    pub fn from_index(i: u8) -> InstantDpadSeeking {
        Self::LADDER.get(i as usize).copied().unwrap_or_default()
    }

    pub fn index(self) -> u8 {
        Self::LADDER.iter().position(|&m| m == self).unwrap_or(0) as u8
    }

    /// `skip_serializing_if` needs a function, not just `PartialEq` with `Default::default()`.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Which engine plays the viewer's direct-play videos — one per profile. `Off` (the default, and what
/// absence means) is the Feed engine every build before the preference had. `On` is the viewer's own
/// opt-in to the URI engine, the television's media pipeline fetching the file itself: the opt-in IS
/// the qualification of a URI source for this viewer (the application's `ProductQualifier`), so
/// nobody who has not turned it on is ever routed to URI. A URI failure still takes the one handoff
/// to Feed.
#[derive(Serialize, Deserialize, Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum UriEngine {
    #[default]
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "on")]
    On,
}

impl UriEngine {
    /// Every option, the order the picker lists them in.
    pub const LADDER: [UriEngine; 2] = [UriEngine::Off, UriEngine::On];

    /// An in-memory index back to an option; out of range is the default, as [`InstantDpadSeeking::from_index`].
    pub fn from_index(i: u8) -> UriEngine {
        Self::LADDER.get(i as usize).copied().unwrap_or_default()
    }

    pub fn index(self) -> u8 {
        Self::LADDER.iter().position(|&m| m == self).unwrap_or(0) as u8
    }

    /// `skip_serializing_if` needs a function, not just `PartialEq` with `Default::default()`.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Whether Dolby Vision is declared when the TV reports support, or never — one per profile, like
/// [`InstantDpadSeeking`]. `Off` sends no Dolby Vision node, so a stream with a cross-compatible
/// base layer (Profile 8.1) plays that layer, and one without (Profile 5) is refused direct play
/// and asked of the server, which may refuse it too (code 2000, `docs/pms-api.md`). Absence is
/// `Auto`, which trusts the firmware capability probe (`tv.config.supportDolbyHDRContents`).
#[derive(Serialize, Deserialize, Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum DolbyVisionMode {
    #[serde(rename = "p81")]
    ConvertP7,
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "off")]
    Off,
}

impl DolbyVisionMode {
    pub const DEFAULT: Self = Self::Auto;
    /// Every option, the order the picker lists them in.
    pub const LADDER: [DolbyVisionMode; 3] = [Self::Auto, Self::Off, Self::ConvertP7];

    pub fn from_index(i: u8) -> DolbyVisionMode {
        Self::LADDER.get(i as usize).copied().unwrap_or_default()
    }

    pub fn index(self) -> u8 {
        Self::LADDER.iter().position(|&m| m == self).unwrap_or(0) as u8
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The capability a route's presentation is planned from: `Auto` is the set's own answer, `Off`
    /// is `Unsupported` whatever the set reports. Applied where a route is planned
    /// (`route::frozen_dv_decision`), to the presentation only: never to the probe itself and never
    /// to the capability a playing route's `DvDecision` stores, so Diagnostics and the `dv:` log
    /// lines still show what the television said.
    pub fn gate(self, probed: plx_os::devcaps::dv::DvCapability) -> plx_os::devcaps::dv::DvCapability {
        match self {
            DolbyVisionMode::Auto | DolbyVisionMode::ConvertP7 => probed,
            DolbyVisionMode::Off => plx_os::devcaps::dv::DvCapability::Unsupported,
        }
    }
}

/// Whether Plex Companion remote-control listeners and remote playback commands are enabled
/// for this profile (Settings > Playback > Remote control). Default: On.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RemoteControl {
    #[default]
    #[serde(rename = "on")]
    On,
    #[serde(rename = "off")]
    Off,
}

impl RemoteControl {
    /// Picker option order.
    pub const LADDER: [RemoteControl; 2] = [RemoteControl::On, RemoteControl::Off];

    pub fn is_default(&self) -> bool {
        *self == Self::On
    }

    pub fn is_on(self) -> bool {
        self == Self::On
    }

    pub fn from_index(i: u8) -> RemoteControl {
        match i {
            1 => RemoteControl::Off,
            _ => RemoteControl::On,
        }
    }

    pub fn index(self) -> u8 {
        match self {
            RemoteControl::On => 0,
            RemoteControl::Off => 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plex::session::{effective, own_prefs, put_own, DolbyVisionModePref,
        InstantDpadSeekingPref, Preferences, ProfilePrefs, RemoteControlPref, UriEnginePref};

    #[test]
    fn instant_dpad_seeking_is_defaulted_and_scoped_per_profile() {
        for json in ["{}", r#"{"instant_dpad_seeking":"future"}"#, r#"{"instant_dpad_seeking":null}"#] {
            let prefs: Preferences = serde_json::from_str(json).unwrap();
            assert_eq!(prefs.instant_dpad_seeking, InstantDpadSeeking::Off);
            let encoded = serde_json::to_value(&prefs).unwrap();
            assert!(encoded.get("instant_dpad_seeking").is_none());
        }
        let prefs = Preferences::default();
        let mut records = Vec::new();
        assert!(put_own::<InstantDpadSeekingPref>(&mut records, "alice", "account", InstantDpadSeeking::On));
        assert_eq!(effective::<InstantDpadSeekingPref>(&prefs, own_prefs(&records, "alice", "account")), InstantDpadSeeking::On);
        for (user, account) in [("bob", "account"), ("alice", "other")] {
            assert_eq!(effective::<InstantDpadSeekingPref>(&prefs, own_prefs(&records, user, account)), InstantDpadSeeking::Off);
        }
        let encoded = serde_json::to_string(&records[0].prefs).unwrap();
        assert_eq!(serde_json::from_str::<ProfilePrefs>(&encoded).unwrap(), records[0].prefs);
    }

    #[test]
    fn the_uri_engine_opt_in_is_off_unless_the_profile_chose_it() {
        for json in ["{}", r#"{"uri_engine":"future"}"#, r#"{"uri_engine":null}"#] {
            let prefs: Preferences = serde_json::from_str(json).unwrap();
            assert_eq!(prefs.uri_engine, UriEngine::Off);
            let encoded = serde_json::to_value(&prefs).unwrap();
            assert!(encoded.get("uri_engine").is_none(), "the default is never written");
        }
        let prefs = Preferences::default();
        let mut records = Vec::new();
        assert!(put_own::<UriEnginePref>(&mut records, "alice", "account", UriEngine::On));
        assert_eq!(effective::<UriEnginePref>(&prefs, own_prefs(&records, "alice", "account")), UriEngine::On);
        for (user, account) in [("bob", "account"), ("alice", "other")] {
            assert_eq!(effective::<UriEnginePref>(&prefs, own_prefs(&records, user, account)), UriEngine::Off,
                "another profile, or another account, is never opted in");
        }
        let encoded = serde_json::to_string(&records[0].prefs).unwrap();
        assert_eq!(serde_json::from_str::<ProfilePrefs>(&encoded).unwrap(), records[0].prefs);
        assert_eq!(UriEngine::LADDER.map(UriEngine::index), [0, 1]);
        assert_eq!(UriEngine::from_index(99), UriEngine::Off);
    }

    #[test]
    fn dolby_vision_mode_is_defaulted_and_scoped_per_profile() {
        for json in ["{}", r#"{"dolby_vision_mode":"future"}"#, r#"{"dolby_vision_mode":null}"#] {
            let prefs: Preferences = serde_json::from_str(json).unwrap();
            assert_eq!(prefs.dolby_vision_mode, DolbyVisionMode::Auto);
            let encoded = serde_json::to_value(&prefs).unwrap();
            assert!(encoded.get("dolby_vision_mode").is_none());
        }
        let prefs = Preferences::default();
        let mut records = Vec::new();
        assert!(put_own::<DolbyVisionModePref>(&mut records, "alice", "account", DolbyVisionMode::Off));
        assert_eq!(effective::<DolbyVisionModePref>(&prefs, own_prefs(&records, "alice", "account")), DolbyVisionMode::Off);
        for (user, account) in [("bob", "account"), ("alice", "other")] {
            assert_eq!(effective::<DolbyVisionModePref>(&prefs, own_prefs(&records, user, account)), DolbyVisionMode::Auto);
        }
        let encoded = serde_json::to_string(&records[0].prefs).unwrap();
        assert_eq!(serde_json::from_str::<ProfilePrefs>(&encoded).unwrap(), records[0].prefs);
    }

    #[test]
    fn dolby_vision_off_plans_as_an_unsupported_set_and_auto_trusts_the_probe() {
        use plx_os::devcaps::dv::DvCapability::{Supported, Unknown, Unsupported};
        for probed in [Supported, Unknown, Unsupported] {
            assert_eq!(DolbyVisionMode::Auto.gate(probed), probed);
            assert_eq!(DolbyVisionMode::ConvertP7.gate(probed), probed);
            assert_eq!(DolbyVisionMode::Off.gate(probed), Unsupported);
        }
    }

    #[test]
    fn remote_control_is_defaulted_on_and_scoped_per_profile() {
        for json in ["{}", r#"{"remote_control":"future"}"#, r#"{"remote_control":null}"#] {
            let prefs: Preferences = serde_json::from_str(json).unwrap();
            assert_eq!(prefs.remote_control, RemoteControl::On);
            assert!(prefs.remote_control.is_on());
            assert!(prefs.remote_control.is_default());
            let encoded = serde_json::to_value(&prefs).unwrap();
            assert!(encoded.get("remote_control").is_none(), "the default is never written");
        }
        let prefs = Preferences::default();
        let mut records = Vec::new();
        assert!(put_own::<RemoteControlPref>(&mut records, "alice", "account", RemoteControl::Off));
        assert_eq!(effective::<RemoteControlPref>(&prefs, own_prefs(&records, "alice", "account")), RemoteControl::Off);
        for (user, account) in [("bob", "account"), ("alice", "other")] {
            assert_eq!(effective::<RemoteControlPref>(&prefs, own_prefs(&records, user, account)), RemoteControl::On);
        }
        let encoded = serde_json::to_string(&records[0].prefs).unwrap();
        assert_eq!(serde_json::from_str::<ProfilePrefs>(&encoded).unwrap(), records[0].prefs);
        assert_eq!(RemoteControl::LADDER.map(RemoteControl::index), [0, 1]);
        assert_eq!(RemoteControl::from_index(0), RemoteControl::On);
        assert_eq!(RemoteControl::from_index(1), RemoteControl::Off);
        assert_eq!(RemoteControl::from_index(99), RemoteControl::On);
        assert!(!RemoteControl::Off.is_on());
        assert!(!RemoteControl::Off.is_default());
    }
}

/// What autoplays when opening a title's Detail page — one per profile.
///
/// Mutually exclusive: [`Self::Trailers`] (default) auto-plays video trailers, [`Self::ThemeMusic`]
/// auto-plays theme MP3s quietly, and [`Self::Off`] disables detail autoplay. Absence falls back to
/// legacy `trailer_autoplay` (`true` -> `Trailers`, `false` -> `Off`).
#[derive(Serialize, Deserialize, Default, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DetailAutoplay {
    #[default]
    Trailers,
    ThemeMusic,
    Off,
}

impl DetailAutoplay {
    /// Every option, in the order the Settings picker lists them.
    pub const LADDER: [Self; 3] = [Self::Trailers, Self::ThemeMusic, Self::Off];

    pub fn from_index(i: u8) -> Self {
        Self::LADDER.get(i as usize).copied().unwrap_or_default()
    }

    pub fn index(self) -> u8 {
        Self::LADDER.iter().position(|&m| m == self).unwrap_or(0) as u8
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub const fn allows_trailers(self) -> bool {
        matches!(self, Self::Trailers)
    }

    pub const fn allows_theme_music(self) -> bool {
        matches!(self, Self::ThemeMusic)
    }
}

/// Opt-in receiver audio passthrough mode — one per profile, off by default.
///
/// `Hbr` enables high-bitrate eARC (DTS-HD MA / DTS:X, TrueHD / Atmos) while leaving `dts_core`
/// off over active HBR eARC so plain DTS 5.1 stays on `Standard`; optical output, ARC without
/// HBR readiness at resolve time, and ARC -> optical switches still use DTS 5.1 core.
/// Unknown/future values (such as `"both"`) soft-parse to `Off`.
#[derive(Serialize, Deserialize, Default, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReceiverAudio {
    #[default]
    Off,
    DtsCore,
    Hbr,
}

impl ReceiverAudio {
    pub const LADDER: [Self; 3] = [Self::Off, Self::DtsCore, Self::Hbr];

    pub fn from_index(i: u8) -> Self {
        Self::LADDER.get(i as usize).copied().unwrap_or_default()
    }

    pub fn index(self) -> u8 {
        Self::LADDER.iter().position(|&m| m == self).unwrap_or(0) as u8
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub const fn is_on(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub const fn allows_dts_core(self) -> bool {
        matches!(self, Self::DtsCore | Self::Hbr)
    }

    pub const fn allows_hbr(self) -> bool {
        matches!(self, Self::Hbr)
    }
}

/// How a detected intro or credits segment is offered. Each kind has its own profile setting.
#[derive(Serialize, Deserialize, Default, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MarkerSkipMode {
    Disabled,
    #[default]
    Manual,
    Automatic,
}
impl MarkerSkipMode {
    pub const LADDER: [Self; 3] = [Self::Disabled, Self::Manual, Self::Automatic];
    pub fn from_index(i: u8) -> Self { Self::LADDER.get(i as usize).copied().unwrap_or_default() }
    pub fn index(self) -> u8 { Self::LADDER.iter().position(|&m| m == self).unwrap_or(1) as u8 }
    pub fn is_default(&self) -> bool { *self == Self::Manual }
}

#[cfg(test)]
mod marker_skip_tests {
    use super::MarkerSkipMode::*;
    use crate::plex::session::{effective, own_prefs, put_own, CreditsSkipPref, IntroSkipPref, Preferences};

    #[test]
    fn marker_skip_defaults_soft_parse_and_profile_isolation() {
        for value in [serde_json::json!({}), serde_json::json!({"intro_skip":null,"credits_skip":"future"})] {
            let prefs: Preferences = serde_json::from_value(value).unwrap();
            assert_eq!((prefs.intro_skip, prefs.credits_skip), (Manual, Manual));
            let encoded = serde_json::to_value(prefs).unwrap();
            assert!(encoded.get("intro_skip").is_none() && encoded.get("credits_skip").is_none());
        }
        let prefs = Preferences::default();
        let mut records = Vec::new();
        assert!(put_own::<IntroSkipPref>(&mut records, "alice", "account", Automatic));
        assert!(put_own::<CreditsSkipPref>(&mut records, "alice", "account", Disabled));
        let own = own_prefs(&records, "alice", "account");
        assert_eq!(effective::<IntroSkipPref>(&prefs, own), Automatic);
        assert_eq!(effective::<CreditsSkipPref>(&prefs, own), Disabled);
        for (user, account) in [("bob", "account"), ("alice", "other")] {
            let own = own_prefs(&records, user, account);
            assert_eq!(effective::<IntroSkipPref>(&prefs, own), Manual);
            assert_eq!(effective::<CreditsSkipPref>(&prefs, own), Manual);
        }
        let round = serde_json::to_value(&records).unwrap();
        assert_eq!(round[0]["prefs"]["intro_skip"], "automatic");
        assert_eq!(round[0]["prefs"]["credits_skip"], "disabled");
    }
}
