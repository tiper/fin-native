//! The television's own Dolby Vision capability, read once from configd at boot.
//!
//! This is deliberately separate from [`super::probe`]. That probe reads stable nyx files; this
//! value is a service answer whose absence is meaningful and must remain `Unknown`. In particular,
//! an early render-thread read never initializes the cache (`devcaps::dv`'s, which this module
//! publishes into): the worker is the only publisher, and a failed or late answer cannot be
//! mistaken for an affirmative capability.

use plx_os::devcaps::dv::{self, DvCapability, DvProbe, ProbeSource};
use plx_os::devcaps::edid::{self, EdidDts, EdidDtsProbe};
use std::sync::OnceLock;
use std::time::Instant;

const KEY: &str = dv::CONFIG_KEY;
const EDID_KEY: &str = edid::CONFIG_KEY;

static STARTED: OnceLock<()> = OnceLock::new();

// The boot worker publishes DvProbe only (`dv::publish_logged`, which every platform's probe ends
// in). Bridge captures the typed probe before present admission and owns the Page damage when this
// diagnostic fact changes. The dev triggers that force the answer (`dvcaps0`, `dvcaps1`) are
// `dv::publish_forced`'s, so a platform other than this one honours them the same way.

/// Start the one boot probe. The registration and its private GLib context are both created and
/// dropped on this worker; no LS2 handle crosses a thread boundary and the app never joins it.
pub fn start_probe() {
    if STARTED.set(()).is_err() {
        return;
    }
    if plx_base::task::spawn("dv-caps-probe", run_probe).is_none() {
        let now = Instant::now();
        dv::publish_logged(
            DvProbe {
                capability: DvCapability::Unknown,
                source: ProbeSource::Failure,
                reason: "spawn",
            },
            now,
            None,
            None,
        );
        edid::publish_logged(
            EdidDtsProbe {
                capability: EdidDts::Unknown,
                source: ProbeSource::Failure,
                reason: "spawn",
            },
            now,
            None,
            None,
        );
    }
}

fn run_probe() {
    let started = Instant::now();
    let major = plx_os::tv::device::info().major;
    let dv_forced = dv::publish_forced(started);
    let mut edid_done = edid::publish_forced(started);
    if !edid_done && major < 8 {
        edid::publish_logged(
            EdidDtsProbe {
                capability: EdidDts::Unknown,
                source: ProbeSource::Platform,
                reason: "pre-webos8",
            },
            started,
            None,
            None,
        );
        edid_done = true;
    }
    if dv_forced && edid_done {
        return;
    }
    run_transport(started, !dv_forced, !edid_done, major);
}

fn get_configs_payload(want_dv: bool, want_edid: bool) -> Option<&'static str> {
    match (want_dv, want_edid) {
        (true, true) => {
            Some(r#"{"configNames":["tv.config.supportDolbyHDRContents","tv.model.edidType"]}"#)
        }
        (true, false) => Some(r#"{"configNames":["tv.config.supportDolbyHDRContents"]}"#),
        (false, true) => Some(r#"{"configNames":["tv.model.edidType"]}"#),
        (false, false) => None,
    }
}

#[cfg(not(test))]
fn publish_both_failures(
    started: Instant,
    want_dv: bool,
    want_edid: bool,
    reason: &'static str,
    code: Option<i64>,
    detail: Option<&str>,
) {
    if want_dv {
        dv::publish_logged(
            DvProbe {
                capability: DvCapability::Unknown,
                source: ProbeSource::Failure,
                reason,
            },
            started,
            code,
            detail,
        );
    }
    if want_edid {
        edid::publish_logged(
            EdidDtsProbe {
                capability: EdidDts::Unknown,
                source: ProbeSource::Failure,
                reason,
            },
            started,
            code,
            detail,
        );
    }
}

#[cfg(not(test))]
fn run_transport(started: Instant, want_dv: bool, want_edid: bool, major: u32) {
    use std::time::Duration;

    let Some(payload) = get_configs_payload(want_dv, want_edid) else {
        return;
    };
    let registration = match super::ls2::register() {
        Ok(registration) => registration,
        Err(super::ls2::RegisterFail::Setup {
            stage,
            detail,
            code,
        }) => {
            publish_both_failures(
                started,
                want_dv,
                want_edid,
                stage,
                code.map(i64::from),
                Some(&detail),
            );
            return;
        }
    };
    let reply = registration.call(
        "luna://com.webos.service.config/getConfigs",
        payload,
        Duration::from_millis(1500),
    );
    match reply {
        Ok(reply) => {
            if want_dv {
                match parse_dv_reply(&reply) {
                    Ok(capability) => dv::publish_logged(
                        platform_gate(
                            DvProbe {
                                capability,
                                source: ProbeSource::Configd,
                                reason: "configd",
                            },
                            major,
                        ),
                        started,
                        None,
                        None,
                    ),
                    Err(failure) => dv::publish_logged(
                        DvProbe {
                            capability: DvCapability::Unknown,
                            source: ProbeSource::Failure,
                            reason: failure.stage(),
                        },
                        started,
                        reply_error_code(&reply),
                        None,
                    ),
                }
            }
            if want_edid {
                match parse_edid_dts_reply(&reply, major) {
                    Ok(probe) => edid::publish_logged(probe, started, None, None),
                    Err(failure) => edid::publish_logged(
                        EdidDtsProbe {
                            capability: EdidDts::Unknown,
                            source: ProbeSource::Failure,
                            reason: failure.stage(),
                        },
                        started,
                        reply_error_code(&reply),
                        None,
                    ),
                }
            }
        }
        Err(super::ls2::Fail::Timeout) => {
            publish_both_failures(started, want_dv, want_edid, "timeout", None, None);
        }
        Err(super::ls2::Fail::Setup {
            stage,
            detail,
            code,
        }) => {
            publish_both_failures(
                started,
                want_dv,
                want_edid,
                stage,
                code.map(i64::from),
                Some(&detail),
            );
        }
    }
}

#[cfg(test)]
fn run_transport(started: Instant, want_dv: bool, want_edid: bool, _major: u32) {
    if want_dv {
        dv::publish_logged(
            DvProbe {
                capability: DvCapability::Unknown,
                source: ProbeSource::Host,
                reason: "host",
            },
            started,
            None,
            None,
        );
    }
    if want_edid {
        edid::publish_logged(
            EdidDtsProbe {
                capability: EdidDts::Unknown,
                source: ProbeSource::Host,
                reason: "host",
            },
            started,
            None,
            None,
        );
    }
}

#[cfg(not(test))]
fn reply_error_code(reply: &str) -> Option<i64> {
    serde_json::from_str::<serde_json::Value>(reply)
        .ok()?
        .as_object()?
        .get("errorCode")?
        .as_i64()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeFailure {
    Json,
    ReplyReturnValue,
    MissingKey,
    MissingConfigs,
    ValueType,
}

impl ProbeFailure {
    #[cfg(not(test))]
    const fn stage(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::ReplyReturnValue => "reply-returnValue",
            Self::MissingKey => "missing-key",
            Self::MissingConfigs => "missingConfigs",
            Self::ValueType => "value-type",
        }
    }
}

/// **configd's "supported" is not enough on webOS 3.** A Starfish Load carrying our
/// `DolbyHdrInfo` node never starts its clock there: the pipeline takes every access unit and
/// presents none, and the player sits at 0:00. Device-measured 2026-10-14 on an LG OLED C7
/// (webOS 3.9.3, m16p) with a Profile 8.1 film: configd answers `true`, the declared Load
/// wedged, and the same build with the declaration removed played. So a webOS 3 set reports
/// Dolby Vision as unsupported to the route, which plays a cross-compatible base layer (Profile
/// 8.1) as HDR and refuses one that has none (Profile 5) — the same answer an unsupported set
/// gets. `major == 0` is an unknown version and keeps configd's answer; webOS 4+ is untouched.
fn platform_gate(probe: DvProbe, webos_major: u32) -> DvProbe {
    if probe.capability == DvCapability::Supported && (1..=3).contains(&webos_major) {
        return DvProbe {
            capability: DvCapability::Unsupported,
            source: ProbeSource::Platform,
            reason: "webos3",
        };
    }
    probe
}

/// Extract a single key's JSON value from a `com.webos.service.config/getConfigs` reply after
/// verifying `returnValue == true` and that `key` is absent from `missingConfigs`.
fn parse_configd_key(reply: &str, key: &str) -> Result<serde_json::Value, ProbeFailure> {
    let value: serde_json::Value = serde_json::from_str(reply).map_err(|_| ProbeFailure::Json)?;
    let root = value.as_object().ok_or(ProbeFailure::Json)?;
    if root.get("returnValue").and_then(serde_json::Value::as_bool) != Some(true) {
        return Err(ProbeFailure::ReplyReturnValue);
    }
    if let Some(missing) = root.get("missingConfigs") {
        let missing = missing.as_array().ok_or(ProbeFailure::MissingConfigs)?;
        let mut target_missing = false;
        for item in missing {
            let item = item.as_str().ok_or(ProbeFailure::MissingConfigs)?;
            target_missing |= item == key;
        }
        if target_missing {
            return Err(ProbeFailure::MissingConfigs);
        }
    }
    let configs = root
        .get("configs")
        .and_then(serde_json::Value::as_object)
        .ok_or(ProbeFailure::MissingKey)?;
    configs.get(key).cloned().ok_or(ProbeFailure::MissingKey)
}

/// Strictly grade the one configd shape this decision is allowed to trust. A syntactically valid
/// service refusal is still uncertainty, and a contradictory `missingConfigs` cannot be rescued
/// by a boolean elsewhere in the object.
fn parse_dv_reply(reply: &str) -> Result<DvCapability, ProbeFailure> {
    let answer = parse_configd_key(reply, KEY)?
        .as_bool()
        .ok_or(ProbeFailure::ValueType)?;
    Ok(if answer {
        DvCapability::Supported
    } else {
        DvCapability::Unsupported
    })
}

/// Parse `tv.model.edidType` for webOS 8+, mirroring `libplayerAPIs::MediaApiPrivate::handleConfig`'s
/// `edidType.find("dts") != std::string::npos`. Pre-webOS 8 firmwares never define the key and stay
/// `EdidDts::Unknown`.
fn parse_edid_dts_reply(reply: &str, webos_major: u32) -> Result<EdidDtsProbe, ProbeFailure> {
    if webos_major < 8 {
        return Ok(EdidDtsProbe {
            capability: EdidDts::Unknown,
            source: ProbeSource::Platform,
            reason: "pre-webos8",
        });
    }
    let val = parse_configd_key(reply, EDID_KEY)?;
    let edid = val
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(ProbeFailure::ValueType)?;
    let capability = if edid.contains("dts") {
        EdidDts::Supported
    } else {
        EdidDts::Unsupported
    };
    Ok(EdidDtsProbe {
        capability,
        source: ProbeSource::Configd,
        reason: "configd",
    })
}

#[cfg(test)]
mod tests {
    use super::{get_configs_payload, parse_dv_reply, parse_edid_dts_reply, platform_gate, DvCapability, ProbeFailure};
    use plx_os::devcaps::dv::{DvProbe, ProbeSource};
    use plx_os::devcaps::edid::{EdidDts, EdidDtsProbe};

    fn configd(capability: DvCapability) -> DvProbe {
        DvProbe {
            capability,
            source: ProbeSource::Configd,
            reason: "configd",
        }
    }

    /// The C7 (webOS 3.9.3): configd says supported, and a declared Load never starts its clock.
    #[test]
    fn webos3_supported_is_reported_unsupported() {
        let gated = platform_gate(configd(DvCapability::Supported), 3);
        assert_eq!(gated.capability, DvCapability::Unsupported);
        assert_eq!(gated.source, ProbeSource::Platform);
        assert_eq!(gated.provenance(), "webos3");
    }

    #[test]
    fn webos4_and_later_keep_configd() {
        for major in [4, 5, 6, 10, 25] {
            assert_eq!(
                platform_gate(configd(DvCapability::Supported), major),
                configd(DvCapability::Supported)
            );
        }
    }

    #[test]
    fn an_unknown_version_or_a_non_affirmative_answer_is_untouched() {
        assert_eq!(
            platform_gate(configd(DvCapability::Supported), 0),
            configd(DvCapability::Supported)
        );
        assert_eq!(
            platform_gate(configd(DvCapability::Unsupported), 3),
            configd(DvCapability::Unsupported)
        );
        assert_eq!(
            platform_gate(configd(DvCapability::Unknown), 3),
            configd(DvCapability::Unknown)
        );
    }

    #[test]
    fn dv_caps_reply_parser_real_shapes() {
        use DvCapability::{Supported, Unsupported};

        assert_eq!(
            parse_dv_reply(
                r#"{"returnValue":true,"configs":{"tv.config.supportDolbyHDRContents":true}}"#
            ),
            Ok(Supported)
        );
        assert_eq!(
            parse_dv_reply(
                r#"{"returnValue":true,"configs":{"tv.config.supportDolbyHDRContents":false}}"#
            ),
            Ok(Unsupported)
        );
        assert_eq!(
            parse_dv_reply(
                r#"{"returnValue":true,"configs":{"tv.config.supportDolbyHDRContents":true},"missingConfigs":[]}"#
            ),
            Ok(Supported)
        );
        assert_eq!(
            parse_dv_reply(
                r#"{"returnValue":true,"configs":{"tv.config.supportDolbyHDRContents":true},"missingConfigs":["unrelated.key"]}"#
            ),
            Ok(Supported)
        );
        assert_eq!(
            parse_dv_reply(
                r#"{"returnValue":true,"configs":{},"missingConfigs":["tv.config.supportDolbyHDRContents"]}"#
            ),
            Err(ProbeFailure::MissingConfigs)
        );
        assert_eq!(
            parse_dv_reply(
                r#"{"returnValue":true,"configs":{"tv.config.supportDolbyHDRContents":true},"missingConfigs":["tv.config.supportDolbyHDRContents"]}"#
            ),
            Err(ProbeFailure::MissingConfigs)
        );
        assert_eq!(
            parse_dv_reply(
                r#"{"returnValue":false,"configs":{"tv.config.supportDolbyHDRContents":true}}"#
            ),
            Err(ProbeFailure::ReplyReturnValue)
        );
        assert_eq!(parse_dv_reply("not json"), Err(ProbeFailure::Json));

        for reply in [
            r#"[]"#,
            r#"{}"#,
            r#"{"returnValue":null,"configs":{"tv.config.supportDolbyHDRContents":true}}"#,
            r#"{"returnValue":"true","configs":{"tv.config.supportDolbyHDRContents":true}}"#,
            r#"{"returnValue":1,"configs":{"tv.config.supportDolbyHDRContents":true}}"#,
        ] {
            assert!(parse_dv_reply(reply).is_err(), "{reply}");
        }
        for reply in [
            r#"{"returnValue":true}"#,
            r#"{"returnValue":true,"configs":null}"#,
            r#"{"returnValue":true,"configs":[]}"#,
            r#"{"returnValue":true,"configs":{}}"#,
        ] {
            assert_eq!(
                parse_dv_reply(reply),
                Err(ProbeFailure::MissingKey),
                "{reply}"
            );
        }
        for reply in [
            r#"{"returnValue":true,"configs":{"tv.config.supportDolbyHDRContents":null}}"#,
            r#"{"returnValue":true,"configs":{"tv.config.supportDolbyHDRContents":"true"}}"#,
            r#"{"returnValue":true,"configs":{"tv.config.supportDolbyHDRContents":1}}"#,
        ] {
            assert_eq!(
                parse_dv_reply(reply),
                Err(ProbeFailure::ValueType),
                "{reply}"
            );
        }
        for reply in [
            r#"{"returnValue":true,"configs":{"tv.config.supportDolbyHDRContents":true},"missingConfigs":null}"#,
            r#"{"returnValue":true,"configs":{"tv.config.supportDolbyHDRContents":true},"missingConfigs":{}}"#,
            r#"{"returnValue":true,"configs":{"tv.config.supportDolbyHDRContents":true},"missingConfigs":[1]}"#,
        ] {
            assert_eq!(
                parse_dv_reply(reply),
                Err(ProbeFailure::MissingConfigs),
                "{reply}"
            );
        }
    }

    #[test]
    fn get_configs_payload_omits_edid_type_when_not_wanted() {
        assert_eq!(
            get_configs_payload(true, true),
            Some(r#"{"configNames":["tv.config.supportDolbyHDRContents","tv.model.edidType"]}"#)
        );
        assert_eq!(
            get_configs_payload(true, false),
            Some(r#"{"configNames":["tv.config.supportDolbyHDRContents"]}"#)
        );
        assert_eq!(
            get_configs_payload(false, true),
            Some(r#"{"configNames":["tv.model.edidType"]}"#)
        );
        assert_eq!(get_configs_payload(false, false), None);
    }

    #[test]
    fn edid_dts_reply_parser_handles_versions_shapes_and_key_independence() {
        for major in [0, 4, 5, 6, 7] {
            assert_eq!(
                parse_edid_dts_reply("not json", major),
                Ok(EdidDtsProbe {
                    capability: EdidDts::Unknown,
                    source: ProbeSource::Platform,
                    reason: "pre-webos8",
                }),
                "webOS {major}"
            );
        }

        for major in [8, 9, 10, 11] {
            for supported in ["dts", "TrueHD+dts", "Atmos+dts", "dolby+dts+pcm"] {
                let reply = format!(
                    r#"{{"returnValue":true,"configs":{{"tv.model.edidType":"{supported}"}}}}"#
                );
                assert_eq!(
                    parse_edid_dts_reply(&reply, major),
                    Ok(EdidDtsProbe {
                        capability: EdidDts::Supported,
                        source: ProbeSource::Configd,
                        reason: "configd",
                    }),
                    "{supported} on webOS {major}"
                );
            }
            for unsupported in ["TrueHD", "Atmos", "PCM", "AC3"] {
                let reply = format!(
                    r#"{{"returnValue":true,"configs":{{"tv.model.edidType":"{unsupported}"}}}}"#
                );
                assert_eq!(
                    parse_edid_dts_reply(&reply, major),
                    Ok(EdidDtsProbe {
                        capability: EdidDts::Unsupported,
                        source: ProbeSource::Configd,
                        reason: "configd",
                    }),
                    "{unsupported} on webOS {major}"
                );
            }
        }

        // Combined replies keep DV and EDID keys independent when one key is in missingConfigs.
        let missing_edid = r#"{"returnValue":true,"configs":{"tv.config.supportDolbyHDRContents":true},"missingConfigs":["tv.model.edidType"]}"#;
        assert_eq!(parse_dv_reply(missing_edid), Ok(DvCapability::Supported));
        assert_eq!(parse_edid_dts_reply(missing_edid, 10), Err(ProbeFailure::MissingConfigs));

        let missing_dv = r#"{"returnValue":true,"configs":{"tv.model.edidType":"TrueHD"},"missingConfigs":["tv.config.supportDolbyHDRContents"]}"#;
        assert_eq!(parse_dv_reply(missing_dv), Err(ProbeFailure::MissingConfigs));
        assert_eq!(
            parse_edid_dts_reply(missing_dv, 10).map(|p| p.capability),
            Ok(EdidDts::Unsupported)
        );

        for (reply, want) in [
            ("not json", ProbeFailure::Json),
            (r#"{"returnValue":false,"configs":{"tv.model.edidType":"TrueHD"}}"#, ProbeFailure::ReplyReturnValue),
            (r#"{"returnValue":true,"configs":{}}"#, ProbeFailure::MissingKey),
            (r#"{"returnValue":true,"configs":{"tv.model.edidType":""}}"#, ProbeFailure::ValueType),
            (r#"{"returnValue":true,"configs":{"tv.model.edidType":true}}"#, ProbeFailure::ValueType),
            (r#"{"returnValue":true,"configs":{"tv.model.edidType":null}}"#, ProbeFailure::ValueType),
        ] {
            assert_eq!(parse_edid_dts_reply(reply, 10), Err(want), "{reply}");
        }
    }
}
