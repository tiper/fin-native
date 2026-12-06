//! The television's EDID audio DTS flag (`tv.model.edidType` from `configd` on webOS 8+),
//! mirroring [`super::dv`]: the type, the write-once cache a platform's boot probe publishes into,
//! and the dev triggers (`ediddts0` / `ediddts1`) that force the answer.
//!
//! `libplayerAPIs` (`MediaApiPrivate::handleConfig`) checks `edidType.find("dts") != npos` and
//! forwards `"platformSupportDTS"` into `libpf`, where `GenericPipeline` (URI mode) sets
//! `"dts-support"` on its container demuxers while `CustomPipeline` (Feed mode) ignores it.
//!
//! An early render-thread read never initializes the cache: the platform's probe is the only
//! publisher, and a failed or pre-webOS-8 answer stays `Unknown` (fail-open).

use super::dv::ProbeSource;
use std::sync::OnceLock;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdidDts {
    Unknown,
    Supported,
    Unsupported,
}

impl EdidDts {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::Unsupported => "unsupported",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EdidDtsProbe {
    pub capability: EdidDts,
    pub source: ProbeSource,
    pub reason: &'static str,
}

impl EdidDtsProbe {
    const PENDING: Self = Self {
        capability: EdidDts::Unknown,
        source: ProbeSource::Failure,
        reason: "pending",
    };

    pub const fn provenance(self) -> &'static str {
        match self.source {
            ProbeSource::Configd => "configd",
            ProbeSource::Override => "forced",
            ProbeSource::Host => "host",
            ProbeSource::Platform | ProbeSource::Failure => self.reason,
        }
    }
}

struct EdidCache(OnceLock<EdidDtsProbe>);

impl EdidCache {
    const fn new() -> Self {
        Self(OnceLock::new())
    }

    fn get(&self) -> EdidDtsProbe {
        self.0.get().copied().unwrap_or(EdidDtsProbe::PENDING)
    }

    fn publish(&self, probe: EdidDtsProbe) {
        let _ = self.0.set(probe);
    }
}

static RESULT: EdidCache = EdidCache::new();

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static THREAD_RESULT: std::cell::Cell<Option<EdidDtsProbe>> = const { std::cell::Cell::new(None) };
}

/// Make [`probe`] and [`capability`] answer `probe` on THIS test thread until the guard drops:
/// tests run in parallel and the process-wide `OnceLock` is write-once.
#[cfg(any(test, feature = "test-support"))]
pub fn on_this_thread_for_test(probe: EdidDtsProbe) -> EdidGuard {
    EdidGuard(THREAD_RESULT.with(|slot| slot.replace(Some(probe))))
}

#[cfg(any(test, feature = "test-support"))]
pub struct EdidGuard(Option<EdidDtsProbe>);

#[cfg(any(test, feature = "test-support"))]
impl Drop for EdidGuard {
    fn drop(&mut self) {
        THREAD_RESULT.with(|slot| slot.set(self.0.take()));
    }
}

/// Cached result only. Performs no registration, filesystem access, wait or initialization.
pub fn probe() -> EdidDtsProbe {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(p) = THREAD_RESULT.with(|slot| slot.get()) {
        return p;
    }
    RESULT.get()
}

pub fn capability() -> EdidDts {
    probe().capability
}

/// The boot probe's answer. First write wins, like the `OnceLock` it lands in.
pub fn publish(probe: EdidDtsProbe) {
    RESULT.publish(probe);
}

/// The configd key the webOS probe asks for on webOS 8+, and the one every probe line names.
pub const CONFIG_KEY: &str = "tv.model.edidType";

plx_base::devtrig::latched_flag!(
    /// `/tmp/plxnative-ediddts0` — force the boot's EDID DTS answer to unsupported.
    fn forced_unsupported = "ediddts0";
);

plx_base::devtrig::latched_flag!(
    /// `/tmp/plxnative-ediddts1` — force the boot's EDID DTS answer to supported.
    fn forced_supported = "ediddts1";
);

fn override_capability(zero: bool, one: bool) -> Option<(EdidDts, bool)> {
    if zero {
        Some((EdidDts::Unsupported, one))
    } else if one {
        Some((EdidDts::Supported, false))
    } else {
        None
    }
}

/// Publish a probe's answer and log it on one `webos-caps:` line.
pub fn publish_logged(probe: EdidDtsProbe, started: Instant, code: Option<i64>, detail: Option<&str>) {
    publish(probe);
    let elapsed = started.elapsed().as_millis();
    if probe.capability == EdidDts::Unknown {
        let code = code.map(|n| format!(" code={n}")).unwrap_or_default();
        let detail = detail
            .filter(|s| !s.is_empty())
            .map(|s| format!(" detail={s}"))
            .unwrap_or_default();
        plx_base::eventlog::log(&format!(
            "webos-caps: key={CONFIG_KEY} answer=unknown stage={}{}{} elapsed_ms={elapsed}",
            probe.reason, code, detail,
        ));
    } else {
        plx_base::eventlog::log(&format!(
            "webos-caps: key={CONFIG_KEY} answer={} source={} elapsed_ms={elapsed}",
            probe.capability.label(),
            probe.provenance(),
        ));
    }
}

/// Dev triggers' answer if armed: `ediddts0` forces unsupported and `ediddts1` supported, `ediddts0`
/// winning when both are armed.
pub fn publish_forced(started: Instant) -> bool {
    let Some((capability, conflict)) = override_capability(forced_unsupported(), forced_supported()) else {
        return false;
    };
    if conflict {
        plx_base::eventlog::log("webos-caps: ediddts0 and ediddts1 both armed; ediddts0 wins");
    }
    publish_logged(
        EdidDtsProbe {
            capability,
            source: ProbeSource::Override,
            reason: if conflict { "override-conflict" } else { "override" },
        },
        started,
        None,
        None,
    );
    true
}

#[cfg(test)]
mod tests {
    use super::{
        on_this_thread_for_test, override_capability, probe, EdidCache, EdidDts, EdidDtsProbe,
        ProbeSource,
    };

    #[test]
    fn edid_dts_override_precedence() {
        assert_eq!(override_capability(false, false), None);
        assert_eq!(override_capability(true, false), Some((EdidDts::Unsupported, false)));
        assert_eq!(override_capability(false, true), Some((EdidDts::Supported, false)));
        assert_eq!(override_capability(true, true), Some((EdidDts::Unsupported, true)));
    }

    #[test]
    fn early_edid_read_does_not_initialize_cache() {
        let cache = EdidCache::new();
        assert_eq!(cache.get().capability, EdidDts::Unknown);
        assert_eq!(cache.get().reason, "pending");
        cache.publish(EdidDtsProbe {
            capability: EdidDts::Unsupported,
            source: ProbeSource::Configd,
            reason: "configd",
        });
        assert_eq!(cache.get().capability, EdidDts::Unsupported);
    }

    #[test]
    fn edid_getters_are_frame_safe() {
        let cache = EdidCache::new();
        let frame = plx_base::task::FrameScope::enter();
        assert_eq!(cache.get().capability, EdidDts::Unknown);
        let _ = super::capability();
        drop(frame);
    }

    #[test]
    fn edid_thread_override_restores_on_drop() {
        let baseline = super::capability();
        {
            let _g1 = on_this_thread_for_test(EdidDtsProbe {
                capability: EdidDts::Unsupported,
                source: ProbeSource::Override,
                reason: "test",
            });
            assert_eq!(super::capability(), EdidDts::Unsupported);
            {
                let _g2 = on_this_thread_for_test(EdidDtsProbe {
                    capability: EdidDts::Supported,
                    source: ProbeSource::Configd,
                    reason: "configd",
                });
                assert_eq!(probe().source, ProbeSource::Configd);
                assert_eq!(super::capability(), EdidDts::Supported);
            }
            assert_eq!(super::capability(), EdidDts::Unsupported);
        }
        assert_eq!(super::capability(), baseline);
    }
}
