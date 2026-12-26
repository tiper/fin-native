//! The physical Starfish Load worker.
//! Receives only the native epoch, resolved PCM plan, Shared reference, carrier, and narrow seam.

use crate::pcm_lead::{self, PcmLead};
use crate::receiver_carrier::{HbrArmError, SessionCarrier};
use crate::seam::StarfishSeam;
use plx_base::eventlog::log;
use plx_play_feed::shared::Shared;
use std::ffi::CString;
use std::os::raw::{c_char, c_int};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub use plx_play_feed::SendPtr;

/// Epoch-scoped physical operations the Load worker needs.
pub trait NativeLoadPort {
    /// # Safety
    /// `payload` is a live NUL-terminated Load declaration for the duration of the call.
    unsafe fn load(&self, payload: *mut c_char, epoch: u32) -> c_int;
    fn mark_load_returned(&self, epoch: u32, pcm_lead_ns: Option<i64>) -> Option<Duration>;
    fn mirror_elapsed_ms(&self, elapsed_ms: u64);
    fn record_load_result(&self, epoch: u32, ok: bool, elapsed_ms: Option<u64>);
    fn publish_load_failure(&self, epoch: u32);
    fn arm_hbr_if_requested(&self, epoch: u32) -> Result<bool, HbrArmError>;
    fn disarm_hbr_if_epoch(&self, epoch: u32);
    fn publish_hbr_arm_refusal(&self, epoch: u32, err: &HbrArmError);
}

struct SharedLoadPort {
    sink: fn() -> &'static dyn StarfishSeam,
    shared: &'static Shared,
    carrier: &'static SessionCarrier,
}

impl NativeLoadPort for SharedLoadPort {
    unsafe fn load(&self, payload: *mut c_char, epoch: u32) -> c_int {
        unsafe { (self.sink)().load(payload, epoch) }
    }

    fn mark_load_returned(&self, epoch: u32, pcm_lead_ns: Option<i64>) -> Option<Duration> {
        self.shared.mark_native_load_returned(epoch, pcm_lead_ns)
    }

    fn mirror_elapsed_ms(&self, elapsed_ms: u64) {
        self.shared
            .native_load_elapsed_ms
            .store(elapsed_ms, Ordering::Relaxed);
    }

    fn record_load_result(&self, epoch: u32, ok: bool, elapsed_ms: Option<u64>) {
        self.shared.record_native_load_result(epoch, ok, elapsed_ms);
    }

    fn publish_load_failure(&self, epoch: u32) {
        self.shared.publish_native_load_failure(epoch);
    }

    fn arm_hbr_if_requested(&self, epoch: u32) -> Result<bool, HbrArmError> {
        if self.shared.hbr_carrier_epoch.load(Ordering::Acquire) == epoch {
            self.carrier.arm_for_load(epoch)
        } else {
            Ok(true)
        }
    }

    fn disarm_hbr_if_epoch(&self, epoch: u32) {
        self.carrier.disarm_if_epoch(epoch);
    }

    fn publish_hbr_arm_refusal(&self, epoch: u32, err: &HbrArmError) {
        if self.shared.hbr_carrier_epoch.load(Ordering::Acquire) != epoch {
            return;
        }
        let latch = match err {
            HbrArmError::SeamUnavailable => self
                .shared
                .receiver_seam_unavailable_latch
                .load(Ordering::Acquire),
            HbrArmError::LeaseRefused(_) => self
                .shared
                .receiver_lease_refused_latch
                .load(Ordering::Acquire),
        };
        if latch != 0 {
            self.shared.note_demux_exit_latch(latch);
        }
    }
}

pub fn load_thread_owned(
    sink: fn() -> &'static dyn StarfishSeam,
    shared: &'static Shared,
    carrier: &'static SessionCarrier,
    payload: Arc<CString>,
    native_epoch: u32,
    pcm_lead: PcmLead,
) {
    let ptr = SendPtr(payload.as_ptr() as *mut c_char);
    load_thread(sink, shared, carrier, ptr, native_epoch, pcm_lead);
    drop(payload);
}

pub fn load_thread(
    sink: fn() -> &'static dyn StarfishSeam,
    shared: &'static Shared,
    carrier: &'static SessionCarrier,
    payload: SendPtr<c_char>,
    native_epoch: u32,
    pcm_lead: PcmLead,
) {
    load_thread_with(
        sink,
        shared,
        carrier,
        payload,
        native_epoch,
        pcm_lead,
        pcm_lead::resolve_on_load_thread,
    );
}

fn load_thread_with(
    sink: fn() -> &'static dyn StarfishSeam,
    shared: &'static Shared,
    carrier: &'static SessionCarrier,
    payload: SendPtr<c_char>,
    native_epoch: u32,
    pcm_lead: PcmLead,
    resolve_lead: impl FnOnce(PcmLead) -> Option<i64>,
) {
    let port = SharedLoadPort {
        sink,
        shared,
        carrier,
    };
    run(&port, payload.0, native_epoch, pcm_lead, resolve_lead, |ok, elapsed_ms| {
        port.record_load_result(native_epoch, ok, elapsed_ms);
    });
}

/// The time Starfish `Load` itself took: the clock from `begin_native_session` less the
/// sound-output read done before `Load`.
pub fn load_alone(since_issued: Duration, settings_read: Duration) -> Duration {
    since_issued.saturating_sub(settings_read)
}

/// Construct and synchronously Load on the media worker.
pub fn run(
    port: &impl NativeLoadPort,
    payload: *mut c_char,
    native_epoch: u32,
    pcm_lead: PcmLead,
    resolve_lead: impl FnOnce(PcmLead) -> Option<i64>,
    deliver: impl FnOnce(bool, Option<u64>),
) {
    let read_started = Instant::now();
    let pcm_lead_ns = resolve_lead(pcm_lead);
    let read_took = read_started.elapsed();
    match port.arm_hbr_if_requested(native_epoch) {
        Ok(true) => {}
        Ok(false) => {
            let elapsed_ms = port.mark_load_returned(native_epoch, None).map(|elapsed| {
                let elapsed_ms = load_alone(elapsed, read_took).as_millis() as u64;
                port.mirror_elapsed_ms(elapsed_ms);
                elapsed_ms
            });
            deliver(false, elapsed_ms);
            return;
        }
        Err(err) => {
            match &err {
                HbrArmError::SeamUnavailable => {
                    log(
                        "receiver passthrough: KADP_AUDIO_FeedRenderer seam unavailable; refusing HBR Load",
                    );
                }
                HbrArmError::LeaseRefused(why) => {
                    log(&format!(
                        "receiver passthrough: HBR earc_route lease refused ({why}); refusing HBR Load"
                    ));
                }
            }
            let elapsed_ms = port.mark_load_returned(native_epoch, None).map(|elapsed| {
                let elapsed_ms = load_alone(elapsed, read_took).as_millis() as u64;
                port.mirror_elapsed_ms(elapsed_ms);
                elapsed_ms
            });
            port.publish_hbr_arm_refusal(native_epoch, &err);
            deliver(false, elapsed_ms);
            return;
        }
    }
    log("SMP: calling Load (uid=NULL)");
    let ok = unsafe { port.load(payload, native_epoch) };
    log(&format!("SMP: Load returned ok={ok}"));
    if ok == 0 {
        port.disarm_hbr_if_epoch(native_epoch);
    }

    if let Some(ms) = plx_base::devtrig::holdload_delay_ms() {
        log(&format!(
            "holdload: armed — holding the Load-returned flag for {ms}ms"
        ));
        std::thread::sleep(Duration::from_millis(ms));
    }

    let elapsed_ms = port.mark_load_returned(native_epoch, pcm_lead_ns).map(|elapsed| {
        let elapsed_ms = load_alone(elapsed, read_took).as_millis() as u64;
        port.mirror_elapsed_ms(elapsed_ms);
        log(&format!("native: Load returned after {elapsed_ms}ms"));
        elapsed_ms
    });
    deliver(ok != 0, elapsed_ms);
    if ok == 0 {
        port.publish_load_failure(native_epoch);
    }
}

#[cfg(test)]
mod load_timing_tests {
    use super::*;
    use plx_play_feed::shared::FEED_SHARED;

    #[test]
    fn the_settings_read_is_taken_out_of_the_load_time_and_never_below_zero() {
        let ms = Duration::from_millis;
        assert_eq!(load_alone(ms(900), ms(300)), ms(600));
        assert_eq!(
            load_alone(ms(900), ms(0)),
            ms(900),
            "a Load with no read reports what it took"
        );
        assert_eq!(
            load_alone(ms(100), ms(300)),
            ms(0),
            "a clock that disagrees never goes negative"
        );
    }

    mod host_seam {
        use super::*;
        fn test_sink() -> &'static dyn StarfishSeam {
            crate::ffi_host::test_sink::sink()
        }

        #[test]
        fn a_slow_read_is_not_counted_as_load_time_but_is_counted_by_the_budget_clock() {
            const READ: Duration = Duration::from_millis(400);
            let _serial = plx_base::testlock::serial();
            FEED_SHARED.reset_session_with(|| ());
            crate::ffi_host::force_clocksink_for_test(true);
            let epoch = FEED_SHARED.begin_native_session().expect("native session");
            let payload = c"{}";
            load_thread_with(
                test_sink,
                &FEED_SHARED,
                crate::receiver_carrier::active_carrier(),
                SendPtr(payload.as_ptr() as *mut c_char),
                epoch,
                PcmLead::FromOutput(plx_os::devcaps::AudioStack::Liblxa),
                |_| {
                    std::thread::sleep(READ);
                    Some(400_000_000)
                },
            );
            let reported = FEED_SHARED
                .native_load_elapsed_ms
                .load(Ordering::Relaxed);
            let budget_clock = FEED_SHARED
                .native_load_elapsed(epoch)
                .expect("the epoch is still Active");
            crate::ffi_host::force_clocksink_for_test(false);
            FEED_SHARED.test_force_native_idle();
            FEED_SHARED.reset_session_with(|| ());
            assert!(
                reported < READ.as_millis() as u64 / 2,
                "the Load returned at once, but its reported time is {reported} ms: the {READ:?} read is in it"
            );
            assert!(
                budget_clock >= READ,
                "NATIVE_LOAD_BUDGET's clock ({budget_clock:?}) must still count the read it waited behind"
            );
        }
    }
}
