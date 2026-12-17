//! Launch Homebrew Channel (`org.webosbrew.hbchannel`) via `luna://com.webos.applicationManager/launch`.
//!
//! Only compiled for non-Store builds (`#[cfg(not(feature = "hosted-entry"))]`) so no HBC package
//! identifier reaches a Store binary. HBC's frontend only consumes `launchMode: "addRepository"`
//! launch parameters (no package-detail deep link exists), so no `params` payload is sent.
//!
//! **Blocking.** Uses `super::ls2::register()` + `registration.call(...)`; callers must enter
//! through [`plx_os::tv::updater::open`] / [`plx_os::tv::updater::open_attempt`] on a worker.

use plx_os::tv::updater::{Attempt, Opened};

#[cfg(not(test))]
const LAUNCH_URI: &str = "luna://com.webos.applicationManager/launch";
const HBC_APP_ID: &str = "org.webosbrew.hbchannel";
#[cfg(not(test))]
const BUDGET: std::time::Duration = std::time::Duration::from_secs(3);

/// Build the SAM `applicationManager/launch` JSON payload for `app_id`.
pub fn payload(app_id: &str) -> String {
    serde_json::json!({ "id": app_id }).to_string()
}

fn is_absent_error_text(error_text: &str) -> bool {
    let lower = error_text.to_ascii_lowercase();
    lower.contains("does not exist")
        || lower.contains("not exist")
        || lower.contains("not found")
        || lower.contains("not installed")
        || lower.contains("invalid appid")
        || lower.contains("cannot find target appid")
}

/// Grade SAM's JSON reply into [`Opened`].
///
/// Absent classifications cover the real LG `usr/sbin/sam` error texts verified across webOS
/// 4.5-25 (`"app does not exist"`, `"not existing app"`, `" was not found OR Unsupported
/// Application Type"`, `"Invalid appId specified"`, `"Cannot find target appId."`).
pub fn grade(reply: &str) -> Opened {
    let value = serde_json::from_str::<serde_json::Value>(reply).ok();
    let field = |name: &str| value.as_ref().and_then(|v| v.get(name));
    if field("returnValue").and_then(serde_json::Value::as_bool) == Some(true) {
        return Opened::Launched;
    }
    let error_text = field("errorText")
        .and_then(serde_json::Value::as_str)
        .map_or_else(|| "no errorText in the reply".to_owned(), str::to_owned);
    if is_absent_error_text(&error_text) {
        Opened::Absent
    } else {
        Opened::Refused { error_text }
    }
}

#[cfg(any(feature = "devtriggers", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
enum TriggerAction {
    LaunchDefault,
    ForceAbsent,
    LaunchApp(String),
}

#[cfg(any(feature = "devtriggers", test))]
fn resolve_trigger(raw: Option<&str>) -> TriggerAction {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed == "absent" {
        return TriggerAction::ForceAbsent;
    }
    if let Some(id) = trimmed
        .strip_prefix("probe:")
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        return TriggerAction::LaunchApp(id.to_owned());
    }
    TriggerAction::LaunchDefault
}

/// Ask SAM to launch Homebrew Channel on webOS (`Unsupported` in host tests).
#[cfg(test)]
pub fn open(_app_id: Option<&str>) -> Attempt {
    plx_base::eventlog::log("updater: no LS2 bus off-device — SAM launch skipped in tests");
    Attempt {
        reply: None,
        outcome: Opened::Unsupported,
    }
}

/// Ask SAM to launch Homebrew Channel on webOS. Blocks for one LS2 round trip.
#[cfg(not(test))]
pub fn open(app_id: Option<&str>) -> Attempt {
    use super::ls2::{self, Fail};
    use std::borrow::Cow;

    #[cfg(feature = "devtriggers")]
    let target_id: Cow<'static, str> = if let Some(explicit) =
        app_id.map(str::trim).filter(|id| !id.is_empty())
    {
        Cow::Owned(explicit.to_owned())
    } else {
        match resolve_trigger(plx_base::devtrig::read("updater").as_deref()) {
            TriggerAction::ForceAbsent => {
                plx_base::eventlog::log("updater: forced absent by dev trigger");
                return Attempt {
                    reply: None,
                    outcome: Opened::Absent,
                };
            }
            TriggerAction::LaunchApp(id) => Cow::Owned(id),
            TriggerAction::LaunchDefault => Cow::Borrowed(HBC_APP_ID),
        }
    };
    #[cfg(not(feature = "devtriggers"))]
    let target_id: Cow<'static, str> = {
        let _ = app_id;
        Cow::Borrowed(HBC_APP_ID)
    };

    let payload = payload(target_id.as_ref());
    let bus = |fail: Fail| match fail {
        Fail::Timeout => Opened::Bus {
            stage: "timeout",
            code: None,
            detail: String::new(),
        },
        Fail::Setup { stage, code, detail } => Opened::Bus {
            stage,
            code,
            detail,
        },
    };
    let started = std::time::Instant::now();
    let registration = match ls2::register() {
        Ok(r) => r,
        Err(e) => {
            let outcome = bus(e.into());
            let ms = started.elapsed().as_millis();
            plx_base::eventlog::log(&format!(
                "updater: SAM launch {target_id} -> {outcome:?} in {ms}ms"
            ));
            return Attempt {
                reply: None,
                outcome,
            };
        }
    };
    match registration.call(LAUNCH_URI, &payload, BUDGET) {
        Ok(reply) => {
            let outcome = grade(&reply);
            let ms = started.elapsed().as_millis();
            plx_base::eventlog::log(&format!(
                "updater: SAM launch {target_id} -> {outcome:?} in {ms}ms"
            ));
            Attempt {
                reply: Some(reply),
                outcome,
            }
        }
        Err(fail) => {
            let outcome = bus(fail);
            let ms = started.elapsed().as_millis();
            plx_base::eventlog::log(&format!(
                "updater: SAM launch {target_id} -> {outcome:?} in {ms}ms"
            ));
            Attempt {
                reply: None,
                outcome,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_carries_only_id() {
        let raw = payload(HBC_APP_ID);
        let parsed: serde_json::Value = serde_json::from_str(&raw).expect("valid JSON");
        assert_eq!(parsed["id"], HBC_APP_ID);
        assert_eq!(parsed.as_object().unwrap().len(), 1);
    }

    #[test]
    fn grade_handles_launched_absent_and_refusals() {
        assert_eq!(
            grade(r#"{"returnValue":true,"procId":"123"}"#),
            Opened::Launched
        );
        for absent_text in [
            "app does not exist",
            "not existing app",
            "org.example.missing was not found OR Unsupported Application Type",
            "package not installed",
            "Invalid appId specified: com.example.absent",
            "Cannot find target appId.",
        ] {
            let reply = serde_json::json!({
                "returnValue": false,
                "errorCode": -1,
                "errorText": absent_text,
            })
            .to_string();
            assert_eq!(grade(&reply), Opened::Absent, "reply={absent_text}");
        }

        assert_eq!(
            grade(r#"{"returnValue":false,"errorCode":-1,"errorText":"Access denied"}"#),
            Opened::Refused {
                error_text: "Access denied".to_owned(),
            }
        );
        assert_eq!(
            grade(r#"{"returnValue":false}"#),
            Opened::Refused {
                error_text: "no errorText in the reply".to_owned(),
            }
        );
        assert_eq!(
            grade("not-json"),
            Opened::Refused {
                error_text: "no errorText in the reply".to_owned(),
            }
        );
    }

    #[test]
    fn resolve_trigger_parses_probe_absent_and_custom_id() {
        assert_eq!(resolve_trigger(None), TriggerAction::LaunchDefault);
        assert_eq!(resolve_trigger(Some("")), TriggerAction::LaunchDefault);
        assert_eq!(resolve_trigger(Some("probe\n")), TriggerAction::LaunchDefault);
        assert_eq!(resolve_trigger(Some("absent")), TriggerAction::ForceAbsent);
        assert_eq!(resolve_trigger(Some(" absent \n")), TriggerAction::ForceAbsent);
        assert_eq!(
            resolve_trigger(Some("probe:com.example.absent\n")),
            TriggerAction::LaunchApp("com.example.absent".to_owned())
        );
        assert_eq!(
            resolve_trigger(Some("probe:   ")),
            TriggerAction::LaunchDefault
        );
    }
}
