//! The Tizen playback backends (`uri` driver and `play-feed` `EsPlusSink`) and their composition (`compose::MEDIA`),
//! compiled when either this crate's `uri` or `play-feed` feature is enabled.
//!
//! - [`port`]: [`port::HostPlayer`], what the driver may ask of the host's media player and read back, and
//!   [`port::HostedPlayer`], its implementation over the hosted contract (`include/plx_host.h`, PLAYER);
//! - [`machine`]: [`machine::Machine`], the pure step (events and `now_ms` in, host requests out as typed effects);
//! - [`driver`]: [`driver::TizenUriDriver`], the thin executor that reads the clock, calls the host and implements the
//!   contract's `UriDriver` over that machine;
//! - [`qualifier`]: [`qualifier::TizenQualifier`], what the platform certifies for the planner;
//! - [`compose`]: [`compose::MEDIA`], the `MediaBoot` that installs the driver and returns the resolver.
//!
//! The host side (the C# video thread over `libcapi-media-player.so.0`) is `tizen/host/PlxHost/PlxPlayer.cs`.
pub(crate) mod compose;
#[cfg(feature = "uri")]
pub mod driver;
#[cfg(feature = "play-feed")]
pub mod feed;
#[cfg(feature = "uri")]
pub(crate) mod machine;
#[cfg(feature = "uri")]
pub mod port;
#[cfg(feature = "uri")]
pub mod qualifier;

pub(crate) use compose::MEDIA;

#[cfg(all(test, feature = "uri"))]
mod tests;
