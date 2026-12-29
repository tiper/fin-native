//! play_movie route selection (direct-play vs transcode) + the stream URL, transcode session, and
//! HUD strings, split in phase 9 (spec §9) into two modules by ONE rule: [`plan`] holds functions
//! of their arguments alone — no `static mut`, no `PlayerControl`, no `plex::Client` held across a
//! call, no `task::spawn*` — plus the plain data types they need, which is what lets
//! [`plan::build_stream`] run on the resolve worker; [`decision`] holds everything else — the
//! main-thread `Session`, the synchronized `PlayerControl`, and every PMS/native effect. Every
//! item this module re-exports keeps its old `route::` path, so nothing outside `route/` had to
//! change. `ci/check-deps.sh`'s `wall` gate holds `plan.rs` (and `plan_memory.rs`, its child) to zero
//! `Instant::now`/`SystemTime::now`/`.elapsed()`; `decision.rs` is not scanned by that gate (a
//! network/adapter effect is allowed to read wall time) but as of this split carries none either.

pub mod backend_policy;
pub mod uri_preflight;
mod uri_offer;
pub use uri_offer::{QualifiedUriOffer, UriRecoveryNotice, UriSourceRecipe};
mod decision;
mod link_probe;
mod queue_navigation;
mod resolve_mailbox;
pub use queue_navigation::{
    queue_neighbor, queue_neighbors, queue_row_by_id_or_rk, QueueContinuation, QueueStep,
};
pub use link_probe::{PartProbe, PartThroughput, SideLinkPort};
mod flight;
mod plan;
mod prefs;
pub mod receiver;
mod server_selection;
pub use server_selection::{settle_start_selection, start_selection_pending};
#[cfg(any(test, feature = "test-support"))]
pub use server_selection::arm_start_selection_for_test;
mod track_memory;

pub use decision::*;
pub(crate) use decision::{report_timeline_detailed, TimelineReportOutcome};
/// The playback backends a composition supplies, for the layers (screens) that read the set the
/// session was told and may not name the contract crate.
pub use plx_playback_contract::BackendSet;
pub use flight::{
    discard_stale_flight_landing, engineless_flight_outstanding, flight_is_current, flight_outstanding, recovery_flight_offset_ns, recovery_flight_outstanding, resume_flight_outstanding, retire_superseded_encoder, take_ready_flight,
    take_ready_recovery_flight, ReadyFlight, RecoveryLanding, RecoveryVerdict, SeekVerdict,
};
pub use plan::*;
pub(crate) use plan::{DECISION_STREAM_LIMIT, DECISION_UNPLAYABLE, DECISION_VIDEO_TRANSCODE_LIMIT};
pub use prefs::*;
pub use track_memory::{forced_only_language, forced_only_pick, memo_of_audio, memo_of_subtitle, subtitle_pick_changed, SubMode, TrackContext};
