//! Launch the television's package updater (Homebrew Channel on webOS) from an explicit user
//! action, as everything outside the port sees it.
//!
//! **Blocking.** One platform round trip, so [`open`] and [`open_attempt`] must run on a worker,
//! never on the frame thread; [`open_attempt`] asserts that itself
//! (`plx_base::task::assert_may_block`).
//!
//! **Without a platform bus** (desktop simulator, Tizen, `hosted-entry` Store builds, or host
//! tests) nothing here touches a launcher: a log line and [`Opened::Unsupported`].

/// Outcome of asking the platform to open where Plyn updates are installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Opened {
    /// SAM accepted `launch` for the updater package.
    Launched,
    /// The target application is not installed / unknown to SAM.
    Absent,
    /// SAM answered and refused for another reason (for example, ACL or policy refusal).
    Refused { error_text: String },
    /// Registration or send failed, or the sent call timed out without a reply.
    /// A timeout leaves the launch outcome unknown: the updater may already have opened.
    Bus {
        stage: &'static str,
        code: Option<i32>,
        detail: String,
    },
    /// This platform or build flavour has no updater launcher (`desktop`, `tizen`, `hosted-entry`).
    Unsupported,
}

/// One launch attempt, keeping the platform's raw JSON reply alongside the graded [`Opened`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub reply: Option<String>,
    pub outcome: Opened,
}

/// Ask the platform to open its updater application. Blocks for one platform round trip.
pub fn open() -> Opened {
    open_attempt().outcome
}

/// One attempt returning both raw reply (when any) and [`Opened`]. Blocks for one round trip.
pub fn open_attempt() -> Attempt {
    let _block = plx_base::task::assert_may_block(
        const { &plx_base::task::BlockingLabel::new("LS2 updater") },
    );
    (super::services().system.open_updater)(None)
}

/// Dev-probe attempt targeting an explicit captured app id (or the platform default when `None`).
/// Blocks for one round trip.
#[cfg(any(feature = "devtriggers", test, feature = "test-support"))]
pub fn open_target_attempt(app_id: Option<&str>) -> Attempt {
    let _block = plx_base::task::assert_may_block(
        const { &plx_base::task::BlockingLabel::new("LS2 updater") },
    );
    (super::services().system.open_updater)(app_id)
}

/// Default answer when a platform or build does not wire an updater launcher.
pub(super) fn open_without_port(_app_id: Option<&str>) -> Attempt {
    plx_base::eventlog::log("updater: no platform port — updater launch unsupported");
    Attempt {
        reply: None,
        outcome: Opened::Unsupported,
    }
}

/// One structured log line for the boot probe, keeping refusals and raw replies un-summarized.
#[cfg(any(feature = "devtriggers", test, feature = "test-support"))]
pub fn probe_line(ms: u128, attempt: &Attempt) -> String {
    let reply = attempt.reply.as_deref().unwrap_or("none");
    format!(
        "updater-probe: {:?} in {ms}ms reply={reply}",
        attempt.outcome
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_device_answers_unsupported() {
        assert_eq!(open(), Opened::Unsupported);
        assert_eq!(
            open_attempt(),
            Attempt {
                reply: None,
                outcome: Opened::Unsupported,
            }
        );
        assert_eq!(
            open_target_attempt(Some("com.example.absent")),
            Attempt {
                reply: None,
                outcome: Opened::Unsupported,
            }
        );
    }

    #[test]
    fn probe_line_formats_reply_and_none() {
        let with_reply = Attempt {
            reply: Some(r#"{"returnValue":true}"#.to_owned()),
            outcome: Opened::Launched,
        };
        assert_eq!(
            probe_line(42, &with_reply),
            r#"updater-probe: Launched in 42ms reply={"returnValue":true}"#
        );

        let without_reply = Attempt {
            reply: None,
            outcome: Opened::Unsupported,
        };
        assert_eq!(
            probe_line(7, &without_reply),
            "updater-probe: Unsupported in 7ms reply=none"
        );
    }
}
