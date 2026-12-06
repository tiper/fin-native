//! One playback attempt's periodic PMS reporter. The adapter owns this resource; the backend
//! publishes normalized content-time samples to it. The worker never reads SHARED, TX, FEED_SHARED, FEED_TX or an
//! Engine, and the existing route lease still rejects a retired or hybrid projection.
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::route::{RouteStartAttempt, TimelineLease};

const REPORT_INTERVAL: Duration = Duration::from_secs(10);
const URGENT_DEBOUNCE: Duration = Duration::from_millis(500);
const SUPPRESSED_RETRY: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct TimelineSnapshot {
    pub state: plx_plex::plex::TimelineState,
    pub time_ms: i64,
    pub duration_ms: i64,
}

impl TimelineSnapshot {
    /// Backend clocks are nanoseconds. A missing duration is not a reportable sample.
    pub fn from_content_ns(time_ns: i64, duration_ns: i64, paused: bool) -> Option<Self> {
        (duration_ns > 0).then_some(Self {
            state: if paused { plx_plex::plex::TimelineState::Paused } else { plx_plex::plex::TimelineState::Playing },
            time_ms: time_ns / 1_000_000,
            duration_ms: duration_ns / 1_000_000,
        })
    }

    pub fn from_feed(readout: &super::readout::PlayerReadout, duration_ns: i64, live: bool, viewer_paused: bool) -> Option<Self> {
        if readout.unconfirmed_seek_target().is_some() {
            return None;
        }
        if live {
            return Some(Self { state: plx_plex::plex::TimelineState::Playing,
                time_ms: readout.raw().playpos_ns / 1_000_000, duration_ms: 0 });
        }
        Self::from_content_ns(readout.raw().playpos_ns, duration_ns, viewer_paused)
    }
}

struct MailboxState {
    stopped: bool,
    latest: Option<TimelineSnapshot>,
    last_reported_state: Option<plx_plex::plex::TimelineState>,
    urgent: bool,
    last_sent_at: Option<Instant>,
    retry_after: Option<Instant>,
    invalidation_gen: u64,
}

struct SampleDelivery {
    snapshot: TimelineSnapshot,
    was_urgent: bool,
    prev_reported_state: Option<plx_plex::plex::TimelineState>,
    prev_sent_at: Option<Instant>,
    invalidation_gen: u64,
}

/// A reporter's private stop and sample mailbox. Resetting a later Engine cannot clear it.
pub(super) struct ReportStop {
    state: Mutex<MailboxState>,
    changed: Condvar,
}

impl ReportStop {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(MailboxState {
                stopped: false,
                latest: None,
                last_reported_state: None,
                urgent: false,
                last_sent_at: None,
                retry_after: None,
                invalidation_gen: 0,
            }),
            changed: Condvar::new(),
        })
    }

    fn publish(&self, snapshot: Option<TimelineSnapshot>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.stopped {
            return;
        }
        let prev_state = state
            .latest
            .map(|s| s.state)
            .or(state.last_reported_state);
        let state_changed = matches!(
            (prev_state, snapshot.map(|s| s.state)),
            (Some(prev), Some(next)) if prev != next
        );
        let had_sample = state.latest.is_some();
        state.latest = snapshot;
        if snapshot.is_none() {
            state.invalidation_gen = state.invalidation_gen.wrapping_add(1);
        }
        if state_changed {
            state.urgent = true;
        }
        if state_changed || (state.urgent && !had_sample && state.latest.is_some()) {
            self.changed.notify_all();
        }
    }

    fn nudge(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.stopped {
            state.urgent = true;
            self.changed.notify_all();
        }
    }

    fn clear_and_nudge(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.stopped {
            state.latest = None;
            state.urgent = true;
            state.invalidation_gen = state.invalidation_gen.wrapping_add(1);
        }
    }

    fn stop(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let urgent = state.urgent;
        state.stopped = true;
        self.changed.notify_all();
        urgent
    }

    #[cfg(test)]
    fn wait_sample(&self, interval: Duration) -> Option<Option<TimelineSnapshot>> {
        self.wait_sample_with(interval, URGENT_DEBOUNCE)
    }

    #[cfg(test)]
    fn wait_sample_with(
        &self,
        interval: Duration,
        debounce: Duration,
    ) -> Option<Option<TimelineSnapshot>> {
        self.wait_delivery_with(interval, debounce)
            .map(|opt| opt.map(|delivery| delivery.snapshot))
    }

    /// Consume the latest sample on `interval` or earlier when a state transition / explicit nudge
    /// arrives (subject to `debounce`), backing off cleanly across `retry_after`.
    /// `None` means stopped; `Some(None)` means no fresh evidence arrived.
    fn wait_delivery_with(
        &self,
        interval: Duration,
        debounce: Duration,
    ) -> Option<Option<SampleDelivery>> {
        let periodic_deadline = Instant::now() + interval;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut retry_due = false;
        loop {
            if state.stopped {
                return None;
            }
            let now = Instant::now();
            if let Some(retry_at) = state.retry_after {
                if now < retry_at {
                    state = self
                        .changed
                        .wait_timeout(state, retry_at.saturating_duration_since(now))
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                    continue;
                }
                state.retry_after = None;
                retry_due = true;
            }
            if now >= periodic_deadline || (retry_due && state.latest.is_some()) {
                let prev_reported_state = state.last_reported_state;
                let prev_sent_at = state.last_sent_at;
                let was_urgent = state.urgent;
                let invalidation_gen = state.invalidation_gen;
                let sample = state.latest.take();
                return Some(sample.map(|snapshot| {
                    state.urgent = false;
                    state.last_reported_state = Some(snapshot.state);
                    state.last_sent_at = Some(now);
                    SampleDelivery {
                        snapshot,
                        was_urgent,
                        prev_reported_state,
                        prev_sent_at,
                        invalidation_gen,
                    }
                }));
            }
            if state.urgent && state.latest.is_some() {
                let urgent_ready_at = state.last_sent_at.map_or(now, |t| t + debounce);
                if now >= urgent_ready_at {
                    let prev_reported_state = state.last_reported_state;
                    let prev_sent_at = state.last_sent_at;
                    let invalidation_gen = state.invalidation_gen;
                    state.urgent = false;
                    let sample = state.latest.take();
                    return Some(sample.map(|snapshot| {
                        state.last_reported_state = Some(snapshot.state);
                        state.last_sent_at = Some(now);
                        SampleDelivery {
                            snapshot,
                            was_urgent: true,
                            prev_reported_state,
                            prev_sent_at,
                            invalidation_gen,
                        }
                    }));
                }
                let wait = urgent_ready_at
                    .min(periodic_deadline)
                    .saturating_duration_since(now);
                state = self
                    .changed
                    .wait_timeout(state, wait)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
                continue;
            }
            state = self
                .changed
                .wait_timeout(state, periodic_deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn requeue_suppressed(&self, delivery: SampleDelivery, retry_delay: Duration) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.stopped {
            return;
        }
        state.last_reported_state = delivery.prev_reported_state;
        state.last_sent_at = delivery.prev_sent_at;
        if state.latest.is_none() && state.invalidation_gen == delivery.invalidation_gen {
            state.latest = Some(delivery.snapshot);
        }
        if delivery.was_urgent
            || state.latest.is_some_and(|s| {
                delivery
                    .prev_reported_state
                    .is_some_and(|prev| prev != s.state)
            })
        {
            state.urgent = true;
        }
        state.retry_after = Some(Instant::now() + retry_delay);
        self.changed.notify_all();
    }
}

pub(super) struct TimelineRunner {
    attempt: RouteStartAttempt,
    stop: Arc<ReportStop>,
    thread: JoinHandle<()>,
}

impl TimelineRunner {
    pub fn start(attempt: RouteStartAttempt, lease: TimelineLease) -> Option<Self> {
        let stop = ReportStop::new();
        let worker = stop.clone();
        let thread = plx_base::task::spawn("timeline", move || timeline_thread(lease, worker))?;
        Some(Self { attempt, stop, thread })
    }

    pub fn attempt(&self) -> RouteStartAttempt { self.attempt }

    pub fn publish(&self, attempt: RouteStartAttempt, snapshot: Option<TimelineSnapshot>) {
        if self.attempt == attempt { self.stop.publish(snapshot); }
    }

    #[allow(dead_code)]
    pub fn nudge(&self, attempt: RouteStartAttempt) {
        if self.attempt == attempt { self.stop.nudge(); }
    }

    pub fn nudge_active(&self) {
        self.stop.nudge();
    }

    pub fn nudge_after_seek(&self) {
        self.stop.clear_and_nudge();
    }

    /// The handle goes to route::scrobble_stop on a real stop so final `stopped` is ordered
    /// after a possibly in-flight periodic POST, without joining on the frame thread.
    /// Returns whether an unconfirmed urgent wake (e.g. a reload-based seek) was still pending.
    pub fn stop(self) -> (JoinHandle<()>, bool) {
        let urgent = self.stop.stop();
        (self.thread, urgent)
    }
}

fn timeline_thread(lease: TimelineLease, stop: Arc<ReportStop>) {
    loop {
        let Some(delivery) = stop.wait_delivery_with(REPORT_INTERVAL, URGENT_DEBOUNCE) else {
            return;
        };
        let Some(delivery) = delivery else { continue; };
        let sample = delivery.snapshot;
        match crate::route::report_timeline_detailed(
            &lease,
            sample.state,
            sample.time_ms,
            sample.duration_ms,
        ) {
            crate::route::TimelineReportOutcome::Sent => {
                super::log(&format!(
                    "timeline {} t={}s/{}s",
                    sample.state.as_str(),
                    sample.time_ms / 1000,
                    sample.duration_ms / 1000
                ));
            }
            crate::route::TimelineReportOutcome::Suppressed => {
                stop.requeue_suppressed(delivery, SUPPRESSED_RETRY);
            }
            crate::route::TimelineReportOutcome::Retired => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_feed_reports_progress_without_inventing_a_duration() {
        use super::super::readout::{PlayerReadout, ReadoutEvent};
        use plx_playback_contract::feed::FeedRaw;
        let mut readout = PlayerReadout::IDLE;
        readout.step(ReadoutEvent::FactsIngested(FeedRaw {
            playpos_ns: 12_000_000_000, frames: 1, ..FeedRaw::IDLE
        }));
        assert!(TimelineSnapshot::from_feed(&readout, 0, false, false).is_none());
        for duration in [0, 120_000_000_000] {
            let sample = TimelineSnapshot::from_feed(&readout, duration, true, false).unwrap();
            assert_eq!((sample.time_ms, sample.duration_ms), (12_000, 0));
            assert!(sample.state == plx_plex::plex::TimelineState::Playing);
        }
        assert!(!super::super::readout::stream_ended(12_000_000_000, 0, false));
    }

    #[test]
    fn a_seek_reports_no_progress_until_the_replacement_reports_its_position() {
        use super::super::readout::{PlayerReadout, ReadoutEvent};
        use plx_playback_contract::feed::FeedRaw;

        const TARGET: i64 = 2_118_000_000_000;
        const DURATION: i64 = 7_836_454_000_000;
        let mut readout = PlayerReadout::IDLE;
        readout.step(ReadoutEvent::SeekRequested { target_ns: TARGET, display_ns: TARGET });
        readout.step(ReadoutEvent::SeekTaken);
        readout.step(ReadoutEvent::FactsIngested(FeedRaw {
            playpos_ns: 9_467_000_000, frames: 3, ..FeedRaw::IDLE
        }));
        assert!(TimelineSnapshot::from_feed(&readout, DURATION, false, false).is_none());
        assert_eq!(readout.unconfirmed_seek_target(), Some(TARGET));

        readout.step(ReadoutEvent::SessionReset);
        readout.step(ReadoutEvent::ReloadSeek { target_ns: TARGET });
        readout.step(ReadoutEvent::FactsIngested(FeedRaw { playpos_ns: TARGET, ..FeedRaw::IDLE }));
        assert!(TimelineSnapshot::from_feed(&readout, DURATION, false, false).is_none(), "the seeded target is not a report");
        assert_eq!(readout.unconfirmed_seek_target(), Some(TARGET), "stopping here still saves the seek target");

        readout.step(ReadoutEvent::FactsIngested(FeedRaw {
            playpos_ns: TARGET - 5_000_000_000, frames: 1, ..FeedRaw::IDLE
        }));
        assert_eq!(readout.unconfirmed_seek_target(), None);
        assert_eq!(TimelineSnapshot::from_feed(&readout, DURATION, false, false).unwrap().time_ms, 2_113_000);

        // Even when raw readout.paused() is set by a claim hold, viewer_paused=false reports Playing.
        readout.step(ReadoutEvent::CommitPaused { paused: true });
        assert!(
            TimelineSnapshot::from_feed(&readout, DURATION, false, false)
                .unwrap()
                .state
                == plx_plex::plex::TimelineState::Playing
        );
        assert!(
            TimelineSnapshot::from_feed(&readout, DURATION, false, true)
                .unwrap()
                .state
                == plx_plex::plex::TimelineState::Paused
        );
    }

    #[test]
    fn mailbox_keeps_the_latest_normalized_sample_and_stop_is_sticky() {
        let mail = ReportStop::new();
        let first = TimelineSnapshot::from_content_ns(4_000_000_000, 40_000_000_000, false).unwrap();
        let last = TimelineSnapshot::from_content_ns(9_000_000_000, 40_000_000_000, true).unwrap();
        mail.publish(Some(first));
        mail.publish(Some(last));
        assert!(mail.state.lock().unwrap().latest == Some(last));
        mail.publish(None);
        assert!(mail.state.lock().unwrap().latest.is_none(), "missing duration clears the prior sample");
        mail.publish(Some(last));
        assert!(mail.wait_sample(Duration::ZERO).is_some_and(|sample| sample == Some(last)));
        assert!(mail.wait_sample(Duration::ZERO).is_some_and(|sample| sample.is_none()),
            "no new backend evidence must not repeat the prior playhead");
        mail.publish(Some(last));
        mail.stop();
        mail.publish(Some(first));
        assert!(mail.state.lock().unwrap().latest == Some(last));
        assert!(mail.wait_sample(Duration::ZERO).is_none());
        assert!(TimelineSnapshot::from_content_ns(0, 0, false).is_none());
    }

    #[test]
    fn state_edge_wakes_before_periodic_interval() {
        let mail = ReportStop::new();
        let playing = TimelineSnapshot::from_content_ns(4_000_000_000, 40_000_000_000, false).unwrap();
        let paused = TimelineSnapshot::from_content_ns(5_000_000_000, 40_000_000_000, true).unwrap();
        mail.publish(Some(playing));
        assert!(mail.wait_sample_with(Duration::ZERO, Duration::from_millis(5)) == Some(Some(playing)));

        let mail_worker = mail.clone();
        let started = Instant::now();
        let handle = std::thread::spawn(move || {
            mail_worker.wait_sample_with(Duration::from_secs(10), Duration::from_millis(5))
        });
        std::thread::sleep(Duration::from_millis(15));
        mail.publish(Some(paused));
        let got = handle.join().unwrap();
        assert!(got == Some(Some(paused)));
        assert!(started.elapsed() < Duration::from_millis(500), "state edge must wake long before 10 s");
    }

    #[test]
    fn nudge_waits_for_confirmed_sample_and_respects_debounce() {
        let mail = ReportStop::new();
        let initial = TimelineSnapshot::from_content_ns(1_000_000_000, 40_000_000_000, false).unwrap();
        let seeked = TimelineSnapshot::from_content_ns(20_000_000_000, 40_000_000_000, false).unwrap();
        let paused = TimelineSnapshot::from_content_ns(20_500_000_000, 40_000_000_000, true).unwrap();

        mail.publish(Some(initial));
        assert!(mail.wait_sample_with(Duration::ZERO, Duration::from_millis(10)) == Some(Some(initial)));

        // Seek begins: sample temporarily clears (`None`), then nudge is armed before confirmation lands.
        mail.publish(None);
        mail.nudge();

        let mail_worker = mail.clone();
        let t0 = Instant::now();
        let handle = std::thread::spawn(move || {
            mail_worker.wait_sample_with(Duration::from_secs(10), Duration::from_millis(10))
        });
        std::thread::sleep(Duration::from_millis(15));
        mail.publish(Some(seeked));
        assert!(handle.join().unwrap() == Some(Some(seeked)));
        assert!(t0.elapsed() < Duration::from_millis(500), "confirmed sample wakes nudged wait immediately");

        // A second state edge immediately afterwards is held until the debounce window elapses
        // from the worker's previous send timestamp.
        let first_sent_at = mail.state.lock().unwrap().last_sent_at.unwrap();
        let debounce = Duration::from_millis(45);
        mail.publish(Some(paused));
        assert!(mail.wait_sample_with(Duration::from_secs(10), debounce) == Some(Some(paused)));
        let second_sent_at = mail.state.lock().unwrap().last_sent_at.unwrap();
        assert!(
            second_sent_at.saturating_duration_since(first_sent_at) >= debounce,
            "urgent send respects debounce window from prior send timestamp"
        );
    }

    #[test]
    fn clear_and_nudge_drops_stale_pre_seek_sample_until_confirmation_lands() {
        let mail = ReportStop::new();
        let pre_seek = TimelineSnapshot::from_content_ns(2_000_000_000, 40_000_000_000, false).unwrap();
        let post_seek = TimelineSnapshot::from_content_ns(25_000_000_000, 40_000_000_000, false).unwrap();

        mail.publish(Some(pre_seek));
        mail.clear_and_nudge();

        let mail_worker = mail.clone();
        let started = Instant::now();
        let handle = std::thread::spawn(move || {
            mail_worker.wait_sample_with(Duration::from_secs(10), Duration::from_millis(10))
        });
        std::thread::sleep(Duration::from_millis(25));
        mail.publish(Some(post_seek));
        assert!(handle.join().unwrap() == Some(Some(post_seek)));
        assert!(started.elapsed() < Duration::from_millis(500), "confirmed post-seek sample wakes immediately without leaking pre-seek sample");
    }

    #[test]
    fn periodic_deadline_with_empty_sample_preserves_urgent_for_post_seek_sample() {
        let mail = ReportStop::new();
        let initial = TimelineSnapshot::from_content_ns(1_000_000_000, 40_000_000_000, false).unwrap();
        let post_seek = TimelineSnapshot::from_content_ns(30_000_000_000, 40_000_000_000, false).unwrap();

        mail.publish(Some(initial));
        assert!(mail.wait_sample_with(Duration::ZERO, Duration::from_millis(5)) == Some(Some(initial)));

        mail.clear_and_nudge();
        // Periodic deadline expires while the seek is still settling (`latest == None`).
        assert!(mail.wait_sample_with(Duration::ZERO, Duration::from_millis(5)) == Some(None));

        let mail_worker = mail.clone();
        let started = Instant::now();
        let handle = std::thread::spawn(move || {
            mail_worker.wait_sample_with(Duration::from_secs(10), Duration::from_millis(5))
        });
        std::thread::sleep(Duration::from_millis(15));
        mail.publish(Some(post_seek));
        assert!(handle.join().unwrap() == Some(Some(post_seek)));
        assert!(started.elapsed() < Duration::from_millis(500), "same-state post-seek sample must still wake urgently after an empty periodic tick");
    }

    #[test]
    fn requeue_suppressed_preserves_sample_urgency_and_retries_after_backoff() {
        let mail = ReportStop::new();
        let playing = TimelineSnapshot::from_content_ns(4_000_000_000, 40_000_000_000, false).unwrap();
        let paused = TimelineSnapshot::from_content_ns(5_000_000_000, 40_000_000_000, true).unwrap();
        mail.publish(Some(playing));
        assert!(mail.wait_sample_with(Duration::ZERO, Duration::from_millis(5)) == Some(Some(playing)));
        let playing_sent_at = mail.state.lock().unwrap().last_sent_at;

        mail.publish(Some(paused));
        let delivery = mail
            .wait_delivery_with(Duration::from_secs(10), Duration::ZERO)
            .unwrap()
            .unwrap();
        assert!(delivery.was_urgent);
        assert!(delivery.snapshot == paused);

        let started = Instant::now();
        let retry_delay = Duration::from_millis(45);
        mail.requeue_suppressed(delivery, retry_delay);
        {
            let state = mail.state.lock().unwrap();
            assert!(matches!(state.last_reported_state, Some(plx_plex::plex::TimelineState::Playing)));
            assert_eq!(state.last_sent_at, playing_sent_at);
            assert!(state.urgent);
            assert!(state.latest == Some(paused));
        }
        let retried = mail
            .wait_delivery_with(Duration::from_secs(10), Duration::ZERO)
            .unwrap()
            .unwrap();
        assert!(retried.snapshot == paused);
        assert!(
            started.elapsed() >= Duration::from_millis(35),
            "suppressed retry must wait out retry backoff before waking urgently"
        );
    }

    #[test]
    fn clear_and_nudge_during_suppressed_delivery_never_resurrects_pre_seek_sample() {
        let mail = ReportStop::new();
        let pre_seek = TimelineSnapshot::from_content_ns(2_000_000_000, 40_000_000_000, false).unwrap();
        let post_seek = TimelineSnapshot::from_content_ns(25_000_000_000, 40_000_000_000, false).unwrap();

        mail.publish(Some(pre_seek));
        let delivery = mail
            .wait_delivery_with(Duration::ZERO, Duration::ZERO)
            .unwrap()
            .unwrap();
        assert!(delivery.snapshot == pre_seek);

        // Seek invalidates the mailbox while the prior delivery is in flight and suppressed.
        mail.clear_and_nudge();
        mail.requeue_suppressed(delivery, Duration::ZERO);
        assert!(
            mail.state.lock().unwrap().latest.is_none(),
            "requeue_suppressed must not restore a pre-seek sample invalidated by clear_and_nudge"
        );
        assert!(matches!(
            mail.wait_delivery_with(Duration::ZERO, Duration::ZERO),
            Some(None)
        ));

        mail.publish(Some(post_seek));
        let next = mail
            .wait_delivery_with(Duration::from_secs(10), Duration::ZERO)
            .unwrap()
            .unwrap();
        assert!(next.snapshot == post_seek);
    }

    #[test]
    fn suppressed_periodic_sample_retries_after_backoff_without_waiting_full_interval() {
        let mail = ReportStop::new();
        let initial = TimelineSnapshot::from_content_ns(4_000_000_000, 40_000_000_000, false).unwrap();
        let periodic = TimelineSnapshot::from_content_ns(14_000_000_000, 40_000_000_000, false).unwrap();

        mail.publish(Some(initial));
        assert!(mail.wait_sample_with(Duration::ZERO, Duration::ZERO) == Some(Some(initial)));

        // Same-state periodic sample (`was_urgent == false`) suppressed by transient phase.
        mail.publish(Some(periodic));
        let delivery = mail
            .wait_delivery_with(Duration::ZERO, Duration::ZERO)
            .unwrap()
            .unwrap();
        assert!(!delivery.was_urgent);
        assert!(delivery.snapshot == periodic);

        let started = Instant::now();
        let retry_delay = Duration::from_millis(35);
        mail.requeue_suppressed(delivery, retry_delay);
        let retried = mail
            .wait_delivery_with(Duration::from_secs(10), Duration::ZERO)
            .unwrap()
            .unwrap();
        let elapsed = started.elapsed();
        assert!(retried.snapshot == periodic);
        assert!(
            elapsed >= Duration::from_millis(25),
            "suppressed periodic retry must respect backoff ({elapsed:?})"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "suppressed periodic retry must not wait for the full periodic interval ({elapsed:?})"
        );
    }

    #[test]
    fn publish_none_during_suppressed_delivery_never_resurrects_cleared_sample() {
        let mail = ReportStop::new();
        let playing = TimelineSnapshot::from_content_ns(4_000_000_000, 40_000_000_000, false).unwrap();

        mail.publish(Some(playing));
        let delivery = mail
            .wait_delivery_with(Duration::ZERO, Duration::ZERO)
            .unwrap()
            .unwrap();
        assert!(delivery.snapshot == playing);

        // Clearing the mailbox with `publish(None)` (e.g. entering Buffering) while a delivery
        // is suppressed must prevent `requeue_suppressed` from resurrecting the stale sample.
        mail.publish(None);
        mail.requeue_suppressed(delivery, Duration::ZERO);
        assert!(
            mail.state.lock().unwrap().latest.is_none(),
            "requeue_suppressed must not restore a sample cleared by publish(None)"
        );
        assert!(matches!(
            mail.wait_delivery_with(Duration::ZERO, Duration::ZERO),
            Some(None)
        ));
    }
}
