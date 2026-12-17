//! Boot probe for the updater launcher (`updater=probe` / `updater=probe:<app_id>` trigger).
//!
//! Calls `plx_os::tv::updater::open_attempt()` once after [`LEAD_IN`] on its own worker and logs
//! `updater-probe: <Opened> in <ms>ms reply=<raw>`. Trigger values of `"absent"` leave boot probing
//! inactive so an interactive menu test can exercise the absent-app fallback cleanly. Compiled only
//! with `devtriggers`.

use std::time::{Duration, Instant};

/// Boot settle time before invoking SAM launch, so the window is already up.
const LEAD_IN: Duration = Duration::from_secs(6);

#[derive(Clone, Debug, PartialEq, Eq)]
enum ProbeTarget {
    Default,
    AppId(String),
}

fn parse_probe_target(raw: &str) -> Option<ProbeTarget> {
    let trimmed = raw.trim();
    if trimmed == "probe" {
        return Some(ProbeTarget::Default);
    }
    trimmed
        .strip_prefix("probe:")
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| ProbeTarget::AppId(id.to_owned()))
}

/// Called once from `app::boot`. A no-op unless the `updater` trigger requests a boot probe.
pub(crate) fn arm_at_boot() {
    let Some(target) = plx_base::devtrig::read("updater").and_then(|v| parse_probe_target(&v))
    else {
        return;
    };
    plx_base::eventlog::log("updater-probe armed");
    if plx_base::task::spawn("updater-probe", move || run(target)).is_none() {
        plx_base::eventlog::log("updater-probe IGNORED — the worker thread could not start");
    }
}

fn run(target: ProbeTarget) {
    std::thread::sleep(LEAD_IN);
    let started = Instant::now();
    let app_id = match &target {
        ProbeTarget::Default => None,
        ProbeTarget::AppId(id) => Some(id.as_str()),
    };
    let attempt = plx_os::tv::updater::open_target_attempt(app_id);
    let ms = started.elapsed().as_millis();
    plx_base::eventlog::log(&plx_os::tv::updater::probe_line(ms, &attempt));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_probe_target_captures_default_and_custom_id_only() {
        assert_eq!(parse_probe_target("probe"), Some(ProbeTarget::Default));
        assert_eq!(parse_probe_target(" probe \n"), Some(ProbeTarget::Default));
        assert_eq!(
            parse_probe_target("probe:com.example.absent\n"),
            Some(ProbeTarget::AppId("com.example.absent".to_owned()))
        );
        assert_eq!(parse_probe_target("absent"), None);
        assert_eq!(parse_probe_target("probe:"), None);
        assert_eq!(parse_probe_target("probe:   "), None);
        assert_eq!(parse_probe_target(""), None);
    }
}
