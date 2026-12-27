//! Tizen Feed `PacketSink` backed by `libesplusplayer.so` (`W12b-1`).
//!
//! Composed in [`super::compose`] alongside [`TizenUriDriver`](super::driver::TizenUriDriver); provides:
//! - [`machine`]: pure Sans-IO [`EsPlusMachine`] lifecycle/stream/seek/quarantine reducer;
//! - [`run`]: [`EsPlusSink`] implementing `plx_playback_contract::packet_sink::PacketSink` over a
//!   single `esplus-worker` owner thread and shared [`crate::espp`] FFI seam.

pub mod machine;
pub mod run;

#[allow(unused_imports)] // W12b-1: composed into player/compose.rs in W12b-2.
pub use run::EsPlusSink;

#[cfg(test)]
mod tests;
