//! Off-frame TLS `/identity` preflight runner and external launch queue for [`crate::app::deeplink`].
//!
//! Keeps all worker spawns and thread-blocking HTTP out of `deeplink.rs` (Sans-IO).

use crate::app::deeplink::{Link, PreflightOutcome, PreflightReq};
use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

enum Mode {
    Live {
        tx: Sender<(u32, PreflightOutcome)>,
        rx: Receiver<(u32, PreflightOutcome)>,
    },
    #[cfg(test)]
    Fixture {
        started: Vec<PreflightReq>,
        completions: VecDeque<(u32, PreflightOutcome)>,
    },
}

pub(crate) struct DeeplinkPreflightDriver {
    mode: Mode,
    external_links: VecDeque<Link>,
}

impl Default for DeeplinkPreflightDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl DeeplinkPreflightDriver {
    pub(crate) fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            mode: Mode::Live { tx, rx },
            external_links: VecDeque::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self {
            mode: Mode::Fixture {
                started: Vec::new(),
                completions: VecDeque::new(),
            },
            external_links: VecDeque::new(),
        }
    }

    /// Queue an external launch link (Companion `playMedia`) to be drained on the next frame
    /// alongside OS launch payloads.
    pub(crate) fn enqueue_external_link(&mut self, link: Link) {
        self.external_links.push_back(link);
    }

    /// Drop queued Companion links while preserving non-companion external/launcher links.
    pub(crate) fn clear_companion_links(&mut self) {
        self.external_links.retain(|link| !link.from_companion);
    }

    /// Drain all external links queued since the last frame in FIFO order.
    pub(crate) fn drain_external_links(&mut self) -> Vec<Link> {
        self.external_links.drain(..).collect()
    }

    /// Drain all preflight completions that have arrived from off-frame workers without blocking.
    pub(crate) fn drain_completions(&mut self) -> Vec<(u32, PreflightOutcome)> {
        let mut out = Vec::new();
        match &mut self.mode {
            Mode::Live { rx, .. } => loop {
                match rx.try_recv() {
                    Ok(item) => out.push(item),
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
                }
            },
            #[cfg(test)]
            Mode::Fixture { completions, .. } => {
                out.extend(completions.drain(..));
            }
        }
        out
    }

    /// Spawn a new off-frame `/identity` verification worker for `req`, never dropping a
    /// superseding request while an earlier worker is still running.
    pub(crate) fn start(&mut self, req: PreflightReq) {
        match &mut self.mode {
            Mode::Live { tx, .. } => {
                let tx_worker = tx.clone();
                let gen = req.gen;
                let target = req.target;
                let started = plx_base::task::spawn_off_frame("companion-preflight", move |_off| {
                    let outcome = match plx_plex::plex::verify_companion_identity(
                        &target.origin,
                        &target.machine_id,
                        target.pin.as_ref(),
                    ) {
                        plx_plex::plex::CompanionIdentityCheck::Verified => PreflightOutcome::Verified,
                        plx_plex::plex::CompanionIdentityCheck::Refused(reason) => {
                            PreflightOutcome::Failed(reason)
                        }
                    };
                    let _ = tx_worker.send((gen, outcome));
                    plx_machine::present::wake_from_worker();
                });
                if !started {
                    let _ = tx.send((
                        req.gen,
                        PreflightOutcome::Failed("preflight worker unavailable".into()),
                    ));
                    plx_machine::present::wake_from_worker();
                }
            }
            #[cfg(test)]
            Mode::Fixture { started, .. } => {
                started.push(req);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn push_completion_for_test(&mut self, gen: u32, outcome: PreflightOutcome) {
        match &mut self.mode {
            Mode::Live { tx, .. } => {
                let _ = tx.send((gen, outcome));
            }
            Mode::Fixture { completions, .. } => {
                completions.push_back((gen, outcome));
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn take_started_for_test(&mut self) -> Vec<PreflightReq> {
        match &mut self.mode {
            Mode::Fixture { started, .. } => std::mem::take(started),
            Mode::Live { .. } => panic!("take_started_for_test requires fixture mode"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::deeplink::{Action, Link, TransientPreflight};
    use plx_net::net::{mint_cert, spawn_scripted, Reply, TestCaGuard};
    use plx_plex::plex::Origin;
    use std::sync::Arc;
    use std::time::Duration;

    fn wait_completions(driver: &mut DeeplinkPreflightDriver, want: usize) -> Vec<(u32, PreflightOutcome)> {
        let mut all = Vec::new();
        for _ in 0..1000 {
            all.extend(driver.drain_completions());
            if all.len() >= want {
                return all;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for {want} preflight completions; got {all:?}");
    }

    #[test]
    fn live_preflight_verifies_tls_identity_and_refuses_mismatch_or_non_tls() {
        let _serial = plx_base::testlock::serial();
        assert!(plx_net::net::global_init() && plx_net::net::available() && plx_net::net::threaded_tls_ready());
        let cert = Arc::new(mint_cert(&["127.0.0.1"]));
        let _ca = TestCaGuard::install(&cert.pem, "deeplink-preflight");
        let body = br#"{"MediaContainer":{"machineIdentifier":"m-guest-1"}}"#.to_vec();
        let server = spawn_scripted(Arc::clone(&cert), [("/identity", Reply::ok(body))]);

        let mut driver = DeeplinkPreflightDriver::new();
        let tls_origin = Origin::parse(&format!("https://127.0.0.1:{}", server.port)).unwrap();
        driver.start(PreflightReq {
            gen: 1,
            target: TransientPreflight {
                machine_id: "m-guest-1".into(),
                origin: tls_origin.clone(),
                token: "transient-tok".into(),
                pin: None,
            },
        });
        driver.start(PreflightReq {
            gen: 2,
            target: TransientPreflight {
                machine_id: "m-other".into(),
                origin: tls_origin,
                token: "transient-tok".into(),
                pin: None,
            },
        });
        driver.start(PreflightReq {
            gen: 3,
            target: TransientPreflight {
                machine_id: "m-guest-1".into(),
                origin: Origin::http("127.0.0.1", server.port as i32),
                token: "transient-tok".into(),
                pin: None,
            },
        });

        let mut results = wait_completions(&mut driver, 3);
        results.sort_by_key(|(gen, _)| *gen);
        assert_eq!(results[0], (1, PreflightOutcome::Verified));
        assert!(matches!(&results[1], (2, PreflightOutcome::Failed(reason)) if reason.contains("mismatch")));
        assert!(matches!(&results[2], (3, PreflightOutcome::Failed(reason)) if reason.contains("HTTPS")));
    }

    #[test]
    fn external_links_drain_in_fifo_order() {
        let mut driver = DeeplinkPreflightDriver::fixture();
        driver.enqueue_external_link(Link::simple(Some("s1".into()), "10".into(), Action::Play));
        driver.enqueue_external_link(Link::simple(Some("s2".into()), "20".into(), Action::Play));
        let drained = driver.drain_external_links();
        assert_eq!(drained.len(), 2);
        assert_eq!(drained[0].rk, "10");
        assert_eq!(drained[1].rk, "20");
        assert!(driver.drain_external_links().is_empty());
    }

    #[test]
    fn clear_companion_links_drops_only_companion_entries() {
        let mut driver = DeeplinkPreflightDriver::fixture();
        driver.enqueue_external_link(Link::simple(Some("s1".into()), "10".into(), Action::Open));
        driver.enqueue_external_link(
            Link::for_companion_play(Some("s2".into()), "20".into(), None, None, None, true).unwrap(),
        );
        driver.enqueue_external_link(Link::simple(Some("s3".into()), "30".into(), Action::Play));
        driver.enqueue_external_link(
            Link::for_companion_open(Some("s4".into()), "40".into()).unwrap(),
        );

        driver.clear_companion_links();
        let remaining = driver.drain_external_links();
        let rks: Vec<&str> = remaining.iter().map(|l| l.rk.as_str()).collect();
        assert_eq!(rks, vec!["10", "30"]);
    }

    #[test]
    fn fixture_driver_records_starts_and_drains_completions() {
        let mut driver = DeeplinkPreflightDriver::fixture();
        let req = PreflightReq {
            gen: 7,
            target: TransientPreflight {
                machine_id: "m-fix".into(),
                origin: Origin::parse("https://127.0.0.1:32400").unwrap(),
                token: "transient-fix".into(),
                pin: None,
            },
        };
        driver.start(req.clone());
        assert_eq!(driver.take_started_for_test(), vec![req]);
        assert!(driver.take_started_for_test().is_empty());
        driver.push_completion_for_test(7, PreflightOutcome::Verified);
        assert_eq!(driver.drain_completions(), vec![(7, PreflightOutcome::Verified)]);
        assert!(driver.drain_completions().is_empty());
    }
}
