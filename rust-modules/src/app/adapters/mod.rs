//! The application's adapters (restructure spec §2.2): the OS/FFI resources — never logical
//! state — behind the effects the machines emit. Phase 3a lands the poster source; `net`, `disk`
//! and `sys` arrive with the stores that emit to them (phase 4).

pub(crate) mod backends;
pub(crate) mod companion;
pub(crate) mod consent;
pub(crate) mod deeplink_preflight;
#[cfg(all(feature = "sim", feature = "play-feed"))]
pub(crate) mod hostsim;
pub(crate) mod huds;
pub(crate) mod install_files;
pub(crate) mod poster;
pub(crate) mod session;
#[cfg(feature = "sim")]
pub(crate) mod sim_present;
pub(crate) mod stores;
pub(crate) mod update;

pub(crate) mod media_delete;
pub(crate) mod watch_party;
