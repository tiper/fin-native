//! Starfish / ACB physical sink adapter (`plx_feed_starfish`).
//!
//! Workspace crate root kept module-declarations-only for the immutable `serde_json` dependency
//! proof (`ci/proofs/serde-json-immutable.json`).

pub mod era_callbacks;
pub mod ffi_host;
pub mod native_load;
pub mod native_release;
pub mod payload;
pub mod pcm_lead;
pub mod receiver_carrier;
pub mod seam;
pub mod seek;
pub mod sf_event;
pub mod sink_fence;
pub mod starfish;
pub mod vp9_hdr;
