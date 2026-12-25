//! What the Tizen build says it is: the platform the Plex server sees, and the locale the host stored.
//!
//! The name and version the Plex server reads come from the published `Platform`. The
//! x86_64 emulator build adds `(emulator)`. The armv7 build reports the version as supplied
//! by the host and logs its super-alpha status.
//!
//! No `Info` or `Hardware` is published: their `major` is the webOS firmware major (the capability tables, the
//! session store's migration and the Feed's era all read it), and `0` is the answer they handle for "not a
//! webOS set", which is what a host test and the desktop leave it at.
use crate::layout;
use plx_os::devcaps::{AppLossy, Caps, DvFirstPicture, ReceiverAdmission};
#[cfg(feature = "play-feed")]
use plx_os::devcaps::{PCM_AUDIO_CODECS, PCM_MAX_CHANNELS};
use plx_os::tv::device::{publish_platform, Platform};
use plx_os::tv::LocaleReply;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

/// The version string the PMS sees for the Tizen version `version`.
pub fn pms_version(version: &str) -> String {
    if cfg!(target_arch = "arm") {
        version.to_owned()
    } else {
        format!("{version} (emulator)")
    }
}

/// What the boot's identity line says this build can do, in the words of `docs/tizen.md`.
// In this crate, arm means the retail armv7 configuration.
#[cfg(target_arch = "arm")]
pub const BUILD: &str = "super alpha; not run on a retail set";
#[cfg(all(not(target_arch = "arm"), not(feature = "uri"), not(feature = "play-feed")))]
pub const BUILD: &str = "emulator only; no playback";
#[cfg(all(not(target_arch = "arm"), feature = "uri", not(feature = "play-feed")))]
pub const BUILD: &str = "emulator only; direct play through the host's native player, not run on a retail set";
#[cfg(all(not(target_arch = "arm"), not(feature = "uri"), feature = "play-feed"))]
pub const BUILD: &str = "emulator only; ES+ Feed playback, not run on a retail set";
#[cfg(all(not(target_arch = "arm"), feature = "uri", feature = "play-feed"))]
pub const BUILD: &str = "emulator only; direct play and ES+ Feed playback, not run on a retail set";

/// The boot-time device probe: publish the platform and say, once, what this build is.
pub fn probe_device() {
    let version = layout::stored().map_or("unknown", |l| l.platform_version.as_str());
    publish_platform(Platform { name: "Tizen", version: pms_version(version) });
    plx_base::eventlog::log(&format!("platform: Tizen {version} ({BUILD})"));
}

/// The settings reply the i18n layer parses, built from the host's locale tag: the shape the television's
/// settings service answers (`localeInfo.locales.{UI,FMT}` and `clock`), so the one parser serves both.
pub fn locale_reply(tag: &str) -> String {
    serde_json::json!({
        "returnValue": true,
        "settings": { "localeInfo": { "locales": { "UI": tag, "FMT": tag }, "clock": "locale" } }
    })
    .to_string()
}

/// `Services.identity.system_locale`: the locale the host sent in the launch string.
pub fn system_locale() -> LocaleReply {
    LocaleReply::Reply(locale_reply(layout::stored().map_or("en-US", |l| l.locale.as_str())))
}

/// Conservative, retail-verified codec capabilities for Samsung Tizen 6.0+ ES+ (`W12b-2` / `W12b-3` Decision `O4`).
///
/// Advertises `h264`, `hevc` (HDR10 via 10-bit profile `*` ceiling), `vp9` (`vp9_bit_depth: 8`), and
/// `av1` up to 3840x2176@60 on retail `arm` builds only (`av1: false` on x86_64 emulator builds,
/// where ES+ rejects AV1 with `not_supported_video_codec`), plus `aac`, `ac3`, and `eac3` (6ch)
/// native audio. With `play-feed` enabled (`TIZEN_FEED=1`), also advertises app-decoded lossless
/// `flac,alac,pcm` (2ch S16LE via `ff_pcm`) and `AppLossy::Measured`; when `play-feed` is off
/// (`TIZEN_FEED=0`), stays at `aac,ac3,eac3` + `AppLossy::Off`. Never claims hardware DTS or
/// TrueHD.
static TIZEN_CAPS: OnceLock<Caps> = OnceLock::new();

pub fn tizen_caps() -> Caps {
    TIZEN_CAPS
        .get_or_init(|| {
            #[cfg_attr(not(feature = "play-feed"), allow(unused_mut))]
            let mut audio_channels = BTreeMap::from([
                ("aac".to_owned(), 6),
                ("ac3".to_owned(), 6),
                ("eac3".to_owned(), 6),
            ]);
            #[cfg(feature = "play-feed")]
            let audio = {
                for c in PCM_AUDIO_CODECS.split(',') {
                    audio_channels.insert(c.to_owned(), PCM_MAX_CHANNELS);
                }
                format!("aac,ac3,eac3,{PCM_AUDIO_CODECS}")
            };
            #[cfg(not(feature = "play-feed"))]
            let audio = "aac,ac3,eac3".to_owned();
            #[cfg(feature = "play-feed")]
            let app_lossy = AppLossy::Measured;
            #[cfg(not(feature = "play-feed"))]
            let app_lossy = AppLossy::Off;
            Caps {
                hevc: true,
                hevc_max: (3840, 2176),
                h264_row: (3840, 2176, 60),
                hevc_row: (3840, 2176, 60),
                vp9: true,
                vp9_row: (3840, 2176, 60),
                vp9_bit_depth: 8,
                av1: cfg!(target_arch = "arm"),
                av1_row: if cfg!(target_arch = "arm") { (3840, 2176, 60) } else { (0, 0, 0) },
                audio,
                audio_channels,
                native_ceiling: BTreeMap::new(),
                video_ceiling: BTreeMap::new(),
                app_lossy,
                app_lossy_in_force: BTreeSet::new(),
                dv_first_picture: DvFirstPicture::AnyIrap,
                dv_matroska: false,
                dts_restored: false,
                receiver: ReceiverAdmission::NONE,
            }
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_reads_the_emulator_suffix_only_on_the_emulator_build() {
        #[cfg(target_arch = "arm")]
        assert_eq!(pms_version("6.0"), "6.0");
        #[cfg(not(target_arch = "arm"))]
        assert_eq!(pms_version("10.0"), "10.0 (emulator)");
    }

    /// The reply carries the tag in both locale slots and parses as the settings service's reply does.
    #[test]
    fn the_locale_reply_has_the_settings_shape() {
        let v: serde_json::Value = serde_json::from_str(&locale_reply("be-BY")).unwrap();
        assert_eq!(v["returnValue"].as_bool(), Some(true));
        assert_eq!(v["settings"]["localeInfo"]["locales"]["UI"].as_str(), Some("be-BY"));
        assert_eq!(v["settings"]["localeInfo"]["locales"]["FMT"].as_str(), Some("be-BY"));
        assert_eq!(v["settings"]["localeInfo"]["clock"].as_str(), Some("locale"));
    }

    /// **The probe publishes `Tizen` and one honest log line.** The platform cell is once per process, so
    /// this is the one test that publishes: before it nothing is published, after it the name and the
    /// `(emulator)` version are what `plex::identity` will put on the wire.
    #[test]
    fn the_probe_publishes_the_platform_and_logs_one_line() {
        assert!(plx_os::tv::device::platform().is_none());
        let log = plx_base::eventlog::with_private_log(|| {
            probe_device();
            std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default()
        });
        let published = plx_os::tv::device::platform().expect("published");
        assert_eq!(published.name, "Tizen");
        assert_eq!(published.version, pms_version("unknown"), "no launch values stored in this test");
        assert_eq!(
            log.lines().filter(|l| l.contains("platform: Tizen")).collect::<Vec<_>>(),
            [format!("platform: Tizen unknown ({BUILD})")]
        );
    }

    /// **Decision `O4` / `W12b-3`: conservative, retail-verified Tizen 6.0+ ES+ capabilities.**
    /// Claims `h264`/`hevc`/`vp9` at 3840x2176@60 (`vp9_bit_depth: 8`), `av1` at 3840x2176@60 on
    /// `arm` only (`false` on x86_64 emulator), native `aac,ac3,eac3` 6ch, app-decoded lossless
    /// `flac,alac,pcm` 2ch via `ff_pcm` S16LE, and `AppLossy::Measured`, with no hardware
    /// DTS/TrueHD claims.
    #[test]
    fn tizen_caps_are_conservative_and_retail_verified() {
        let caps = tizen_caps();
        assert!(caps.hevc);
        assert_eq!(caps.hevc_max, (3840, 2176));
        assert_eq!(caps.h264_row, (3840, 2176, 60));
        assert_eq!(caps.hevc_row, (3840, 2176, 60));
        assert!(caps.vp9);
        assert_eq!(caps.vp9_row, (3840, 2176, 60));
        assert_eq!(caps.vp9_bit_depth, 8);
        assert_eq!(caps.av1, cfg!(target_arch = "arm"));
        assert_eq!(
            caps.av1_row,
            if cfg!(target_arch = "arm") { (3840, 2176, 60) } else { (0, 0, 0) }
        );
        #[cfg(feature = "play-feed")]
        {
            assert_eq!(caps.audio, "aac,ac3,eac3,flac,alac,pcm");
            assert_eq!(caps.audio_channels.get("flac"), Some(&PCM_MAX_CHANNELS));
            assert_eq!(caps.audio_channels.get("alac"), Some(&PCM_MAX_CHANNELS));
            assert_eq!(caps.audio_channels.get("pcm"), Some(&PCM_MAX_CHANNELS));
            assert_eq!(caps.app_lossy, AppLossy::Measured);
        }
        #[cfg(not(feature = "play-feed"))]
        {
            assert_eq!(caps.audio, "aac,ac3,eac3");
            assert!(!caps.audio_channels.contains_key("flac"));
            assert!(!caps.audio_channels.contains_key("alac"));
            assert!(!caps.audio_channels.contains_key("pcm"));
            assert_eq!(caps.app_lossy, AppLossy::Off);
        }
        assert!(!caps.audio.contains("dts") && !caps.audio.contains("dca") && !caps.audio.contains("truehd"));
        assert_eq!(caps.audio_channels.get("aac"), Some(&6));
        assert_eq!(caps.audio_channels.get("ac3"), Some(&6));
        assert_eq!(caps.audio_channels.get("eac3"), Some(&6));
        assert!(!caps.audio_channels.contains_key("dts"));
        assert!(!caps.audio_channels.contains_key("dca"));
        assert!(!caps.audio_channels.contains_key("truehd"));
        assert!(caps.app_lossy_in_force.is_empty());
        assert_eq!(caps.dv_first_picture, DvFirstPicture::AnyIrap);
        assert!(!caps.dv_matroska);
        assert!(!caps.dts_restored);
        assert_eq!(caps.receiver, ReceiverAdmission::NONE);
        assert_eq!(caps, tizen_caps());
    }

    #[test]
    fn build_string_reflects_playback_features() {
        #[cfg(all(not(target_arch = "arm"), not(feature = "uri"), not(feature = "play-feed")))]
        assert!(BUILD.contains("no playback"));
        #[cfg(all(not(target_arch = "arm"), feature = "uri", not(feature = "play-feed")))]
        assert!(BUILD.contains("direct play"));
        #[cfg(all(not(target_arch = "arm"), not(feature = "uri"), feature = "play-feed"))]
        assert!(BUILD.contains("ES+ Feed playback"));
        #[cfg(all(not(target_arch = "arm"), feature = "uri", feature = "play-feed"))]
        assert!(BUILD.contains("direct play and ES+ Feed playback"));
    }
}
