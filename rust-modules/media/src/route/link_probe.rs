//! **The side reader's link measurement, as a typed effect** (`docs/sans-io.md`): the route asks how
//! fast this playback's Part can be read, and the app answers. The production probe is one bounded
//! Range read over the media plane's own client; a test delivers a number without opening a socket,
//! and a session with no port installed measures nothing — which is not "slow", it is "unmeasured",
//! and the admission then keeps its conservative fallback.
//!
//! Why the route needs it at all: the side reader reads the film's original Part a SECOND time to
//! draw a subtitle beside a remux, so the link has to carry the film and its duplicate. Pricing that
//! off the Part's own size (a fixed 30 Mbit/s ceiling) refused a 40 Mbit/s Part on a gigabit LAN and
//! admitted anything under it on a link that could not carry the film twice.

use std::sync::Arc;
use std::time::Duration;

/// One measured Part throughput, in kbps, or `None` when nothing was measured. `RefUnwindSafe` for
/// the same reason the URI preflight qualifier is: a panicking resolve is caught at the mailbox
/// (`catch_unwind` in the resolve worker) and the environment it borrowed crosses that boundary.
pub trait PartProbe: Send + Sync + std::panic::RefUnwindSafe {
    /// `url` is the Part's own URL, token included: it is handed to the probe and never logged.
    fn measure_kbps(&self, url: &str) -> Option<i64>;
}

/// The port the route holds. `Clone` so the per-playback resolve environment can carry it to the
/// worker, exactly as the URI preflight port does.
#[derive(Clone)]
pub struct SideLinkPort {
    probe: Arc<dyn PartProbe>,
}

impl SideLinkPort {
    pub fn new(probe: Arc<dyn PartProbe>) -> Self {
        Self { probe }
    }

    pub fn measure_kbps(&self, url: &str) -> Option<i64> {
        self.probe.measure_kbps(url)
    }
}

/// The production probe: one bounded Range read of the Part through the media plane's client.
///
/// **The sample has to be big enough to leave the fixed per-request cost behind.** A 512 KB read is
/// latency-bound, not bandwidth-bound: on the dev television a gigabit link measured 68 Mbit/s at
/// 512 KB and ~317 Mbit/s at 8 MB (a 32 MB plain-HTTP fetch), because ~40-60 ms of open, TLS and
/// first-byte latency dominates that little data. Measured off a small sample the probe would refuse
/// the duplicate read on links that carry it easily, which is the very bias this change exists to
/// remove. 8 MB is ~200 ms at 317 Mbit/s and is bounded by `BODY_BUDGET` on a slow link, where the
/// bytes actually read inside the window are the honest rate.
pub struct PartThroughput;

/// Convert one bounded throughput sample to measured kbps, or `None` when no body bytes arrived.
/// Any positive byte count clamps to at least 1 kbps so a severely stalled sub-1 kbps link is
/// reported as a real (slow) measurement rather than `Some(0)` (which admission treats as unmeasured).
fn sample_to_kbps(sample: crate::curlio::ThroughputSample) -> Option<i64> {
    (sample.bytes > 0).then(|| i64::try_from(sample.kbps().max(1)).unwrap_or(i64::MAX))
}

impl PartProbe for PartThroughput {
    fn measure_kbps(&self, url: &str) -> Option<i64> {
        const BYTES: usize = 8 * 1024 * 1024;
        const SETUP_BUDGET: Duration = Duration::from_millis(1500);
        const BODY_BUDGET: Duration = Duration::from_millis(600);
        match crate::curlio::sample_throughput_result(url, BYTES, SETUP_BUDGET, BODY_BUDGET) {
            Ok(sample) => sample_to_kbps(sample),
            Err(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(Option<i64>);

    impl PartProbe for Fixed {
        fn measure_kbps(&self, _url: &str) -> Option<i64> {
            self.0
        }
    }

    /// The port is a pure pass-through: what the probe answered is what the route reads, including
    /// the unmeasured `None` a failed probe reports.
    #[test]
    fn the_port_answers_what_its_probe_measured() {
        let measured = SideLinkPort::new(Arc::new(Fixed(Some(940_000))));
        assert_eq!(measured.measure_kbps("https://host/part"), Some(940_000));
        let unmeasured = SideLinkPort::new(Arc::new(Fixed(None)));
        assert_eq!(unmeasured.measure_kbps("https://host/part"), None);
    }

    /// A URL the bounded client cannot open measures NOTHING rather than a zero rate: the caller
    /// must fall back, not refuse everything.
    #[test]
    fn an_unopenable_url_measures_nothing() {
        assert_eq!(PartThroughput.measure_kbps("http://127.0.0.1:1/nothing"), None);
    }

    /// A severely stalled sample that still delivered body bytes (`sample.bytes > 0`) must clamp
    /// to at least 1 kbps instead of returning `Some(0)`: `side_reader_inputs_admit` treats `Some(0)`
    /// as unmeasured and would fall back to the 30 Mbit/s ceiling.
    #[test]
    fn a_sub_1_kbps_sample_clamps_to_one_instead_of_zero() {
        let stalled = crate::curlio::ThroughputSample {
            bytes: 10,
            elapsed: Duration::from_millis(600),
            target_reached: false,
        };
        assert_eq!(stalled.kbps(), 0, "precondition: raw integer division truncates sub-1 kbps to 0");
        assert_eq!(sample_to_kbps(stalled), Some(1));
        assert!(
            !super::super::decision::side_reader_inputs_admit(
                true,
                "/library/parts/1/1/file.mkv",
                7_400,
                sample_to_kbps(stalled),
            ),
            "a stalled sub-1 kbps link must refuse the duplicate read rather than fall back to unmeasured"
        );
        let empty = crate::curlio::ThroughputSample {
            bytes: 0,
            elapsed: Duration::from_millis(600),
            target_reached: false,
        };
        assert_eq!(sample_to_kbps(empty), None);
        let fast = crate::curlio::ThroughputSample {
            bytes: 1_000_000,
            elapsed: Duration::from_millis(100),
            target_reached: true,
        };
        assert_eq!(sample_to_kbps(fast), Some(80_000));
    }
}
