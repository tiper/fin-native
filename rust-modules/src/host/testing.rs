//! Test-only seams exposed to sibling platform crates (`plx_platform_webos`) under `feature = "test-support"`.

pub fn test_adapter() -> plx_media::player::adapter::PlayerAdapter {
    crate::app::adapters::backends::test_adapter()
}

pub fn publish_composition(
    session: &mut plx_media::route::PlaybackSession,
    adapter: &plx_media::player::adapter::PlayerAdapter,
    composed: crate::host::Composition,
) {
    crate::app::platform::publish_composition(session, adapter, composed);
}

#[cfg(all(feature = "sim", feature = "play-feed"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowCounts {
    pub creates: u32,
    pub destroys: u32,
    pub live: u32,
    pub peak: u32,
    pub slot: bool,
}

#[cfg(all(feature = "sim", feature = "play-feed"))]
pub fn window_counts() -> WindowCounts {
    let counts = plx_play_feed::ffi_host::window_counts_for_test();
    WindowCounts {
        creates: counts.creates,
        destroys: counts.destroys,
        live: counts.live,
        peak: counts.peak,
        slot: counts.slot,
    }
}

/// Arms the host seam's exported-window path (`VP_EXPORTED`, `vp_create_window` answering) and
/// zeroes the window instrument; disarms and zeroes it again on drop, panic or not.
#[cfg(all(feature = "sim", feature = "play-feed"))]
pub struct ExportedWindowSeam;

#[cfg(all(feature = "sim", feature = "play-feed"))]
impl ExportedWindowSeam {
    pub fn arm() -> Self {
        plx_play_feed::ffi_host::reset_native_lifecycle_for_test();
        plx_play_feed::ffi_host::force_clocksink_for_test(true);
        Self
    }
}

#[cfg(all(feature = "sim", feature = "play-feed"))]
impl Drop for ExportedWindowSeam {
    fn drop(&mut self) {
        plx_play_feed::ffi_host::force_clocksink_for_test(false);
        plx_play_feed::ffi_host::reset_native_lifecycle_for_test();
    }
}

/// The test-only `ffi_host` display proxy shared with `platform-webos`'s
/// `ExportedSeam` / `CountingDisplay` / `uriprobe` loopback tests (`app` never names `plx_acb`).
#[cfg(all(feature = "sim", feature = "play-feed"))]
pub struct ExportedHostDisplay;

#[cfg(all(feature = "sim", feature = "play-feed"))]
impl ExportedHostDisplay {
    fn proxy() -> plx_play_feed::ffi_host::HostSinkProxy {
        plx_play_feed::ffi_host::HostSinkProxy(plx_play_feed::ffi_host::raw_no_frames_sink)
    }

    pub fn window_mode(&self) -> std::os::raw::c_int {
        Self::proxy().window_mode()
    }

    pub fn window_id(&self) -> &'static std::ffi::CStr {
        Self::proxy().window_id()
    }

    /// # Safety
    /// Forwards to `ffi_host`'s `DisplaySink::create_window`.
    pub unsafe fn create_window(&self, mt: &plx_base::task::MainThread) -> *const std::os::raw::c_char {
        Self::proxy().create_window(mt)
    }

    /// # Safety
    /// Forwards to `ffi_host`'s `DisplaySink::place_window`.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn place_window(
        &self,
        mt: &plx_base::task::MainThread,
        src_w: std::os::raw::c_int,
        src_h: std::os::raw::c_int,
        dst_x: std::os::raw::c_int,
        dst_y: std::os::raw::c_int,
        dst_w: std::os::raw::c_int,
        dst_h: std::os::raw::c_int,
    ) -> std::os::raw::c_int {
        Self::proxy().place_window(mt, src_w, src_h, dst_x, dst_y, dst_w, dst_h)
    }

    /// # Safety
    /// Forwards to `ffi_host`'s `DisplaySink::destroy_window`.
    pub unsafe fn destroy_window(&self, mt: &plx_base::task::MainThread) {
        Self::proxy().destroy_window(mt)
    }
}

#[cfg(all(feature = "sim", feature = "play-feed"))]
pub fn exported_host_sink() -> &'static ExportedHostDisplay {
    &ExportedHostDisplay
}

#[cfg(all(feature = "sim", feature = "play-feed"))]
pub fn reset_feed_session_for_test() {
    plx_play_feed::ff_test_support::reset_session_for_test(&mut plx_media::player::reset_common_for_test);
}

#[cfg(all(feature = "sim", feature = "play-feed"))]
pub struct AbandonedFeedSession {
    epoch: Option<u32>,
}

#[cfg(all(feature = "sim", feature = "play-feed"))]
impl AbandonedFeedSession {
    pub fn begin() -> Self {
        let epoch = plx_play_feed::shared::FEED_SHARED
            .begin_native_session()
            .expect("the native session is idle");
        assert!(plx_play_feed::shared::FEED_SHARED.abandon_native_session(epoch));
        Self { epoch: Some(epoch) }
    }

    pub fn retire(mut self) {
        if let Some(epoch) = self.epoch.take() {
            assert!(
                plx_play_feed::shared::FEED_SHARED.retire_native_session(epoch),
                "the parked phase was left as found"
            );
        }
    }
}

#[cfg(all(feature = "sim", feature = "play-feed"))]
impl Drop for AbandonedFeedSession {
    fn drop(&mut self) {
        if let Some(epoch) = self.epoch.take() {
            let _ = plx_play_feed::shared::FEED_SHARED.retire_native_session(epoch);
        }
    }
}

#[cfg(all(feature = "sim", feature = "play-feed"))]
pub struct SpeedDecoderGuard;

#[cfg(all(feature = "sim", feature = "play-feed"))]
impl SpeedDecoderGuard {
    pub fn enable() -> Self {
        plx_media_codecs::ffi::force_speed_decoder_for_test(true);
        Self
    }
}

#[cfg(all(feature = "sim", feature = "play-feed"))]
impl Drop for SpeedDecoderGuard {
    fn drop(&mut self) {
        plx_media_codecs::ffi::force_speed_decoder_for_test(false);
    }
}

#[cfg(all(feature = "sim", feature = "play-feed"))]
pub struct UriBootRig(crate::app::run::lifecycle_rig_support::Rig);

#[cfg(all(feature = "sim", feature = "play-feed"))]
impl UriBootRig {
    pub fn serving(successor: bool) -> Option<Self> {
        crate::app::run::lifecycle_rig_support::Rig::serving(successor).map(Self)
    }

    pub fn serving_with(respond: impl Fn(&str) -> String + Send + 'static) -> Option<Self> {
        crate::app::run::lifecycle_rig_support::Rig::serving_with(respond).map(Self)
    }

    pub fn serving_by_address(successor: bool) -> Option<Self> {
        crate::app::run::lifecycle_rig_support::Rig::serving_by_address(successor).map(Self)
    }

    pub fn queue_body(request: &str, successor: bool) -> &'static str {
        crate::app::run::lifecycle_rig_support::queue_body(request, successor)
    }

    pub fn poll_until(reason: &str, ready: impl FnMut() -> bool) {
        crate::app::run::lifecycle_rig_support::poll_until(reason, ready);
    }

    pub fn sid(&self) -> plx_plex::plex::ServerId {
        self.0.sid
    }

    pub fn session(&self) -> &plx_media::route::PlaybackSession {
        &self.0.app.player.session
    }

    pub fn session_mut(&mut self) -> &mut plx_media::route::PlaybackSession {
        &mut self.0.app.player.session
    }

    pub fn adapter(&self) -> &plx_media::player::adapter::PlayerAdapter {
        &self.0.app.adapters.player
    }

    pub fn adapter_mut(&mut self) -> &mut plx_media::player::adapter::PlayerAdapter {
        &mut self.0.app.adapters.player
    }

    pub fn set_bare_adapter(&mut self) {
        self.0.app.adapters.player =
            plx_media::player::adapter::PlayerAdapter::new(unsafe { plx_base::task::MainThread::assume() });
    }

    pub fn session_and_adapter_mut(
        &mut self,
    ) -> (
        &mut plx_media::route::PlaybackSession,
        &mut plx_media::player::adapter::PlayerAdapter,
    ) {
        (&mut self.0.app.player.session, &mut self.0.app.adapters.player)
    }

    pub fn session_and_metadata_mut(
        &mut self,
    ) -> (
        &mut plx_media::route::PlaybackSession,
        &mut plx_data::stores::metadata::MetadataStore,
    ) {
        (
            &mut self.0.app.player.session,
            self.0.app.runtime.metadata_mut(),
        )
    }

    pub fn session_adapter_and_metadata_mut(
        &mut self,
    ) -> (
        &mut plx_media::route::PlaybackSession,
        &mut plx_media::player::adapter::PlayerAdapter,
        &mut plx_data::stores::metadata::MetadataStore,
    ) {
        (
            &mut self.0.app.player.session,
            &mut self.0.app.adapters.player,
            self.0.app.runtime.metadata_mut(),
        )
    }

    pub fn install_playing(&mut self, playing: plx_data::metadata::PlayingItem) {
        self.0
            .app
            .runtime
            .metadata_mut()
            .run(plx_data::stores::metadata::MetadataCmd::InstallPlaying(Some(playing)));
    }

    pub fn request(&mut self) {
        self.0.request();
    }

    pub fn release_fixture(&self) {
        self.0.release.send(()).unwrap();
    }

    pub fn requests(&self) -> Vec<String> {
        self.0.requests.lock().unwrap().clone()
    }

    pub fn playback_frame(&mut self) {
        self.0.playback_frame();
    }

    pub fn pick_audio(&mut self, id: i64) {
        self.0.pick_audio(id);
    }

    pub fn pick_subtitle(&mut self, id: i64) {
        self.0.pick_subtitle(id);
    }

    pub fn shown_pos_ns(&mut self) -> i64 {
        self.0.shown_pos_ns()
    }

    pub fn intended_pos_ns(&mut self) -> i64 {
        self.0.intended_pos_ns()
    }

    pub fn park_playback(&mut self) {
        self.0.park_playback();
    }

    pub fn awaiting_load(&self) -> bool {
        self.0.app.player.lifecycle.awaiting_load()
    }

    pub fn did_foreground_with_link(&mut self) -> String {
        self.0.did_foreground_with_link()
    }

    pub fn restore_ms(&self) -> i64 {
        self.0.restore_ms()
    }

    pub fn lifecycle_debug(&self) -> String {
        format!("{:?}", self.0.app.player.lifecycle.state())
    }

    pub fn end_playback_for_exit(&mut self) {
        self.0.end_playback_for_exit();
    }

    pub fn no_player_page(&self) -> bool {
        self.0.no_player_page()
    }

    pub fn apply_speed_1500(&mut self) {
        self.0.apply_speed_1500();
    }

    pub fn applies_rate(&self, rate: i32) -> bool {
        crate::app::watch_party_player::applies_rate(&self.0.app.player.session, rate)
    }

    pub fn pump_play(&mut self) -> Option<plx_media::route::ResolvedStart> {
        plx_media::route::pump_play(
            &mut self.0.app.player.session,
            self.0.app.runtime.metadata_mut(),
        )
    }

    pub fn request_viewer_reconfigure(
        &mut self,
        action: plx_media::route::ViewerReconfigure,
        pos: Option<i64>,
        pause: Option<bool>,
    ) -> bool {
        plx_media::route::request_viewer_reconfigure(
            &mut self.0.app.player.session,
            self.0.app.runtime.metadata_mut(),
            action,
            pos,
            pause,
        )
    }

    pub fn request_play(
        &mut self,
        rk: &str,
        part: &str,
        vcodec: &str,
        acodec: &str,
        title: &str,
        version: Option<plx_plex::plex::MediaId>,
        show_rk: &str,
    ) -> bool {
        plx_media::route::request_play(
            &mut self.0.app.player.session,
            self.0.app.runtime.metadata_mut(),
            plx_os::devcaps::caps(),
            self.0.sid,
            rk,
            part,
            vcodec,
            acodec,
            title,
            "",
            version,
            show_rk,
        )
    }

    pub fn retry_declined_uri_source(
        &mut self,
        attempt: plx_media::route::RouteStartTransaction,
        offer_id: plx_media::route::backend_policy::OfferId,
    ) -> bool {
        plx_media::route::retry_declined_uri_source(
            &mut self.0.app.player.session,
            self.0.app.runtime.metadata_mut(),
            attempt,
            offer_id,
        )
    }
}
