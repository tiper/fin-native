//! Active sound-output subscription for receiver passthrough on webOS.
//!
//! On webOS 5 and 6, subscribes to `luna://com.webos.service.audio/getSoundOutput` (`{"subscribe":true}`),
//! which reports the television's active audio output (and notifies when an AVR powers off or the
//! viewer switches to TV speakers).
//!
//! On webOS < 5 (the W19H 4.10.2 dev set lacks `getSoundOutput`), `getSystemSettings` reports the
//! *configured* output rather than the active output, so subscribing to it is compiled ONLY under
//! `devtriggers` for the W19H verification rig and never used on webOS 5/6 or release builds.
//!
//! Gated out of `hosted-entry` (LG Store / webOS 26), where receiver passthrough is not offered.

use plx_os::tv::sound::{receiver_output, reply_refused, WatchStart, WatchStatus};
use std::collections::VecDeque;
use std::sync::Mutex;

/// Maximum unseen LS2 notifications buffered between frame polls before failing closed.
pub(crate) const MAX_PENDING_MESSAGES: usize = 32;

/// Why starting an LS2 subscription did not yield an initial reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubFail {
    /// Registration or `LSCall` failed before any reply could arrive.
    Setup,
    /// The worker exited or could not be spawned before delivering an initial reply.
    Disconnected,
    /// The initial-reply budget elapsed without a message.
    Timeout,
}

/// Non-blocking poll result from an LS2 subscription queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SubPoll {
    /// The oldest unseen notification since `start` or the previous `Message`.
    Message(String),
    /// Subscription is still running and no unseen notification is queued.
    Idle,
    /// The subscription worker terminated or overflowed its bounded queue (fail closed).
    Closed,
}

/// Ordered, fail-closed notification slot shared between the LS2 worker thread and main-thread poll.
///
/// Unlike a single latest-value cell, every post-initial notification is queued in FIFO order so a
/// transient unsafe output (`external_optical -> tv_speaker -> external_optical`) or revocation
/// followed by a safe message is never overwritten before `poll()` observes it. If more than
/// [`MAX_PENDING_MESSAGES`] arrive unpolled, the slot fails closed (`SubPoll::Closed`).
pub(crate) struct SubscriptionSlot {
    pub(crate) initial: Option<Result<String, SubFail>>,
    saw_initial: bool,
    pending: VecDeque<String>,
    overflowed: bool,
    pub(crate) closed: bool,
}

impl SubscriptionSlot {
    pub(crate) fn new() -> Self {
        Self {
            initial: None,
            saw_initial: false,
            pending: VecDeque::new(),
            overflowed: false,
            closed: false,
        }
    }

    /// Record an incoming message from the LS2 callback. Returns `true` when this message supplied
    /// the initial reply so callers can wake the starter's condvar.
    pub(crate) fn push_message(&mut self, text: String) -> bool {
        if !self.saw_initial {
            self.saw_initial = true;
            self.initial = Some(Ok(text));
            return true;
        }
        if self.overflowed {
            return false;
        }
        if self.pending.len() >= MAX_PENDING_MESSAGES {
            self.overflowed = true;
            self.pending.clear();
            return false;
        }
        self.pending.push_back(text);
        false
    }

    /// Record terminal setup/disconnect failure on the worker thread.
    pub(crate) fn finish_with_error(&mut self, err: SubFail) {
        if !self.saw_initial {
            self.saw_initial = true;
            self.initial = Some(Err(err));
        }
        self.closed = true;
    }

    /// Non-blocking FIFO pop of the next unseen notification (or fail-closed `Closed`).
    pub(crate) fn poll(&mut self) -> SubPoll {
        if self.overflowed {
            return SubPoll::Closed;
        }
        if let Some(msg) = self.pending.pop_front() {
            return SubPoll::Message(msg);
        }
        if self.closed {
            return SubPoll::Closed;
        }
        SubPoll::Idle
    }
}

trait SubSource {
    fn poll(&self) -> SubPoll;
}

struct ActiveEntry<S> {
    token: u64,
    sub: S,
    parser: fn(&str) -> Option<String>,
    last_output: String,
}

struct WatchInner<S> {
    high_water: u64,
    starting_token: Option<u64>,
    active: Option<ActiveEntry<S>>,
}

/// Single-mutex owner of the active sound-output watch and its monotonic ownership token.
///
/// The mutex is NEVER held across blocking LS2 startup:
/// - `begin_start(token)` rejects any stale or already-cancelled token (`token == 0 || token <= high_water`)
///   without touching the live watch or calling LS2; otherwise it advances `high_water = token`,
///   records `starting_token = Some(token)`, and drops any older handle outside the lock.
/// - Blocking LS2 startup runs unlocked.
/// - `finish_start(token, ...)` installs the handle ONLY if `high_water == token && starting_token == Some(token)`
///   (otherwise dropping the newly started handle immediately outside the lock).
/// - `stop(token)` advances `high_water` if `token > high_water` (so a not-yet-entered `start(token)`
///   will be rejected), clears `starting_token` if it matches `token`, and drops `active` ONLY if
///   `active.token == token` (never touching a handle owned by another token).
struct WatchSlot<S> {
    inner: Mutex<WatchInner<S>>,
}

impl<S> WatchSlot<S> {
    const fn new() -> Self {
        Self {
            inner: Mutex::new(WatchInner {
                high_water: 0,
                starting_token: None,
                active: None,
            }),
        }
    }

    /// Claim ownership for `token` ahead of blocking LS2 startup. Returns `false` if `token` is
    /// zero, stale (`<= high_water`), or already cancelled by an earlier `stop(token)`.
    fn begin_start(&self, token: u64) -> bool {
        let prev = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if token == 0 || token <= guard.high_water {
                return false;
            }
            guard.high_water = token;
            guard.starting_token = Some(token);
            guard.active.take()
        };
        drop(prev);
        true
    }

    fn fail_start(&self, token: u64) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if guard.starting_token == Some(token) {
            guard.starting_token = None;
        }
    }

    fn finish_start(
        &self,
        token: u64,
        sub: S,
        parser: fn(&str) -> Option<String>,
        first_raw: &str,
        elapsed_ms: u128,
    ) -> WatchStart {
        let Some(name) = parser(first_raw) else {
            self.fail_start(token);
            drop(sub);
            if reply_refused(first_raw) {
                plx_base::eventlog::log(&format!(
                    "sound watch: subscription refused ({elapsed_ms}ms)"
                ));
                return WatchStart::Refused;
            }
            plx_base::eventlog::log(&format!(
                "sound watch: initial reply unreadable ({elapsed_ms}ms)"
            ));
            return WatchStart::Unavailable;
        };

        let rejected = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if guard.high_water == token && guard.starting_token == Some(token) {
                guard.starting_token = None;
                guard.active = Some(ActiveEntry {
                    token,
                    sub,
                    parser,
                    last_output: name.clone(),
                });
                None
            } else {
                Some(sub)
            }
        };
        if let Some(sub) = rejected {
            drop(sub);
            plx_base::eventlog::log(&format!(
                "sound watch: token {token} cancelled or superseded during start ({elapsed_ms}ms)"
            ));
            return WatchStart::Unavailable;
        }
        plx_base::eventlog::log(&format!("sound watch: active output {name} ({elapsed_ms}ms)"));
        WatchStart::Active(name)
    }

    fn stop(&self, token: u64) {
        if token == 0 {
            return;
        }
        let dropped = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if token > guard.high_water {
                guard.high_water = token;
            }
            if guard.starting_token == Some(token) {
                guard.starting_token = None;
            }
            if guard.active.as_ref().is_some_and(|a| a.token == token) {
                guard.active.take()
            } else {
                None
            }
        };
        drop(dropped);
    }

    fn poll(&self) -> WatchStatus
    where
        S: SubSource,
    {
        let mut dropped = None;
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let Some(active) = guard.active.as_mut() else {
                return WatchStatus::Disconnected;
            };
            let mut last_safe_change: Option<String> = None;
            loop {
                match active.sub.poll() {
                    SubPoll::Idle => {
                        break last_safe_change
                            .map_or(WatchStatus::Unchanged, WatchStatus::Active);
                    }
                    SubPoll::Closed => {
                        dropped = guard.active.take();
                        break WatchStatus::Disconnected;
                    }
                    SubPoll::Message(raw) => match (active.parser)(&raw) {
                        Some(name) => {
                            if !receiver_output(&name) {
                                plx_base::eventlog::log(&format!(
                                    "sound watch: unsafe output change {} -> {name}",
                                    active.last_output
                                ));
                                active.last_output = name.clone();
                                break WatchStatus::Active(name);
                            }
                            if name != active.last_output {
                                plx_base::eventlog::log(&format!(
                                    "sound watch: output changed {} -> {name}",
                                    active.last_output
                                ));
                                active.last_output = name.clone();
                                last_safe_change = Some(name);
                            }
                        }
                        None => {
                            plx_base::eventlog::log(if reply_refused(&raw) {
                                "sound watch: subscription revoked"
                            } else {
                                "sound watch: notification unreadable — failing closed"
                            });
                            dropped = guard.active.take();
                            break WatchStatus::Refused;
                        }
                    },
                }
            }
        };
        drop(dropped);
        status
    }
}

#[cfg(not(test))]
mod live {
    use super::{SubFail, SubPoll, SubSource, WatchSlot, WatchStart, WatchStatus};
    use crate::webos::ls2::subscription::Subscription;
    use plx_os::tv::sound::parse_active_output;
    use std::time::{Duration, Instant};

    const FIRST_REPLY_BUDGET: Duration = Duration::from_millis(300);

    impl SubSource for Subscription {
        fn poll(&self) -> SubPoll {
            Subscription::poll(self)
        }
    }

    static WATCH: WatchSlot<Subscription> = WatchSlot::new();

    pub(super) fn start(token: u64) -> WatchStart {
        if !WATCH.begin_start(token) {
            return WatchStart::Unavailable;
        }
        let major = plx_os::tv::device::info().major;
        let Some((uri, payload, parser)) = watch_target(major) else {
            WATCH.fail_start(token);
            return WatchStart::Unavailable;
        };
        let started = Instant::now();
        let started_sub = Subscription::start(
            uri,
            payload,
            FIRST_REPLY_BUDGET,
            #[cfg(feature = "devtriggers")]
            Some("soundwatch-drop"),
        );
        match started_sub {
            Ok((sub, first_raw)) => {
                WATCH.finish_start(token, sub, parser, &first_raw, started.elapsed().as_millis())
            }
            Err(SubFail::Setup) => {
                WATCH.fail_start(token);
                plx_base::eventlog::log("sound watch: LS2 setup refused");
                WatchStart::Refused
            }
            Err(SubFail::Disconnected) => {
                WATCH.fail_start(token);
                plx_base::eventlog::log("sound watch: worker disconnected before initial reply");
                WatchStart::Disconnected
            }
            Err(SubFail::Timeout) => {
                WATCH.fail_start(token);
                plx_base::eventlog::log(&format!(
                    "sound watch: timed out after {}ms",
                    started.elapsed().as_millis()
                ));
                WatchStart::Unavailable
            }
        }
    }

    pub(super) fn stop(token: u64) {
        WATCH.stop(token);
    }

    pub(super) fn poll() -> WatchStatus {
        WATCH.poll()
    }

    fn watch_target(major: u32) -> Option<(&'static str, &'static str, fn(&str) -> Option<String>)> {
        if major >= 5 {
            Some((
                "luna://com.webos.service.audio/getSoundOutput",
                r#"{"subscribe":true}"#,
                parse_active_output,
            ))
        } else {
            #[cfg(feature = "devtriggers")]
            {
                Some((
                    "luna://com.webos.settingsservice/getSystemSettings",
                    r#"{"category":"sound","keys":["soundOutput"],"subscribe":true}"#,
                    plx_os::tv::sound::parse_output,
                ))
            }
            #[cfg(not(feature = "devtriggers"))]
            {
                None
            }
        }
    }
}

#[cfg(not(test))]
pub fn start(token: u64) -> WatchStart {
    live::start(token)
}

#[cfg(test)]
pub fn start(_token: u64) -> WatchStart {
    WatchStart::Unavailable
}

#[cfg(not(test))]
pub fn stop(token: u64) {
    live::stop(token);
}

#[cfg(test)]
pub fn stop(_token: u64) {}

#[cfg(not(test))]
pub fn poll() -> WatchStatus {
    live::poll()
}

#[cfg(test)]
pub fn poll() -> WatchStatus {
    WatchStatus::Disconnected
}

#[cfg(test)]
mod tests {
    use super::*;
    use plx_os::tv::sound::parse_active_output;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct FakeSub {
        slot: Arc<Mutex<SubscriptionSlot>>,
        drops: Arc<AtomicUsize>,
    }

    impl FakeSub {
        fn new(drops: Arc<AtomicUsize>) -> (Self, Arc<Mutex<SubscriptionSlot>>) {
            let slot = Arc::new(Mutex::new(SubscriptionSlot::new()));
            let _ = slot.lock().unwrap().push_message(
                r#"{"returnValue":true,"soundOutput":"external_optical"}"#.into(),
            );
            (Self { slot: Arc::clone(&slot), drops }, slot)
        }
    }

    impl SubSource for FakeSub {
        fn poll(&self) -> SubPoll {
            self.slot.lock().unwrap().poll()
        }
    }

    impl Drop for FakeSub {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn active_json(name: &str) -> String {
        format!(r#"{{"returnValue":true,"soundOutput":"{name}"}}"#)
    }

    #[test]
    fn subscription_slot_preserves_fifo_order_and_fails_closed_on_overflow() {
        let mut slot = SubscriptionSlot::new();
        assert!(slot.push_message(active_json("external_optical")));
        assert_eq!(slot.initial.take(), Some(Ok(active_json("external_optical"))));
        assert_eq!(slot.poll(), SubPoll::Idle);

        // Safe -> unsafe -> safe between two polls: FIFO preserves unsafe before safe.
        assert!(!slot.push_message(active_json("tv_speaker")));
        assert!(!slot.push_message(active_json("external_optical")));
        assert_eq!(slot.poll(), SubPoll::Message(active_json("tv_speaker")));
        assert_eq!(slot.poll(), SubPoll::Message(active_json("external_optical")));
        assert_eq!(slot.poll(), SubPoll::Idle);

        // Exceeding MAX_PENDING_MESSAGES fails closed instead of silently dropping notifications.
        for _ in 0..=MAX_PENDING_MESSAGES {
            assert!(!slot.push_message(active_json("external_arc")));
        }
        assert_eq!(slot.poll(), SubPoll::Closed);

        // `finish_with_error` latches initial failure and closes the slot.
        for err in [SubFail::Setup, SubFail::Disconnected, SubFail::Timeout] {
            let mut failed = SubscriptionSlot::new();
            failed.finish_with_error(err);
            assert_eq!(failed.initial.take(), Some(Err(err)));
            assert_eq!(failed.poll(), SubPoll::Closed);
        }
    }

    #[test]
    fn poll_never_loses_transient_unsafe_output_or_refusal_before_safe_output() {
        let watch = WatchSlot::<FakeSub>::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let (sub, slot) = FakeSub::new(Arc::clone(&drops));
        watch.begin_start(1);
        assert_eq!(
            watch.finish_start(1, sub, parse_active_output, &active_json("external_optical"), 1),
            WatchStart::Active("external_optical".into())
        );

        // external_optical -> tv_speaker -> external_optical between two polls must still report tv_speaker.
        {
            let mut g = slot.lock().unwrap();
            g.push_message(active_json("tv_speaker"));
            g.push_message(active_json("external_optical"));
        }
        assert_eq!(watch.poll(), WatchStatus::Active("tv_speaker".into()));

        // external_arc -> tv_speaker in one batch reports tv_speaker on that same poll.
        {
            let mut g = slot.lock().unwrap();
            g.push_message(active_json("external_arc"));
            g.push_message(active_json("tv_speaker"));
        }
        assert_eq!(watch.poll(), WatchStatus::Active("tv_speaker".into()));

        // Refusal followed by a safe message fails closed immediately and drops the subscription.
        {
            let mut g = slot.lock().unwrap();
            g.push_message(r#"{"returnValue":false,"errorText":"denied"}"#.into());
            g.push_message(active_json("external_arc"));
        }
        assert_eq!(watch.poll(), WatchStatus::Refused);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(watch.poll(), WatchStatus::Disconnected);
    }

    #[test]
    fn cancel_during_start_drops_handle_immediately_and_stale_stop_never_clobbers_newer_watch() {
        let watch = WatchSlot::<FakeSub>::new();
        let drops1 = Arc::new(AtomicUsize::new(0));
        let drops2 = Arc::new(AtomicUsize::new(0));
        let drops3 = Arc::new(AtomicUsize::new(0));

        // Race 1: stop(token1) arrives while token1's blocking Subscription::start is in flight.
        watch.begin_start(1);
        watch.stop(1);
        let (sub1, _) = FakeSub::new(Arc::clone(&drops1));
        assert_eq!(
            watch.finish_start(1, sub1, parse_active_output, &active_json("external_arc"), 5),
            WatchStart::Unavailable
        );
        assert_eq!(drops1.load(Ordering::SeqCst), 1, "cancelled start must immediately drop handle");
        assert_eq!(watch.poll(), WatchStatus::Disconnected);

        // Race 2: token2 starts and finishes while token3 is also starting, then stale finish(token2)
        // or stale stop(token2) cannot touch token3's live watch.
        watch.begin_start(2);
        watch.begin_start(3);
        let (sub3, _slot3) = FakeSub::new(Arc::clone(&drops3));
        assert_eq!(
            watch.finish_start(3, sub3, parse_active_output, &active_json("external_arc"), 2),
            WatchStart::Active("external_arc".into())
        );
        // Stale worker 2 finishes late: must drop sub2 immediately and keep token 3 live.
        let (sub2, _) = FakeSub::new(Arc::clone(&drops2));
        assert_eq!(
            watch.finish_start(2, sub2, parse_active_output, &active_json("external_optical"), 10),
            WatchStart::Unavailable
        );
        assert_eq!(drops2.load(Ordering::SeqCst), 1);
        assert_eq!(drops3.load(Ordering::SeqCst), 0);
        assert_eq!(watch.poll(), WatchStatus::Unchanged);

        // Late stop(2) must not touch token 3's live watch.
        watch.stop(2);
        assert_eq!(drops3.load(Ordering::SeqCst), 0);
        assert_eq!(watch.poll(), WatchStatus::Unchanged);

        // Stopping token 3 releases it cleanly.
        watch.stop(3);
        assert_eq!(drops3.load(Ordering::SeqCst), 1);
        assert_eq!(watch.poll(), WatchStatus::Disconnected);
    }

    #[test]
    fn stale_older_start_and_pre_cancelled_newer_start_preserve_live_watch() {
        let watch = WatchSlot::<FakeSub>::new();
        let drops2 = Arc::new(AtomicUsize::new(0));

        // Token 2 starts and installs cleanly.
        assert!(watch.begin_start(2));
        let (sub2, _) = FakeSub::new(Arc::clone(&drops2));
        assert_eq!(
            watch.finish_start(2, sub2, parse_active_output, &active_json("external_arc"), 1),
            WatchStart::Active("external_arc".into())
        );

        // (a) Stale older worker calling begin_start(1) after token 2 is rejected without touching watch 2.
        assert!(!watch.begin_start(1), "stale token <= high_water must be rejected before LS2");
        assert!(!watch.begin_start(0), "zero token must always be rejected");
        assert_eq!(drops2.load(Ordering::SeqCst), 0);
        assert_eq!(watch.poll(), WatchStatus::Unchanged);

        // (b) Pre-cancelling token 3 via stop(3) BEFORE begin_start(3) arrives rejects token 3
        //     without disturbing watch 2.
        watch.stop(3);
        assert_eq!(drops2.load(Ordering::SeqCst), 0, "stop(3) must not touch watch 2");
        assert_eq!(watch.poll(), WatchStatus::Unchanged);
        assert!(!watch.begin_start(3), "pre-cancelled token 3 must be rejected when it arrives");
        assert_eq!(drops2.load(Ordering::SeqCst), 0);
        assert_eq!(watch.poll(), WatchStatus::Unchanged);

        watch.stop(2);
        assert_eq!(drops2.load(Ordering::SeqCst), 1);
        assert_eq!(watch.poll(), WatchStatus::Disconnected);
    }
}
