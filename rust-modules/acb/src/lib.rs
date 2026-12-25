//! plx_acb: webOS ACB video-plane owner (`plane`), Starfish/ACB sink traits (`sink`),
//! and `com.webos.media` transport interfaces (`uri`).
//!
//! Extracted from `plx_os::tv` (`W11a-3`) so `plx_os` stays platform-neutral and only
//! `plx_platform_webos`, `plx_play_uri`, and (temporarily until `W11b-4`) `plx_play_feed`
//! depend on webOS display and media-bus types.

pub mod plane;
pub mod sink;
pub mod uri;
