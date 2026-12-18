//! Application controller for launching the platform updater and presenting the fallback Alert.

#![deny(clippy::wildcard_enum_match_arm)]

use plx_machine::machine::{MachineId, NavOp};
use plx_os::tv::updater::Opened;
use plx_screens::registry::AppArg;
use plx_ui::containers::modal::Style;
use plx_ui::dispatch::Dispatcher;

use super::bridge::{AppHost, Bridge};

/// Start an asynchronous attempt to launch the platform's updater (Homebrew Channel on webOS).
pub(crate) fn open_update(bridge: &mut Bridge<'_>) {
    let _ = bridge.update_request_open();
}

/// Handle a settled updater-launch result on the frame thread, presenting `UpdatePanel` only
/// when the platform did not launch the updater and the main UI still holds an active offer.
pub(crate) fn handle_opened(
    pages: &mut Dispatcher<AppHost>,
    has_offer: bool,
    main_ui: bool,
    playing: bool,
    outcome: Opened,
) -> bool {
    plx_base::eventlog::log(&format!("update: open outcome={outcome:?}"));
    match outcome {
        Opened::Launched => false,
        Opened::Absent | Opened::Refused { .. } | Opened::Bus { .. } | Opened::Unsupported => {
            if main_ui && !playing && has_offer && !super::bridge::update_panel_up(pages) {
                pages.nav.next_style = Style::Alert;
                pages.request(MachineId::Nav, NavOp::Present(AppArg::UpdatePanel));
                true
            } else {
                plx_base::eventlog::log("update: fallback panel skipped (route/offer changed or already open)");
                false
            }
        }
    }
}
