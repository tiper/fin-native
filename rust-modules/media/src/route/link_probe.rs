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

impl PartProbe for PartThroughput {
    fn measure_kbps(&self, url: &str) -> Option<i64> {
        const BYTES: usize = 8 * 1024 * 1024;
        const SETUP_BUDGET: Duration = Duration::from_millis(1500);
        const BODY_BUDGET: Duration = Duration::from_millis(600);
        match crate::curlio::sample_throughput_result(url, BYTES, SETUP_BUDGET, BODY_BUDGET) {
            Ok(sample) if sample.bytes > 0 => {
                Some(i64::try_from(sample.kbps()).unwrap_or(i64::MAX))
            }
            _ => None,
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
}
