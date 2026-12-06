//! **Native audio fed to the television's own decoder**, and the record of what a session feeds natively.
//!
//! The Starfish pipeline accepts compressed elementary feeds for codecs listed in its Load
//! vocabulary: libpf's `CustomPipeline::parseOptionStringSpi` reads the audio name (e.g. `OPUS`
//! with `contents.opusInfo` or `DTS`), and `getAudioCaps` builds the decoder caps.
//!
//! The demuxer records what it is feeding natively ([`publish_fed`]) so the player can tell a native
//! audio refusal from any other failure ([`fed`]): that is what the learned-refusal path and the
//! silent-stall watchdog (`plx_play_feed::native_stall`) hang on.
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Opus,
    Dts,
}

impl Kind {
    /// From FFmpeg's codec name (`avcodec_get_name`), which is also how PMS spells them.
    pub(crate) fn from_ffmpeg_name(name: &str) -> Option<Kind> {
        match name {
            "opus" => Some(Kind::Opus),
            "dts" => Some(Kind::Dts),
            _ => None,
        }
    }

    /// The name the learned-refusal list and the exclusion rows spell the codec with.
    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            Kind::Opus => "opus",
            Kind::Dts => "dts",
        }
    }

    /// Whether [`crate::native_stall::Watch`] arms on a natively fed `channels`-channel track.
    /// Stereo Opus is proven clean natively on LG sets; a misleading DTS table row leaves both
    /// surround and stereo DTS without a working pipeline decoder (#1567).
    pub fn stall_watched(self, channels: u32) -> bool {
        match self {
            Kind::Opus => channels > 2,
            Kind::Dts => channels > 0,
        }
    }
}

static FED: Mutex<Option<(Kind, u32)>> = Mutex::new(None);

/// A new session is starting: forget the last one's answer. Called on the main thread before the
/// demuxer is spawned, so no demuxer is alive to answer into the cell.
pub fn reset() {
    *FED.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The demuxer feeds this session's audio natively: the codec and the track's channel count.
pub fn publish_fed(kind: Kind, channels: u32) {
    *FED.lock().unwrap_or_else(|e| e.into_inner()) = Some((kind, channels));
}

/// What this session feeds the pipeline natively, once the demuxer has said so. `None` before that
/// and for baseline codecs (AAC, AC-3, E-AC-3) or app-decoded PCM tracks (`ff_pcm.rs`).
/// The player reads it to tell a native audio refusal from any other.
pub fn fed() -> Option<(Kind, u32)> {
    *FED.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kinds_are_the_names_ffmpeg_gives() {
        assert_eq!(Kind::from_ffmpeg_name("opus"), Some(Kind::Opus));
        assert_eq!(Kind::from_ffmpeg_name("dts"), Some(Kind::Dts));
        // FLAC is decoded in the app and fed as PCM (`ff_pcm.rs`), never natively; PMS spells DTS
        // as "dca", whereas FFmpeg's `avcodec_get_name` returns "dts".
        for other in ["flac", "vorbis", "ac3", "dca", "", "OPUS", "DTS"] {
            assert_eq!(Kind::from_ffmpeg_name(other), None, "{other:?}");
        }
        assert_eq!(Kind::Opus.ffmpeg_name(), "opus");
        assert_eq!(Kind::Dts.ffmpeg_name(), "dts");
    }

    #[test]
    fn stall_watched_matches_per_codec_width_rules() {
        assert!(!Kind::Opus.stall_watched(0));
        assert!(!Kind::Opus.stall_watched(1));
        assert!(!Kind::Opus.stall_watched(2));
        assert!(Kind::Opus.stall_watched(6));
        assert!(Kind::Opus.stall_watched(8));

        assert!(!Kind::Dts.stall_watched(0));
        assert!(Kind::Dts.stall_watched(1));
        assert!(Kind::Dts.stall_watched(2));
        assert!(Kind::Dts.stall_watched(6));
        assert!(Kind::Dts.stall_watched(8));
    }

    #[test]
    fn what_a_session_feeds_is_remembered_until_the_next_one_starts() {
        let _guard = plx_base::testlock::serial();
        reset();
        assert_eq!(fed(), None);
        publish_fed(Kind::Opus, 6);
        assert_eq!(fed(), Some((Kind::Opus, 6)));
        publish_fed(Kind::Dts, 2);
        assert_eq!(fed(), Some((Kind::Dts, 2)));
        reset();
        assert_eq!(fed(), None);
    }
}
