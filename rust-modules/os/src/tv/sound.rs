//! Which sound output the television is playing through (`tv_speaker`, `bt_soundbar`, ...), as
//! everything outside the port sees it. The bus call itself is the port's (`webos::sound_output`);
//! this is the vocabulary it answers in, the parse, and the one door callers go through.
//!
//! **Blocking.** One platform round trip, so [`output`] must run on a worker, never on the frame
//! thread; it asserts that itself (`plx_base::task::assert_may_block`). The playback engine reads
//! it from the Load thread, once per PCM Load, only on a stack whose lead follows the output
//! (`liblxa`, `audiosink_new`; see `plx_play_feed::pcm_lead::pcm_lead_plan`); other stacks never ask.
//!
//! **Not a bounded wait.** The call has a 300 ms budget; the bus registration before it and the
//! unregistration after it do not (`webos::ls2`), so a wedged luna hub delays the caller by as long
//! as the hub takes, not by 300 ms.

/// What the platform's settings service said. [`parse_output`] owns the reading of it.
pub enum Reply { NoPlatform, Unavailable, Reply(String) }

/// The active sound output's name as the firmware spells it, or `None` when there is no platform,
/// the call failed, or the answer was not one. Blocks.
pub fn output() -> Option<String> {
    let _block = plx_base::task::assert_may_block(const { &plx_base::task::BlockingLabel::new("LS2 sound output") });
    let started = std::time::Instant::now();
    match (super::services().identity.sound_output)() {
        Reply::NoPlatform => None,
        Reply::Unavailable => {
            plx_base::eventlog::log(&format!("sound: output unavailable after {}ms", started.elapsed().as_millis()));
            None
        }
        Reply::Reply(raw) => {
            let name = parse_output(&raw);
            plx_base::eventlog::log(&format!(
                "sound: output {} read in {}ms",
                name.as_deref().unwrap_or("unreadable"),
                started.elapsed().as_millis()
            ));
            name
        }
    }
}

/// `getSystemSettings {"category":"sound","keys":["soundOutput"]}`'s reply, reduced to the output's
/// name. PURE.
pub fn parse_output(raw: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    if v["returnValue"].as_bool() != Some(true) {
        return None;
    }
    valid_output_name(v["settings"]["soundOutput"].as_str()?)
}

/// `com.webos.service.audio/getSoundOutput`'s reply, reduced to the active output's name. PURE.
pub fn parse_active_output(raw: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    if v["returnValue"].as_bool() != Some(true) {
        return None;
    }
    valid_output_name(v["soundOutput"].as_str()?)
}

/// Whether an LS2 reply JSON explicitly answered `"returnValue": false`. PURE.
pub fn reply_refused(raw: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|v| v["returnValue"].as_bool())
        == Some(false)
}

/// Output names are snake_case except one: audiod names optical with LG Sound Sync `lgSoundSync`.
fn valid_output_name(name: &str) -> Option<String> {
    let spelled_like_one =
        (1..=32).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    spelled_like_one.then(|| name.to_string())
}

/// Whether `name` is an HDMI ARC / eARC sound output (including LG active-output variants such as
/// `external_arc_bno`, `external_arc_sound_alive`, `external_arc_sound_mode_sync`).
/// Simultaneous speaker outputs like `tv_speaker_optical_arc` are excluded. PURE.
pub fn arc_output(name: &str) -> bool {
    name == "external_arc" || name.starts_with("external_arc_")
}

/// Whether `name` is a dedicated external digital receiver output (ARC/eARC or optical).
/// Optical reads `lgSoundSync` instead of `external_optical` while the sound settings' `lgSoundSync`
/// key is on (audiod's `soundOutputConfig.json` maps it to the `external_optical` setting alone; a
/// Bluetooth soundbar is `bt_soundbar`).
/// Never matches TV speaker or simultaneous speaker+optical/ARC outputs (`tv_speaker_optical_arc`). PURE.
pub fn receiver_output(name: &str) -> bool {
    arc_output(name) || matches!(name, "external_optical" | "lgSoundSync")
}

/// Which receiver passthrough tier this television platform offers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReceiverOffer {
    /// Receiver passthrough is not offered on this platform/firmware; Settings hides the row.
    #[default]
    None,
    /// DTS 5.1 core passthrough over ARC/optical (webOS 5 `liblxa` ARM).
    DtsCore,
    /// DTS 5.1 core + high-bitrate eARC (DTS-HD MA / DTS:X, TrueHD / Atmos) on webOS 6 `liblxa` ARM.
    DtsCoreAndHbr,
    /// High-bitrate eARC for TrueHD / Atmos alone, on webOS 26 (11.x) `lgaudiosink` ARM. DTS stays on
    /// the regular path there: on an OLED65G33LA with a Sonos Arc, which takes no DTS-HD, the DTS core
    /// bursts played as noise and the high-bitrate DTS carrier was silent.
    TrueHdHbr,
}

impl ReceiverOffer {
    pub const fn is_offered(self) -> bool {
        !matches!(self, Self::None)
    }

    pub const fn supports_dts_core(self) -> bool {
        matches!(self, Self::DtsCore | Self::DtsCoreAndHbr)
    }

    pub const fn supports_hbr(self) -> bool {
        matches!(self, Self::DtsCoreAndHbr | Self::TrueHdHbr)
    }

    pub const fn supports_hbr_dts(self) -> bool {
        matches!(self, Self::DtsCoreAndHbr)
    }

    /// What this offer admits on a receiver output, with the high-bitrate carrier active or not.
    /// `dts_core` is off while it is active (#1784).
    pub const fn admission(self, hbr: bool) -> crate::devcaps::ReceiverAdmission {
        let hbr = hbr && self.supports_hbr();
        crate::devcaps::ReceiverAdmission {
            dts_core: !hbr && self.supports_dts_core(),
            hbr,
            hbr_dts: hbr && self.supports_hbr_dts(),
        }
    }
}

/// Pure offer decision from probed audio stack, firmware major, target architecture, and whether the
/// app's jail holds the `earc_route` node.
/// webOS 5 `liblxa` ARM offers DTS 5.1 core; webOS 6 `liblxa` ARM adds high-bitrate eARC. webOS 26
/// (11.x) `lgaudiosink` offers TrueHD alone, and only on a television prepared with the node: the
/// carrier needs the lease there, and nothing else about the television says that it is rooted.
pub const fn offer(
    stack: crate::devcaps::AudioStack, major: u32, arm: bool, earc_node: bool,
) -> ReceiverOffer {
    if !arm {
        return ReceiverOffer::None;
    }
    if matches!(stack, crate::devcaps::AudioStack::LgAudioSink) {
        return if major == 11 && earc_node { ReceiverOffer::TrueHdHbr } else { ReceiverOffer::None };
    }
    if !matches!(stack, crate::devcaps::AudioStack::Liblxa) {
        return ReceiverOffer::None;
    }
    match major {
        5 => ReceiverOffer::DtsCore,
        6 => ReceiverOffer::DtsCoreAndHbr,
        _ => ReceiverOffer::None,
    }
}

/// The offer for this television, computed once by the Bridge after device/capability probing.
/// Debug builds honour the `receiveroffer` devtrigger (`core` / `hbr` / `truehd` / `none`) for host/W19H testing.
pub fn current_offer() -> ReceiverOffer {
    #[cfg(feature = "devtriggers")]
    if let Some(raw) = plx_base::devtrig::read("receiveroffer") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "hbr" | "earc" | "dtscoreandhbr" | "dts_core_and_hbr" => {
                return ReceiverOffer::DtsCoreAndHbr;
            }
            "core" | "dtscore" | "dts_core" => return ReceiverOffer::DtsCore,
            "truehd" => return ReceiverOffer::TrueHdHbr,
            "none" | "off" => return ReceiverOffer::None,
            _ => {}
        }
    }
    offer(
        crate::devcaps::audio_stack(),
        crate::tv::device::info().major,
        cfg!(target_arch = "arm"),
        earc_node_present(),
    )
}

/// Whether the jail holds [`EARC_ROUTE_DEV`], read once: the offer is asked for on the main thread,
/// and a node added while the app runs counts from the next launch. Playback validates it again.
fn earc_node_present() -> bool {
    static PRESENT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PRESENT.get_or_init(|| {
        use std::os::unix::fs::FileTypeExt;
        std::fs::symlink_metadata(EARC_ROUTE_DEV).is_ok_and(|meta| meta.file_type().is_char_device())
    })
}

/// Device node exposed by the external `earc_route` kernel module inside the app jail.
pub const EARC_ROUTE_DEV: &str = "/dev/earc_route";

/// Jail-aware validation result for `/dev/earc_route` and its module parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EarcRouteStatus {
    /// Valid `earc_route` char device; `params_verified` is true when all three
    /// `es_ch=8`, `es_rate=192000`, `es_out=1` parameters were read and matched, and false when
    /// `/sys/module/earc_route/parameters/*` was unreadable from the app sandbox.
    Ready { params_verified: bool },
    /// `/dev/earc_route` is absent, not a char device, or does not identify as `earc_route` in sysfs.
    NodeInvalid(String),
    /// A module parameter was positively read from sysfs and disagreed with the required HBR value.
    WrongParams {
        param: &'static str,
        expected: &'static str,
        actual: String,
    },
}

impl EarcRouteStatus {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }
}

fn uevent_names_earc_route(text: &str) -> bool {
    text.lines().any(|line| line.trim() == "DEVNAME=earc_route")
}

/// Validate `(major, minor)` and opportunistic `es_*` module parameters against a sysfs root.
///
/// Checks `{sys_root}/dev/char/{major}:{minor}/uevent` first (mounted in `jail_native_devmode.conf`),
/// falling back to `{sys_root}/devices/virtual/misc/earc_route/{dev,uevent}` when `/sys/dev` is not
/// mounted (`jail_native.conf`). Module parameters under `{sys_root}/module/earc_route/parameters/*`
/// refuse HBR only when positively read and wrong.
pub fn validate_earc_route_sysfs(sys_root: &std::path::Path, major: u32, minor: u32) -> EarcRouteStatus {
    let dev_id = format!("{major}:{minor}");
    let dev_char_uevent = sys_root.join("dev").join("char").join(&dev_id).join("uevent");
    let node_ok = match std::fs::read_to_string(&dev_char_uevent) {
        Ok(text) => {
            if uevent_names_earc_route(&text) {
                true
            } else {
                return EarcRouteStatus::NodeInvalid(format!(
                    "{EARC_ROUTE_DEV} ({dev_id}) is not DEVNAME=earc_route in /sys/dev/char"
                ));
            }
        }
        Err(_) => {
            let misc_dir = sys_root.join("devices").join("virtual").join("misc").join("earc_route");
            let dev_match = std::fs::read_to_string(misc_dir.join("dev"))
                .ok()
                .is_some_and(|text| text.trim() == dev_id);
            let uevent_match = std::fs::read_to_string(misc_dir.join("uevent"))
                .ok()
                .is_some_and(|text| uevent_names_earc_route(&text));
            dev_match && uevent_match
        }
    };
    if !node_ok {
        return EarcRouteStatus::NodeInvalid(format!(
            "{EARC_ROUTE_DEV} ({dev_id}) could not be verified as earc_route in sysfs"
        ));
    }

    let params_dir = sys_root.join("module").join("earc_route").join("parameters");
    let mut verified = 0u8;
    for (param, expected) in [("es_ch", "8"), ("es_rate", "192000"), ("es_out", "1")] {
        if let Ok(raw) = std::fs::read_to_string(params_dir.join(param)) {
            let actual = raw.trim();
            if actual != expected {
                return EarcRouteStatus::WrongParams {
                    param,
                    expected,
                    actual: actual.to_string(),
                };
            }
            verified += 1;
        }
    }
    EarcRouteStatus::Ready { params_verified: verified == 3 }
}

/// Decode Linux `dev_t` major/minor numbers (matching glibc `sys/sysmacros.h` / kernel `new_decode_dev`).
#[cfg(any(target_os = "linux", test))]
fn linux_major_minor(rdev: u64) -> (u32, u32) {
    let major = (((rdev >> 8) & 0xfff) | ((rdev >> 32) & !0xfff)) as u32;
    let minor = ((rdev & 0xff) | ((rdev >> 12) & !0xff)) as u32;
    (major, minor)
}

/// Probe `/dev/earc_route` and sysfs in the current runtime environment. Blocks briefly on local
/// stat/read; call only from a worker thread (e.g. resolve worker or Load thread).
pub fn probe_earc_route() -> EarcRouteStatus {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(mock) = earc_test_support::try_probe() {
        return mock;
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let meta = match std::fs::symlink_metadata(EARC_ROUTE_DEV) {
            Ok(m) => m,
            Err(e) => {
                return EarcRouteStatus::NodeInvalid(format!("{EARC_ROUTE_DEV} unavailable: {e}"));
            }
        };
        if !meta.file_type().is_char_device() {
            return EarcRouteStatus::NodeInvalid(format!("{EARC_ROUTE_DEV} is not a char device"));
        }
        let (major, minor) = linux_major_minor(meta.rdev());
        validate_earc_route_sysfs(std::path::Path::new("/sys"), major, minor)
    }
    #[cfg(not(target_os = "linux"))]
    {
        EarcRouteStatus::NodeInvalid("earc_route requires Linux webOS".into())
    }
}

static LOGGED_SANDBOX_ES_PARAMS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Probe `/dev/earc_route` once for a playback resolve, emitting actionable diagnostics when the
/// node is missing/invalid, module parameters disagree, or `es_*` cannot be read from the sandbox.
pub fn probe_earc_route_logged() -> bool {
    match probe_earc_route() {
        EarcRouteStatus::Ready { params_verified: true } => true,
        EarcRouteStatus::Ready { params_verified: false } => {
            if !LOGGED_SANDBOX_ES_PARAMS.swap(true, std::sync::atomic::Ordering::Relaxed) {
                plx_base::eventlog::log(
                    "receiver passthrough: es_* unverifiable from the app sandbox; proceeding with HBR",
                );
            }
            true
        }
        EarcRouteStatus::NodeInvalid(why) => {
            plx_base::eventlog::log(&format!(
                "receiver passthrough: HBR unavailable — {why} (install with `earc-route-hbr.sh install <app id>`; see README)"
            ));
            false
        }
        EarcRouteStatus::WrongParams { param, expected, actual } => {
            plx_base::eventlog::log(&format!(
                "receiver passthrough: HBR refused — earc_route {param}={actual} (expected {expected}; reload with es_ch=8 es_rate=192000 es_out=1)"
            ));
            false
        }
    }
}

/// The `earc_route` lease value, the app renderer's index + 1: LG plays an app on decoder 0 where
/// the sink is `lgaudiosink` (`ADEC0`, measured on webOS 11.2), on renderer 1 under `liblxa`.
#[cfg(any(target_os = "linux", test))]
fn lease_renderer(stack: crate::devcaps::AudioStack) -> &'static [u8] {
    if matches!(stack, crate::devcaps::AudioStack::LgAudioSink) { b"1" } else { b"2" }
}

/// Acquire a live `earc_route` HBR kernel lease by validating `/dev/earc_route`, opening it
/// without following symlinks, and writing [`lease_renderer`]. Dropping the returned `File` releases the lease.
pub fn hbr_lease() -> std::io::Result<std::fs::File> {
    match probe_earc_route() {
        EarcRouteStatus::Ready { .. } => {}
        EarcRouteStatus::NodeInvalid(why) => {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, why));
        }
        EarcRouteStatus::WrongParams { param, expected, actual } => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("earc_route {param}={actual}, expected {expected}"),
            ));
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::io::Write;
        use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(EARC_ROUTE_DEV)?;
        let meta = file.metadata()?;
        if !meta.file_type().is_char_device() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "earc_route fd is not a char device",
            ));
        }
        let (major, minor) = linux_major_minor(meta.rdev());
        match validate_earc_route_sysfs(std::path::Path::new("/sys"), major, minor) {
            EarcRouteStatus::Ready { .. } => {}
            EarcRouteStatus::NodeInvalid(why) => {
                return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, why));
            }
            EarcRouteStatus::WrongParams { param, expected, actual } => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("earc_route {param}={actual}, expected {expected}"),
                ));
            }
        }
        file.write_all(lease_renderer(crate::devcaps::audio_stack()))?;
        Ok(file)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "earc_route requires Linux webOS",
        ))
    }
}

/// Result of starting the active sound-output subscription (`start_watch`).
/// Fails closed: anything other than `Active(name)` refuses passthrough admission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchStart {
    /// Subscription confirmed active with this initial output name.
    Active(String),
    /// The bus or service explicitly refused the subscription.
    Refused,
    /// The watcher stopped or lost its bus connection before delivering an active output.
    Disconnected,
    /// No watcher on this platform/firmware, or the initial reply timed out.
    Unavailable,
}

/// Result of polling a running sound-output subscription (`poll_watch`).
/// Fails closed: `Refused` and `Disconnected` are distinct from `Unchanged`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchStatus {
    /// The active sound output changed to this name.
    Active(String),
    /// Subscription is still live and the active output has not changed.
    Unchanged,
    /// The service refused or sent an invalid/error notification on the subscription.
    Refused,
    /// No active subscription or the subscription worker terminated.
    Disconnected,
}

static NEXT_WATCH_TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Mint a unique non-zero token identifying one sound-output watch lifecycle.
pub fn next_watch_token() -> u64 {
    loop {
        let token = NEXT_WATCH_TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if token != 0 {
            return token;
        }
    }
}

/// Start watching the television's active sound output under `token` and wait (bounded, 300 ms)
/// for the initial confirmed output name. Blocks; must run on a worker thread (e.g. the resolve
/// worker). If `stop_watch(token)` or a newer `start_watch` supersedes `token` while waiting,
/// the started subscription is dropped immediately and `WatchStart::Unavailable` is returned.
pub fn start_watch(token: u64) -> WatchStart {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(mock) = watch_test_support::try_start(token) {
        return mock;
    }
    let _block = plx_base::task::assert_may_block(
        const { &plx_base::task::BlockingLabel::new("LS2 sound output watch") },
    );
    (super::services().sound.start_watch)(token)
}

/// Stop the active (or in-flight starting) sound-output subscription ONLY if it belongs to
/// `token`. Non-blocking; safe to call from the main thread; never affects a newer token's watch.
pub fn stop_watch(token: u64) {
    #[cfg(any(test, feature = "test-support"))]
    if watch_test_support::try_stop(token) {
        return;
    }
    (super::services().sound.stop_watch)(token)
}

/// Non-blocking poll of the running sound-output subscription.
pub fn poll_watch() -> WatchStatus {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(mock) = watch_test_support::try_poll() {
        return mock;
    }
    (super::services().sound.poll_watch)()
}

/// Whether the Feed backend's `KADP_AUDIO_FeedRenderer` interposer resolved `libkadaptor.so.2`.
pub fn kadp_feed_available() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(mock) = kadp_seam_test_support::try_available() {
        return mock;
    }
    (super::services().sound.hbr_carrier_available)()
}

#[cfg(any(test, feature = "test-support"))]
pub use earc_test_support::EarcRouteSpyGuard;
#[cfg(any(test, feature = "test-support"))]
pub use kadp_seam_test_support::KadpSeamSpyGuard;
#[cfg(any(test, feature = "test-support"))]
pub use watch_test_support::{PollMock, StartMock, WatchSpyGuard};

#[cfg(any(test, feature = "test-support"))]
mod kadp_seam_test_support {
    use std::sync::Mutex;

    static SPY: Mutex<Option<bool>> = Mutex::new(None);

    pub struct KadpSeamSpyGuard {
        _private: (),
    }

    impl KadpSeamSpyGuard {
        /// Override [`super::kadp_feed_available`] until dropped. Callers must hold
        /// `plx_base::testlock::serial()`.
        pub fn install(available: bool) -> Self {
            *SPY.lock().unwrap_or_else(|e| e.into_inner()) = Some(available);
            Self { _private: () }
        }
    }

    impl Drop for KadpSeamSpyGuard {
        fn drop(&mut self) {
            *SPY.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }

    pub(super) fn try_available() -> Option<bool> {
        *SPY.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(any(test, feature = "test-support"))]
mod earc_test_support {
    use super::EarcRouteStatus;
    use std::sync::Mutex;

    static SPY: Mutex<Option<EarcRouteStatus>> = Mutex::new(None);

    pub struct EarcRouteSpyGuard {
        _private: (),
    }

    impl EarcRouteSpyGuard {
        /// Override [`super::probe_earc_route`] until dropped. Callers must hold
        /// `plx_base::testlock::serial()`.
        pub fn install(status: EarcRouteStatus) -> Self {
            *SPY.lock().unwrap_or_else(|e| e.into_inner()) = Some(status);
            Self { _private: () }
        }
    }

    impl Drop for EarcRouteSpyGuard {
        fn drop(&mut self) {
            *SPY.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }

    pub(super) fn try_probe() -> Option<EarcRouteStatus> {
        SPY.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[cfg(any(test, feature = "test-support"))]
mod watch_test_support {
    use super::{WatchStart, WatchStatus};
    use std::sync::Mutex;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum StartMock {
        Active(&'static str),
        Refused,
        Disconnected,
        Unavailable,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum PollMock {
        Active(&'static str),
        Unchanged,
        Refused,
        Disconnected,
    }

    struct SpyState {
        start: StartMock,
        poll: PollMock,
        high_water: u64,
        active_token: Option<u64>,
        starts: u32,
        stops: u32,
        stale_stops: u32,
    }

    static SPY: Mutex<Option<SpyState>> = Mutex::new(None);

    pub struct WatchSpyGuard {
        _private: (),
    }

    impl WatchSpyGuard {
        /// Intercept [`super::start_watch`], [`super::stop_watch`], and [`super::poll_watch`]
        /// until this guard drops. Enforces the same single-mutex token ownership as the webOS
        /// backend (`sound_watch`). Callers must hold `plx_base::testlock::serial()`.
        pub fn install(start: StartMock, poll: PollMock) -> Self {
            *SPY.lock().unwrap_or_else(|e| e.into_inner()) = Some(SpyState {
                start,
                poll,
                high_water: 0,
                active_token: None,
                starts: 0,
                stops: 0,
                stale_stops: 0,
            });
            Self { _private: () }
        }

        pub fn set_poll(&self, poll: PollMock) {
            if let Some(s) = SPY.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                s.poll = poll;
            }
        }

        pub fn counts(&self) -> (u32, u32) {
            SPY.lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map_or((0, 0), |s| (s.starts, s.stops))
        }

        pub fn active_token(&self) -> Option<u64> {
            SPY.lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .and_then(|s| s.active_token)
        }

        pub fn stale_stops(&self) -> u32 {
            SPY.lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map_or(0, |s| s.stale_stops)
        }
    }

    impl Drop for WatchSpyGuard {
        fn drop(&mut self) {
            *SPY.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }

    pub(super) fn try_start(token: u64) -> Option<WatchStart> {
        let mut g = SPY.lock().unwrap_or_else(|e| e.into_inner());
        let s = g.as_mut()?;
        if token == 0 || token <= s.high_water {
            return Some(WatchStart::Unavailable);
        }
        s.starts += 1;
        s.high_water = token;
        let reply = match s.start {
            StartMock::Active(o) => {
                s.active_token = Some(token);
                WatchStart::Active(o.to_string())
            }
            StartMock::Refused => {
                s.active_token = None;
                WatchStart::Refused
            }
            StartMock::Disconnected => {
                s.active_token = None;
                WatchStart::Disconnected
            }
            StartMock::Unavailable => {
                s.active_token = None;
                WatchStart::Unavailable
            }
        };
        Some(reply)
    }

    pub(super) fn try_stop(token: u64) -> bool {
        let mut g = SPY.lock().unwrap_or_else(|e| e.into_inner());
        let Some(s) = g.as_mut() else { return false };
        if token == 0 {
            s.stale_stops += 1;
            return true;
        }
        let pre_cancel = token > s.high_water;
        if pre_cancel {
            s.high_water = token;
        }
        let matched_active = s.active_token == Some(token);
        if matched_active {
            s.active_token = None;
        }
        if matched_active || pre_cancel {
            s.stops += 1;
        } else {
            s.stale_stops += 1;
        }
        true
    }

    pub(super) fn try_poll() -> Option<WatchStatus> {
        let g = SPY.lock().unwrap_or_else(|e| e.into_inner());
        let s = g.as_ref()?;
        Some(match s.poll {
            PollMock::Active(o) => WatchStatus::Active(o.to_string()),
            PollMock::Unchanged => WatchStatus::Unchanged,
            PollMock::Refused => WatchStatus::Refused,
            PollMock::Disconnected => WatchStatus::Disconnected,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devcaps::AudioStack;

    #[test]
    fn the_verified_replies_name_their_output() {
        let speaker = r#"{"category":"sound","method":"getSystemSettings","settings":{"soundOutput":"tv_speaker"},"returnValue":true}"#;
        let headphones = r#"{"category":"sound","method":"getSystemSettings","settings":{"soundOutput":"bt_soundbar"},"returnValue":true}"#;
        assert_eq!(parse_output(speaker).as_deref(), Some("tv_speaker"));
        assert_eq!(parse_output(headphones).as_deref(), Some("bt_soundbar"));
    }

    #[test]
    fn active_output_reply_parses_top_level_sound_output() {
        let arc = r#"{"returnValue":true,"soundOutput":"external_arc"}"#;
        let arc_last = r#"{"returnValue":true,"soundOutput":"external_arc_bno","lastSoundOutput":"tv_speaker"}"#;
        let sound_sync = r#"{"returnValue":true,"soundOutput":"lgSoundSync","lastSoundOutput":"tv_speaker"}"#;
        let refused = r#"{"returnValue":false,"errorText":"denied"}"#;
        let settings_shape = r#"{"settings":{"soundOutput":"external_arc"},"returnValue":true}"#;
        assert_eq!(parse_active_output(arc).as_deref(), Some("external_arc"));
        assert_eq!(parse_active_output(arc_last).as_deref(), Some("external_arc_bno"));
        assert_eq!(parse_active_output(sound_sync).as_deref(), Some("lgSoundSync"));
        assert_eq!(parse_active_output(refused), None);
        assert_eq!(parse_active_output(settings_shape), None);
        assert!(reply_refused(refused));
        assert!(!reply_refused(arc));
        assert!(!reply_refused("not json"));
    }

    #[test]
    fn receiver_and_arc_predicates_match_firmware_vocabulary() {
        for name in ["external_arc", "external_arc_bno", "external_arc_sound_alive", "external_arc_sound_mode_sync"] {
            assert!(arc_output(name), "{name} should be arc");
            assert!(receiver_output(name), "{name} should be receiver");
        }
        assert!(!arc_output("external_optical"));
        assert!(receiver_output("external_optical"));
        assert!(!arc_output("lgSoundSync"));
        assert!(receiver_output("lgSoundSync"));
        for non_receiver in [
            "tv_speaker",
            "tv_speaker_optical_arc",
            "tv_speaker_bluetooth",
            "external_arcade",
            "bt_soundbar",
            "lineout",
            "headphone",
            "",
        ] {
            assert!(!arc_output(non_receiver), "{non_receiver} must not be arc");
            assert!(!receiver_output(non_receiver), "{non_receiver} must not be receiver");
        }
    }

    #[test]
    fn the_lease_names_the_renderer_of_the_audio_stack() {
        assert_eq!(super::lease_renderer(AudioStack::Liblxa), b"2");
        assert_eq!(super::lease_renderer(AudioStack::LgAudioSink), b"1");
    }

    #[test]
    fn a_truehd_only_offer_never_admits_dts() {
        let offer = ReceiverOffer::TrueHdHbr;
        assert!(offer.is_offered() && offer.supports_hbr());
        assert!(!offer.supports_dts_core() && !offer.supports_hbr_dts());
        let active = offer.admission(true);
        assert!(active.hbr && !active.hbr_dts && !active.dts_core);
        assert_eq!(offer.admission(false), crate::devcaps::ReceiverAdmission::NONE);
    }

    #[test]
    fn offer_gates_dts_core_on_webos_5_and_hbr_on_webos_6_liblxa_arm() {
        assert_eq!(offer(AudioStack::Liblxa, 5, true, false), ReceiverOffer::DtsCore);
        assert_eq!(offer(AudioStack::Liblxa, 6, true, false), ReceiverOffer::DtsCoreAndHbr);
        assert!(ReceiverOffer::DtsCore.supports_dts_core());
        assert!(!ReceiverOffer::DtsCore.supports_hbr());
        assert!(ReceiverOffer::DtsCoreAndHbr.supports_dts_core());
        assert!(ReceiverOffer::DtsCoreAndHbr.supports_hbr());
        assert_eq!(offer(AudioStack::Liblxa, 4, true, false), ReceiverOffer::None);
        assert_eq!(offer(AudioStack::Liblxa, 7, true, false), ReceiverOffer::None);
        assert_eq!(offer(AudioStack::Liblxa, 8, true, false), ReceiverOffer::None);
        assert_eq!(offer(AudioStack::Liblxa, 5, false, false), ReceiverOffer::None);
        assert_eq!(offer(AudioStack::Liblxa, 6, false, false), ReceiverOffer::None);
        assert_eq!(offer(AudioStack::LgAudioSink, 6, true, false), ReceiverOffer::None);
        assert_eq!(offer(AudioStack::LgAudioSink, 11, true, true), ReceiverOffer::TrueHdHbr);
        assert_eq!(offer(AudioStack::LgAudioSink, 11, true, false), ReceiverOffer::None, "no node, no offer");
        assert_eq!(offer(AudioStack::LgAudioSink, 11, false, true), ReceiverOffer::None);
        assert_eq!(offer(AudioStack::LgAudioSink, 10, true, true), ReceiverOffer::None, "measured on 11.2 only");
        assert_eq!(offer(AudioStack::Liblxa, 5, true, true), ReceiverOffer::DtsCore);
        assert_eq!(offer(AudioStack::AudioSinkNew, 5, true, false), ReceiverOffer::None);
        assert_eq!(offer(AudioStack::Unknown, 6, true, false), ReceiverOffer::None);
    }

    #[test]
    fn earc_route_sysfs_validation_covers_both_jails_and_module_params() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let mk_root = |label: &str| {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "plx-earc-sysfs-{}-{n}-{label}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        };

        // 1. Dev Mode jail: /sys/dev/char/10:53/uevent present, /sys/module absent -> Ready(unverified)
        let root = mk_root("devmode");
        let char_dir = root.join("dev/char/10:53");
        std::fs::create_dir_all(&char_dir).unwrap();
        std::fs::write(char_dir.join("uevent"), "MAJOR=10\nMINOR=53\nDEVNAME=earc_route\n").unwrap();
        assert_eq!(
            validate_earc_route_sysfs(&root, 10, 53),
            EarcRouteStatus::Ready { params_verified: false }
        );
        // Wrong DEVNAME under /sys/dev/char fails closed even if misc path exists.
        std::fs::write(char_dir.join("uevent"), "MAJOR=10\nMINOR=53\nDEVNAME=null\n").unwrap();
        assert!(matches!(
            validate_earc_route_sysfs(&root, 10, 53),
            EarcRouteStatus::NodeInvalid(_)
        ));
        let _ = std::fs::remove_dir_all(&root);

        // 2. Homebrew jail: /sys/dev missing, /sys/devices/virtual/misc/earc_route/{dev,uevent} present.
        let root = mk_root("hbjail");
        let misc_dir = root.join("devices/virtual/misc/earc_route");
        std::fs::create_dir_all(&misc_dir).unwrap();
        std::fs::write(misc_dir.join("dev"), "10:53\n").unwrap();
        std::fs::write(misc_dir.join("uevent"), "MAJOR=10\nMINOR=53\nDEVNAME=earc_route\n").unwrap();
        assert_eq!(
            validate_earc_route_sysfs(&root, 10, 53),
            EarcRouteStatus::Ready { params_verified: false }
        );
        // Minor mismatch refuses.
        assert!(matches!(
            validate_earc_route_sysfs(&root, 10, 54),
            EarcRouteStatus::NodeInvalid(_)
        ));

        // 3. Module params positively read: exact 8/192000/1 -> verified; wrong value -> WrongParams.
        let params = root.join("module/earc_route/parameters");
        std::fs::create_dir_all(&params).unwrap();
        std::fs::write(params.join("es_ch"), "8\n").unwrap();
        std::fs::write(params.join("es_rate"), "192000\n").unwrap();
        std::fs::write(params.join("es_out"), "1\n").unwrap();
        assert_eq!(
            validate_earc_route_sysfs(&root, 10, 53),
            EarcRouteStatus::Ready { params_verified: true }
        );
        std::fs::write(params.join("es_rate"), "48000\n").unwrap();
        assert_eq!(
            validate_earc_route_sysfs(&root, 10, 53),
            EarcRouteStatus::WrongParams {
                param: "es_rate",
                expected: "192000",
                actual: "48000".into(),
            }
        );
        let _ = std::fs::remove_dir_all(&root);

        // 4. Empty sysfs fails closed.
        let root = mk_root("empty");
        assert!(matches!(
            validate_earc_route_sysfs(&root, 10, 53),
            EarcRouteStatus::NodeInvalid(_)
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_reply_that_is_not_an_answer_names_nothing() {
        for (why, raw) in [
            ("no key", r#"{"category":"sound","settings":{},"returnValue":true}"#),
            ("no settings", r#"{"returnValue":true}"#),
            ("refused", r#"{"returnValue":false,"errorText":"denied"}"#),
            ("refused with a value", r#"{"settings":{"soundOutput":"tv_speaker"},"returnValue":false}"#),
            ("no returnValue", r#"{"settings":{"soundOutput":"tv_speaker"}}"#),
            ("not a string", r#"{"settings":{"soundOutput":3},"returnValue":true}"#),
            ("empty", r#"{"settings":{"soundOutput":""},"returnValue":true}"#),
            ("garbage", "not json at all"),
            ("empty body", ""),
            ("an array", "[1,2]"),
        ] {
            assert_eq!(parse_output(raw), None, "{why}");
        }
    }

    #[test]
    fn a_name_that_could_not_be_an_output_is_refused() {
        let wrap = |name: &str| format!(r#"{{"settings":{{"soundOutput":"{name}"}},"returnValue":true}}"#);
        assert_eq!(parse_output(&wrap("external_arc")).as_deref(), Some("external_arc"));
        assert_eq!(parse_output(&wrap("tv speaker")), None, "a space");
        assert_eq!(parse_output(&wrap("lgSoundSync")).as_deref(), Some("lgSoundSync"), "the firmware's one camelCase name");
        assert_eq!(parse_output(&wrap("tv-speaker")), None, "a hyphen");
        assert_eq!(parse_output(&wrap(&"a".repeat(33))), None, "longer than any output name");
        assert_eq!(parse_output(&wrap(&"a".repeat(32))).as_deref(), Some(&*"a".repeat(32)));
    }

    #[test]
    fn off_device_no_bus_is_touched() {
        assert_eq!(output(), None);
        assert_eq!(start_watch(1), WatchStart::Unavailable);
        assert_eq!(poll_watch(), WatchStatus::Disconnected);
        stop_watch(1);
    }

    #[test]
    fn linux_major_minor_decodes_misc_and_extended_dev_t() {
        assert_eq!(linux_major_minor((10u64 << 8) | 53), (10, 53));
        let ext = (300u64 & 0xff)
            | ((4097u64 & 0xfff) << 8)
            | ((300u64 & !0xff) << 12)
            | ((4097u64 & !0xfff) << 32);
        assert_eq!(linux_major_minor(ext), (4097, 300));
    }
}
