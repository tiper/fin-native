//! Application runner for [`plx_data::update_check::UpdateCheck`].
//!
//! Owns the pure machine plus its async IO slots and executes `Load`, `Fetch`, `Persist`, and
//! `Toast` effects outside the machine boundary:
//! - Disk IO (`Load`, `Persist`) runs sequentially on `plx_base::storage_worker::submit_retained`
//!   using the shared [`super::install_files`] helpers across `plx_base::paths::update_check_dirs()`.
//! - Network fetches (`Fetch`) run on `plx_base::task::spawn_small` through
//!   [`plx_net::net::https_get_public_bounded`], requiring HTTP 200 to parse [`Feed`].
//! - Toasts (`Toast`) build the localized message on the frame thread and dispatch
//!   `plx_os::tv::toast::toast` on `spawn_small`.

use std::cmp::Reverse;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::SystemTime;

use plx_data::update_check::{
    AppVersion, Channel, DEFAULT_ENDPOINT, Event, FEED_BYTE_LIMIT, Feed, FeedAnswer, FetchFailure,
    Init, Pre, Policy, STORED_BYTE_LIMIT, Stored, UpdateCheck, UpdateEffect, UpdateView,
};
use plx_net::net::{RequestFailure, Resp};

use super::install_files;

pub(crate) const STATE_FILE_NAME: &str = "update-check.json";
pub(crate) const STATE_TEMP_FILE_NAME: &str = "update-check.json.tmp";

type GetFn = fn(&str, usize) -> Result<Resp, RequestFailure>;
type ToastFn = fn(&str);
type OpenFn = fn() -> plx_os::tv::updater::Opened;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExecMode {
    Worker,
    #[cfg(test)]
    Inline,
}

enum Slot<T> {
    Waiting(Receiver<T>),
    #[cfg(test)]
    Ready(Option<T>),
}

impl<T> Slot<T> {
    fn poll(&mut self) -> Option<Option<T>> {
        match self {
            Self::Waiting(rx) => match rx.try_recv() {
                Ok(v) => Some(Some(v)),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(None),
            },
            #[cfg(test)]
            Self::Ready(v) => Some(v.take()),
        }
    }
}

#[cfg(feature = "devtriggers")]
fn read_feed_trigger() -> Option<String> {
    plx_base::devtrig::read("update-feed")
}

#[cfg(not(feature = "devtriggers"))]
fn read_feed_trigger() -> Option<String> {
    None
}

fn fallback_dev_version() -> AppVersion {
    AppVersion {
        major: 0,
        minor: 0,
        patch: 0,
        pre: Pre::Dev,
    }
}

/// Derive boot update policy from the running binary version, store flag, and optional dev trigger.
fn policy_for(current: Option<AppVersion>, is_store: bool, dev_feed: Option<&str>) -> Policy {
    if is_store {
        return Policy {
            checks: false,
            endpoint: DEFAULT_ENDPOINT.to_owned(),
        };
    }
    if let Some(url) = dev_feed.map(str::trim).filter(|u| !u.is_empty()) {
        return Policy {
            checks: true,
            endpoint: url.to_owned(),
        };
    }
    let checks = current.is_some_and(|v| matches!(v.channel(), Channel::Stable | Channel::Rc));
    Policy {
        checks,
        endpoint: DEFAULT_ENDPOINT.to_owned(),
    }
}

/// Extract host (without userinfo, path, or query) for safe event logging.
pub(crate) fn log_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if host.is_empty() {
        "unknown"
    } else {
        host
    }
}

struct LoadedState {
    stored: Stored,
    max_seq: u64,
}

fn encode_with_seq(stored: &Stored, seq: u64) -> Vec<u8> {
    let mut bytes = stored.to_json();
    if seq > 0 && bytes.last() == Some(&b'}') {
        bytes.pop();
        let extra = format!(",\"seq\":{seq}}}");
        if bytes.len() + extra.len() <= STORED_BYTE_LIMIT {
            bytes.extend_from_slice(extra.as_bytes());
        } else {
            bytes.push(b'}');
        }
    }
    bytes
}

fn decode_valid_state(bytes: &[u8]) -> Option<(Stored, u64)> {
    #[derive(serde::Deserialize)]
    struct RawMeta {
        version: Option<u32>,
        seq: Option<u64>,
    }
    if bytes.len() > STORED_BYTE_LIMIT {
        return None;
    }
    let meta = serde_json::from_slice::<RawMeta>(bytes).ok()?;
    if meta.version != Some(1) {
        return None;
    }
    Some((Stored::from_json(bytes), meta.seq.unwrap_or(0)))
}

fn load_from_dirs(dirs: &[PathBuf]) -> LoadedState {
    let mut best: Option<((u64, Option<SystemTime>, Reverse<usize>), Stored)> = None;
    let mut max_seq = 0u64;
    for (idx, dir) in dirs.iter().enumerate() {
        let path = dir.join(STATE_FILE_NAME);
        let bytes = match install_files::read_bounded(dir, &path, false, STORED_BYTE_LIMIT) {
            Ok(bytes) => bytes,
            Err(install_files::ReadErr::Missing | install_files::ReadErr::TooLarge | install_files::ReadErr::Failed) => continue,
        };
        let Some((stored, seq)) = decode_valid_state(&bytes) else {
            continue;
        };
        max_seq = max_seq.max(seq);
        let modified = std::fs::symlink_metadata(&path)
            .ok()
            .and_then(|meta| meta.modified().ok());
        let rank = (seq, modified, Reverse(idx));
        let replace = match &best {
            None => true,
            Some((cur_rank, _)) => rank > *cur_rank,
        };
        if replace {
            best = Some((rank, stored));
        }
    }
    LoadedState {
        stored: best.map_or_else(Stored::default, |(_, s)| s),
        max_seq,
    }
}

fn persist_for_epoch(
    dirs: &[PathBuf],
    bytes: &[u8],
    epoch: &AtomicU64,
    expected_epoch: u64,
) -> Option<usize> {
    if epoch.load(Ordering::Acquire) != expected_epoch {
        return None;
    }
    for (idx, dir) in dirs.iter().enumerate() {
        if epoch.load(Ordering::Acquire) != expected_epoch {
            return None;
        }
        let path = dir.join(STATE_FILE_NAME);
        if install_files::write_atomic(dir, &path, bytes).is_ok() {
            // Clean up lower-priority fallback copies after a higher-priority write, while never
            // deleting earlier persistent state when falling back to lower-priority/temporary dirs.
            for other_dir in &dirs[idx + 1..] {
                install_files::delete_if_trusted(other_dir, &other_dir.join(STATE_FILE_NAME));
                install_files::delete_if_trusted(other_dir, &other_dir.join(STATE_TEMP_FILE_NAME));
            }
            return Some(idx);
        }
    }
    None
}

fn fetch_with(get: GetFn, url: &str) -> Result<FeedAnswer, FetchFailure> {
    let host = log_host(url);
    match get(url, FEED_BYTE_LIMIT) {
        Ok(resp) if resp.status == 200 => match Feed::parse(&resp.body) {
            Some(ref answer @ FeedAnswer::Latest(ref feed)) => {
                plx_base::eventlog::log(&format!(
                    "update: fetch host={host} status=200 latest={}",
                    feed.version
                ));
                Ok(answer.clone())
            }
            Some(FeedAnswer::NotAvailable) => {
                plx_base::eventlog::log(&format!("update: fetch host={host} status=200 available=false"));
                Ok(FeedAnswer::NotAvailable)
            }
            None => {
                plx_base::eventlog::log(&format!("update: fetch host={host} malformed"));
                Err(FetchFailure::Malformed)
            }
        },
        Ok(resp) => {
            plx_base::eventlog::log(&format!("update: fetch host={host} status={}", resp.status));
            Err(FetchFailure::HttpStatus(resp.status))
        }
        Err(failure) => {
            let detail = match (failure.curl_rc, failure.verify) {
                (Some(rc), Some(v)) => format!("curl{rc}/x509-{v}"),
                (Some(rc), None) => format!("curl{rc}"),
                (None, _) => format!("{:?}", failure.cause),
            };
            plx_base::eventlog::log(&format!("update: fetch host={host} err={detail}"));
            Err(FetchFailure::Transport)
        }
    }
}

fn deliver_toast_live(message: &str) {
    let owned = message.to_owned();
    if !plx_base::task::spawn_small("update-toast", move || {
        let outcome = plx_os::tv::toast::toast(&owned);
        plx_base::eventlog::log(&format!("update: toast {outcome:?}"));
    }) {
        plx_base::eventlog::log("update: toast IGNORED — worker thread refused");
    }
}

pub(crate) struct UpdateDriver {
    machine: UpdateCheck,
    dirs: Vec<PathBuf>,
    offered: bool,
    disabled: bool,
    exec: ExecMode,
    get: GetFn,
    toast: ToastFn,
    opener: OpenFn,
    prev_ms: Option<u32>,
    last_ui: Option<(bool, bool)>,
    written_rung: Option<usize>,
    write_seq: u64,
    load_slot: Option<Slot<LoadedState>>,
    fetch_slots: Vec<(u64, Slot<Result<FeedAnswer, FetchFailure>>)>,
    persist_slots: VecDeque<(u64, Slot<Option<usize>>)>,
    open_slot: Option<Slot<plx_os::tv::updater::Opened>>,
    erase_epoch: Arc<AtomicU64>,
}

impl UpdateDriver {
    fn boot_init_and_offered(raw_version: &str, is_store: bool, dev_feed: Option<&str>) -> (Init, bool) {
        let parsed = AppVersion::parse(raw_version);
        let policy = policy_for(parsed, is_store, dev_feed);
        let offered = policy.checks;
        let init = Init {
            current: parsed.unwrap_or_else(fallback_dev_version),
            policy,
        };
        (init, offered)
    }

    /// Production driver: reads boot version and dev policy, starts async `Load`, and latches `Booted`.
    pub(crate) fn live() -> Self {
        let raw_version = plx_plex::plex::identity::version();
        // FinNative publishes no release feed: checks stay off, as on a store install.
        let is_store = true;
        let dev_feed = read_feed_trigger();
        let (init, offered) = Self::boot_init_and_offered(raw_version, is_store, dev_feed.as_deref());
        let dirs = plx_base::paths::update_check_dirs();
        Self::start(init, dirs, offered, ExecMode::Worker, plx_net::net::https_get_public_bounded, deliver_toast_live)
    }

    /// Inert driver for controlled/replay hosts and non-update test bridges: emits no IO and offers no update.
    pub(crate) fn disabled() -> Self {
        let init = Init {
            current: fallback_dev_version(),
            policy: Policy {
                checks: false,
                endpoint: DEFAULT_ENDPOINT.to_owned(),
            },
        };
        let (mut machine, _) = UpdateCheck::new(init);
        let mut fx = Vec::new();
        machine.step(Event::Loaded(Stored::default()), &mut fx);
        Self {
            machine,
            dirs: Vec::new(),
            offered: false,
            disabled: true,
            exec: ExecMode::Worker,
            get: plx_net::net::https_get_public_bounded,
            toast: deliver_toast_live,
            opener: plx_os::tv::updater::open,
            prev_ms: None,
            last_ui: None,
            written_rung: None,
            write_seq: 0,
            load_slot: None,
            fetch_slots: Vec::new(),
            persist_slots: VecDeque::new(),
            open_slot: None,
            erase_epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    fn start(
        init: Init,
        dirs: Vec<PathBuf>,
        offered: bool,
        exec: ExecMode,
        get: GetFn,
        toast: ToastFn,
    ) -> Self {
        let (mut machine, mut fx) = UpdateCheck::new(init);
        machine.step(Event::Booted, &mut fx);
        let mut driver = Self {
            machine,
            dirs,
            offered,
            disabled: false,
            exec,
            get,
            toast,
            opener: plx_os::tv::updater::open,
            prev_ms: None,
            last_ui: None,
            written_rung: None,
            write_seq: 0,
            load_slot: None,
            fetch_slots: Vec::new(),
            persist_slots: VecDeque::new(),
            open_slot: None,
            erase_epoch: Arc::new(AtomicU64::new(0)),
        };
        driver.execute_effects(fx);
        driver
    }

    #[cfg(test)]
    pub(crate) fn inline_for_test(
        init: Init,
        dirs: Vec<PathBuf>,
        offered: bool,
        get: GetFn,
        toast: ToastFn,
    ) -> Self {
        Self::start(init, dirs, offered, ExecMode::Inline, get, toast)
    }

    #[cfg(test)]
    pub(crate) fn with_opener(mut self, opener: OpenFn) -> Self {
        self.opener = opener;
        self
    }

    #[cfg(test)]
    pub(crate) fn park_pending_open_for_test(
        &mut self,
        rx: Receiver<plx_os::tv::updater::Opened>,
    ) {
        self.open_slot = Some(Slot::Waiting(rx));
    }

    pub(crate) fn request_open(&mut self) -> bool {
        if self.disabled {
            return false;
        }
        if self.open_slot.is_some() {
            plx_base::eventlog::log("update: open ignored (already in flight)");
            return false;
        }
        let opener = self.opener;
        let slot = match self.exec {
            ExecMode::Worker => {
                let (tx, rx) = std::sync::mpsc::channel();
                if !plx_base::task::spawn_small("update-open", move || {
                    let _ = tx.send(opener());
                    plx_machine::present::wake_from_worker();
                }) {
                    plx_base::eventlog::log("update: open IGNORED — worker thread refused");
                    let (rtx, rrx) = std::sync::mpsc::channel();
                    let _ = rtx.send(plx_os::tv::updater::Opened::Bus {
                        stage: "worker",
                        code: None,
                        detail: "worker thread refused".to_owned(),
                    });
                    Slot::Waiting(rrx)
                } else {
                    Slot::Waiting(rx)
                }
            }
            #[cfg(test)]
            ExecMode::Inline => Slot::Ready(Some(opener())),
        };
        self.open_slot = Some(slot);
        true
    }

    pub(crate) fn poll_open(&mut self) -> Option<plx_os::tv::updater::Opened> {
        if self.disabled {
            return None;
        }
        let mut slot = self.open_slot.take()?;
        match slot.poll() {
            None => {
                self.open_slot = Some(slot);
                None
            }
            Some(Some(outcome)) => Some(outcome),
            Some(None) => Some(plx_os::tv::updater::Opened::Bus {
                stage: "worker",
                code: None,
                detail: "worker disconnected".to_owned(),
            }),
        }
    }

    pub(crate) fn view(&self) -> UpdateView {
        self.machine.view()
    }

    pub(crate) fn offered(&self) -> bool {
        self.offered
    }

    pub(crate) fn pump(&mut self, now_ms: u32, now_s: Option<i64>, main_ui: bool, playing: bool) {
        if self.disabled {
            return;
        }
        let mut fx = Vec::new();
        // Apply current screen visibility and playback state before async completions can toast.
        if self.last_ui != Some((main_ui, playing)) {
            self.last_ui = Some((main_ui, playing));
            self.machine.step(
                Event::MainUi {
                    shown: main_ui,
                    playing,
                },
                &mut fx,
            );
        }
        if let Some(mut slot) = self.load_slot.take() {
            match slot.poll() {
                None => self.load_slot = Some(slot),
                Some(Some(loaded)) => {
                    self.write_seq = self.write_seq.max(loaded.max_seq);
                    self.machine.step(Event::Loaded(loaded.stored), &mut fx);
                }
                Some(None) => self.machine.step(Event::Loaded(Stored::default()), &mut fx),
            }
        }
        let mut pending_fetches = Vec::with_capacity(self.fetch_slots.len());
        for (tag, mut slot) in std::mem::take(&mut self.fetch_slots) {
            match slot.poll() {
                None => pending_fetches.push((tag, slot)),
                Some(Some(result)) => {
                    self.machine.step(Event::Fetched { tag, now_s, result }, &mut fx);
                }
                Some(None) => {
                    self.machine.step(
                        Event::Fetched {
                            tag,
                            now_s,
                            result: Err(FetchFailure::Transport),
                        },
                        &mut fx,
                    );
                }
            }
        }
        self.fetch_slots = pending_fetches;

        let mut pending_persists = VecDeque::with_capacity(self.persist_slots.len());
        for (tag, mut slot) in std::mem::take(&mut self.persist_slots) {
            match slot.poll() {
                None => pending_persists.push_back((tag, slot)),
                Some(Some(rung)) => {
                    if let Some(idx) = rung {
                        if self.written_rung != Some(idx) {
                            self.written_rung = Some(idx);
                            if let Some(dir) = self.dirs.get(idx) {
                                plx_base::eventlog::log(&format!(
                                    "update: state saved in rung={idx} dir={}",
                                    dir.display()
                                ));
                            }
                        }
                    } else {
                        plx_base::eventlog::log("update: state persist refused on every candidate dir");
                    }
                    self.machine.step(
                        Event::Persisted {
                            tag,
                            ok: rung.is_some(),
                        },
                        &mut fx,
                    );
                }
                Some(None) => {
                    self.machine.step(Event::Persisted { tag, ok: false }, &mut fx);
                }
            }
        }
        self.persist_slots = pending_persists;

        let dt_ms = match self.prev_ms {
            None => 0,
            Some(prev) => now_ms.wrapping_sub(prev),
        };
        self.prev_ms = Some(now_ms);
        self.machine.step(Event::Tick { dt_ms, now_s }, &mut fx);
        self.execute_effects(fx);
    }

    pub(crate) fn resumed(&mut self) {
        if self.disabled {
            return;
        }
        let mut fx = Vec::new();
        self.machine.step(Event::Resumed, &mut fx);
        self.execute_effects(fx);
    }

    pub(crate) fn set_enabled(&mut self, on: bool) {
        if self.disabled {
            return;
        }
        let mut fx = Vec::new();
        self.machine.step(Event::Enabled(on), &mut fx);
        self.execute_effects(fx);
    }

    pub(crate) fn menu_shown(&mut self) {
        if self.disabled {
            return;
        }
        let mut fx = Vec::new();
        self.machine.step(Event::MenuShown, &mut fx);
        self.execute_effects(fx);
    }

    pub(crate) fn erased(&mut self) {
        if self.disabled {
            return;
        }
        // Invalidate any Persist closures already queued in storage_worker before dropping slots.
        self.erase_epoch.fetch_add(1, Ordering::Release);
        let mut fx = Vec::new();
        self.machine.step(Event::Erased, &mut fx);
        // Drop pre-erase fetch/persist answers; keep load_slot so a still-pending initial Load
        // still completes the Loading->Ready transition and honours pending_erased.
        self.fetch_slots.clear();
        self.persist_slots.clear();
        self.open_slot = None;
        self.written_rung = None;
        self.execute_effects(fx);
    }

    fn execute_effects(&mut self, fx: Vec<UpdateEffect>) {
        if self.disabled {
            return;
        }
        let mut newest_toast: Option<AppVersion> = None;
        for eff in fx {
            match eff {
                UpdateEffect::Load => {
                    let dirs = self.dirs.clone();
                    self.load_slot = Some(self.spawn_storage(move || load_from_dirs(&dirs)));
                }
                UpdateEffect::Fetch { tag, url } => {
                    let get = self.get;
                    let slot = match self.exec {
                        ExecMode::Worker => {
                            let (tx, rx) = std::sync::mpsc::channel();
                            let _ = plx_base::task::spawn_small("update-check", move || {
                                let _ = tx.send(fetch_with(get, &url));
                                plx_machine::present::wake_from_worker();
                            });
                            Slot::Waiting(rx)
                        }
                        #[cfg(test)]
                        ExecMode::Inline => Slot::Ready(Some(fetch_with(get, &url))),
                    };
                    self.fetch_slots.push((tag, slot));
                }
                UpdateEffect::Persist { tag, stored } => {
                    let dirs = self.dirs.clone();
                    self.write_seq = self.write_seq.saturating_add(1).max(1);
                    let bytes = encode_with_seq(&stored, self.write_seq);
                    let epoch = Arc::clone(&self.erase_epoch);
                    let expected = epoch.load(Ordering::Acquire);
                    let slot = self.spawn_storage(move || persist_for_epoch(&dirs, &bytes, &epoch, expected));
                    self.persist_slots.push_back((tag, slot));
                }
                UpdateEffect::Toast { latest } => {
                    newest_toast = Some(newest_toast.map_or(latest, |prev| prev.max(latest)));
                }
            }
        }
        if let Some(latest) = newest_toast {
            let msg = plx_os::i18n::msg::update_toast(&latest.to_string());
            (self.toast)(&msg);
        }
    }

    fn spawn_storage<T: Send + 'static>(&self, job: impl FnOnce() -> T + Send + 'static) -> Slot<T> {
        match self.exec {
            ExecMode::Worker => {
                let (tx, rx) = std::sync::mpsc::channel();
                let _ = plx_base::storage_worker::submit_retained(move || {
                    let _ = tx.send(job());
                    plx_machine::present::wake_from_worker();
                });
                Slot::Waiting(rx)
            }
            #[cfg(test)]
            ExecMode::Inline => Slot::Ready(Some(job())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    thread_local! {
        static TOASTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    fn record_toast(msg: &str) {
        TOASTS.with(|t| t.borrow_mut().push(msg.to_owned()));
    }

    fn take_toasts() -> Vec<String> {
        TOASTS.with(|t| std::mem::take(&mut *t.borrow_mut()))
    }

    fn v(s: &str) -> AppVersion {
        AppVersion::parse(s).expect("valid version")
    }

    fn resp(status: u16, body: &[u8]) -> Result<Resp, RequestFailure> {
        Ok(Resp {
            status,
            body: body.to_vec(),
            peer_pin: None,
            etag: None,
        })
    }

    fn get_new(url: &str, _max: usize) -> Result<Resp, RequestFailure> {
        assert_eq!(url, DEFAULT_ENDPOINT);
        resp(
            200,
            br#"{"schema":1,"channel":"stable","version":"0.12.0","release_url":"https://plyn.tv/install/"}"#,
        )
    }

    fn get_404(_url: &str, _max: usize) -> Result<Resp, RequestFailure> {
        resp(404, b"not found")
    }

    fn get_not_available(_url: &str, _max: usize) -> Result<Resp, RequestFailure> {
        resp(200, br#"{"schema":1,"available":false}"#)
    }

    struct TempRoot(PathBuf);
    impl TempRoot {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("plx-upd-test-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn policy_gates_channels_store_and_dev_feed_trigger() {
        let stable = Some(v("0.10.0"));
        let rc = Some(v("0.11.0-rc.1"));
        let nightly = Some(v("0.11.0-nightly-20261217"));
        let dev = Some(v("0.11.0-dev"));
        assert!(policy_for(stable, false, None).checks);
        assert!(policy_for(rc, false, None).checks);
        assert!(!policy_for(nightly, false, None).checks);
        assert!(!policy_for(dev, false, None).checks);
        assert!(!policy_for(None, false, None).checks);
        assert!(!policy_for(stable, true, None).checks);
        assert!(!policy_for(stable, true, Some("http://127.0.0.1:8080/latest.json")).checks);
        let forced = policy_for(dev, false, Some("  http://127.0.0.1:8080/latest.json\n"));
        assert!(forced.checks);
        assert_eq!(forced.endpoint, "http://127.0.0.1:8080/latest.json");

        assert!(UpdateDriver::boot_init_and_offered("0.10.0", false, None).1);
        assert!(UpdateDriver::boot_init_and_offered("0.11.0-rc.1", false, None).1);
        assert!(!UpdateDriver::boot_init_and_offered("0.11.0-nightly-20261217", false, None).1);
        assert!(!UpdateDriver::boot_init_and_offered("0.11.0-dev", false, None).1);
        assert!(!UpdateDriver::boot_init_and_offered("0.10.0", true, None).1);
        assert!(UpdateDriver::boot_init_and_offered("0.11.0-dev", false, Some("http://127.0.0.1:8080/latest.json")).1);
    }

    #[test]
    fn log_host_strips_credentials_path_and_query() {
        assert_eq!(
            log_host("https://user:pw@plyn.tv/releases/latest.json?token=secret#frag"),
            "plyn.tv"
        );
        assert_eq!(log_host("http://127.0.0.1:32400/releases/latest.json"), "127.0.0.1:32400");
        assert_eq!(log_host(""), "unknown");
    }

    #[test]
    fn driver_loads_fetches_toasts_persists_and_preserves_cache_on_404_or_not_available() {
        let _serial = plx_base::testlock::serial();
        let _en = plx_os::i18n::language_on_this_thread_for_test(plx_os::i18n::Preference::En);
        let _ = take_toasts();
        let root = TempRoot::new("roundtrip");
        let dir1 = root.0.join("r1");
        let dir2 = root.0.join("r2");
        // Make r1 unwritable as a file blocking dir creation so r2 takes the write.
        std::fs::write(&dir1, b"blocked").unwrap();
        let init = Init {
            current: v("0.11.0"),
            policy: Policy {
                checks: true,
                endpoint: DEFAULT_ENDPOINT.to_owned(),
            },
        };
        let t0 = 1_700_000_000;
        let mut driver = UpdateDriver::inline_for_test(
            init.clone(),
            vec![dir1.clone(), dir2.clone()],
            true,
            get_new,
            record_toast,
        );
        // Pump 1: Loaded -> Tick starts Fetch.
        driver.pump(16, Some(t0), false, false);
        assert_eq!(driver.view().offer, None);
        // Pump 2: Fetched lands (while on login screen -> no toast yet).
        driver.pump(32, Some(t0 + 1), false, false);
        let view = driver.view();
        assert_eq!(view.offer.as_ref().map(|o| (o.latest, o.dot)), Some((v("0.12.0"), true)));
        assert!(take_toasts().is_empty(), "toast deferred off main UI");
        // Pump 3: Enter main UI -> toast fires once, Persist queues.
        driver.pump(48, Some(t0 + 2), true, false);
        assert_eq!(take_toasts().len(), 1);
        // Pump 4: Persist completes, no second toast.
        driver.pump(64, Some(t0 + 3), true, false);
        assert!(take_toasts().is_empty());
        let saved = std::fs::read(dir2.join(STATE_FILE_NAME)).expect("saved to fallback rung");
        let decoded = Stored::from_json(&saved);
        assert_eq!(decoded.latest, Some(v("0.12.0")));
        assert_eq!(decoded.toasted, Some(v("0.12.0")));

        // Reboot later with HTTP 404 or available:false: cached 0.12.0 is preserved and not re-toasted.
        for fail_get in [get_404 as GetFn, get_not_available as GetFn] {
            let _ = take_toasts();
            let mut after = UpdateDriver::inline_for_test(
                init.clone(),
                vec![dir1.clone(), dir2.clone()],
                true,
                fail_get,
                record_toast,
            );
            after.pump(16, Some(t0 + 90_000), true, false);
            after.pump(32, Some(t0 + 90_001), true, false);
            after.pump(48, Some(t0 + 90_002), true, false);
            assert_eq!(
                after.view().offer.as_ref().map(|o| o.latest),
                Some(v("0.12.0")),
                "cached latest survives 404 and available:false"
            );
            assert!(take_toasts().is_empty(), "already-toasted version does not re-toast");
        }
    }

    #[test]
    fn stale_erase_epoch_prevents_queued_persist_from_recreating_state() {
        let root = TempRoot::new("erase_epoch");
        let dir = root.0.join("r1");
        let epoch = Arc::new(AtomicU64::new(0));
        let expected = epoch.load(Ordering::Acquire);
        let bytes = Stored {
            enabled: false,
            ..Stored::default()
        }
        .to_json();

        assert_eq!(persist_for_epoch(std::slice::from_ref(&dir), &bytes, &epoch, expected), Some(0));
        let path = dir.join(STATE_FILE_NAME);
        assert!(path.exists());

        std::fs::remove_file(&path).unwrap();
        epoch.fetch_add(1, Ordering::Release);
        assert_eq!(
            persist_for_epoch(std::slice::from_ref(&dir), &bytes, &epoch, expected),
            None,
            "stale Persist after erase epoch bump must not write update-check.json"
        );
        assert!(!path.exists());

        let mut driver = UpdateDriver::inline_for_test(
            Init {
                current: v("0.11.0"),
                policy: Policy {
                    checks: false,
                    endpoint: DEFAULT_ENDPOINT.to_owned(),
                },
            },
            vec![dir.clone()],
            true,
            get_new,
            record_toast,
        );
        let captured = Arc::clone(&driver.erase_epoch);
        let before = captured.load(Ordering::Acquire);
        driver.erased();
        assert_eq!(captured.load(Ordering::Acquire), before + 1);
        assert_eq!(
            persist_for_epoch(std::slice::from_ref(&dir), &bytes, &captured, before),
            None
        );
        assert!(!path.exists());
    }

    #[test]
    fn fallback_dir_opt_out_outranks_stale_earlier_dir_on_reload() {
        let _serial = plx_base::testlock::serial();
        let root = TempRoot::new("fallback_opt_out");
        let dir1 = root.0.join("r1");
        let dir2 = root.0.join("r2");
        std::fs::create_dir_all(&dir1).unwrap();
        let stale = Stored {
            enabled: true,
            ..Stored::default()
        };
        std::fs::write(dir1.join(STATE_FILE_NAME), encode_with_seq(&stale, 1)).unwrap();

        // Make dir1 read-only AND block STATE_TEMP_FILE_NAME with a non-empty dir so Persist falls
        // back to dir2 and cannot unlink the stale dir1 file under non-root (or root).
        std::fs::create_dir_all(dir1.join(STATE_TEMP_FILE_NAME).join("keep")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        struct RestorePerm(PathBuf);
        impl Drop for RestorePerm {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }
        let _restore = RestorePerm(dir1.clone());
        std::fs::set_permissions(&dir1, std::fs::Permissions::from_mode(0o555)).unwrap();

        let init = Init {
            current: v("0.11.0"),
            policy: Policy {
                checks: true,
                endpoint: DEFAULT_ENDPOINT.to_owned(),
            },
        };
        let mut driver = UpdateDriver::inline_for_test(
            init.clone(),
            vec![dir1.clone(), dir2.clone()],
            true,
            get_not_available,
            record_toast,
        );
        driver.pump(16, Some(1_700_000_000), false, false);
        driver.set_enabled(false);
        driver.pump(32, Some(1_700_000_001), false, false);
        assert!(dir2.join(STATE_FILE_NAME).exists());

        // Reloading from [dir1, dir2] must select the newer dir2 opt-out over stale dir1.
        let mut reloaded = UpdateDriver::inline_for_test(
            init,
            vec![dir1, dir2],
            true,
            get_not_available,
            record_toast,
        );
        reloaded.pump(16, Some(1_700_000_010), false, false);
        assert!(!reloaded.view().enabled, "newer fallback opt-out must survive restart");
    }

    #[test]
    fn failed_persist_retries_when_directory_becomes_writable() {
        let _serial = plx_base::testlock::serial();
        let root = TempRoot::new("persist_retry");
        let blocked = root.0.join("blocked");
        // Occupy blocked as a regular file so write_atomic refuses every candidate dir.
        std::fs::write(&blocked, b"file").unwrap();

        let init = Init {
            current: v("0.11.0"),
            policy: Policy {
                checks: false,
                endpoint: DEFAULT_ENDPOINT.to_owned(),
            },
        };
        let mut driver = UpdateDriver::inline_for_test(
            init,
            vec![blocked.clone()],
            true,
            get_not_available,
            record_toast,
        );
        driver.pump(16, Some(1_700_000_000), false, false);
        driver.set_enabled(false);
        driver.pump(32, Some(1_700_000_001), false, false);
        assert!(!driver.view().enabled);
        assert!(!blocked.is_dir());

        // Free the candidate path and advance past PERSIST_RETRY_MS.
        std::fs::remove_file(&blocked).unwrap();
        driver.pump(32 + plx_data::update_check::PERSIST_RETRY_MS, Some(1_700_000_032), false, false);
        let saved = std::fs::read(blocked.join(STATE_FILE_NAME)).expect("retried save succeeded");
        assert!(!Stored::from_json(&saved).enabled);
    }

    #[test]
    fn fetch_completing_on_frame_entering_playback_or_leaving_main_ui_does_not_toast() {
        let _serial = plx_base::testlock::serial();
        let _en = plx_os::i18n::language_on_this_thread_for_test(plx_os::i18n::Preference::En);
        let _ = take_toasts();
        let root = TempRoot::new("stale_mainui");
        let dir = root.0.join("r1");

        let init = Init {
            current: v("0.11.0"),
            policy: Policy {
                checks: true,
                endpoint: DEFAULT_ENDPOINT.to_owned(),
            },
        };
        let mut driver = UpdateDriver::inline_for_test(
            init,
            vec![dir],
            true,
            get_new,
            record_toast,
        );
        // Pump 1 (main_ui=true, playing=false): Load completes and Fetch queues into fetch_slots.
        driver.pump(16, Some(1_700_000_000), true, false);
        assert_eq!(driver.fetch_slots.len(), 1);
        assert!(take_toasts().is_empty());

        // On the very same pump where playing turns true, Fetched completes: no toast!
        driver.pump(32, Some(1_700_000_001), true, true);
        assert!(take_toasts().is_empty(), "current frame playing=true must block toast on Fetched");
        assert_eq!(driver.view().offer.as_ref().map(|o| o.latest), Some(v("0.12.0")));

        // Once back in main UI with playing=false, the deferred toast fires once.
        driver.pump(48, Some(1_700_000_002), true, false);
        assert_eq!(take_toasts().len(), 1);
    }

    #[test]
    fn fallback_save_preserves_earlier_persistent_copy_and_primary_save_cleans_later_fallback() {
        let _serial = plx_base::testlock::serial();
        let root = TempRoot::new("preserve_persistent");
        let dir1 = root.0.join("persistent");
        let dir2 = root.0.join("temp");
        std::fs::create_dir_all(&dir1).unwrap();
        let saved1 = Stored {
            enabled: false,
            ..Stored::default()
        };
        std::fs::write(dir1.join(STATE_FILE_NAME), encode_with_seq(&saved1, 1)).unwrap();

        // Block dir1 atomic writes while leaving dir1 itself deletable if cleanup ever tried.
        let dir1_tmp = dir1.join(STATE_TEMP_FILE_NAME);
        std::fs::create_dir_all(dir1_tmp.join("keep")).unwrap();
        let epoch = Arc::new(AtomicU64::new(0));
        let expected = epoch.load(Ordering::Acquire);
        let dirs = vec![dir1.clone(), dir2.clone()];
        let saved2 = Stored {
            enabled: false,
            checked_at_s: Some(1_700_000_000),
            ..Stored::default()
        };
        assert_eq!(
            persist_for_epoch(&dirs, &encode_with_seq(&saved2, 2), &epoch, expected),
            Some(1),
            "falls back to dir2"
        );
        assert!(
            dir1.join(STATE_FILE_NAME).exists(),
            "falling back to temporary dir2 must preserve dir1 persistent copy across reboots"
        );
        assert!(dir2.join(STATE_FILE_NAME).exists());

        // When primary dir1 recovers later, saving to dir1 cleans up the stale fallback in dir2.
        std::fs::remove_dir_all(&dir1_tmp).unwrap();
        assert_eq!(
            persist_for_epoch(&dirs, &encode_with_seq(&saved2, 3), &epoch, expected),
            Some(0)
        );
        assert!(dir1.join(STATE_FILE_NAME).exists());
        assert!(!dir2.join(STATE_FILE_NAME).exists());
    }

    #[test]
    fn cached_offer_and_newer_fetch_entering_main_ui_deliver_only_newest_toast() {
        let _serial = plx_base::testlock::serial();
        let _en = plx_os::i18n::language_on_this_thread_for_test(plx_os::i18n::Preference::En);
        let _ = take_toasts();
        let root = TempRoot::new("coalesce_toast");
        let dir = root.0.join("r1");
        std::fs::create_dir_all(&dir).unwrap();
        let cached = Stored {
            enabled: true,
            latest: Some(v("0.11.5")),
            toasted: None,
            ..Stored::default()
        };
        std::fs::write(dir.join(STATE_FILE_NAME), encode_with_seq(&cached, 1)).unwrap();

        let init = Init {
            current: v("0.11.0"),
            policy: Policy {
                checks: true,
                endpoint: DEFAULT_ENDPOINT.to_owned(),
            },
        };
        let mut driver = UpdateDriver::inline_for_test(
            init,
            vec![dir],
            true,
            get_new,
            record_toast,
        );
        // Pump 1 off main UI: Loaded sees cached 0.11.5 and queues Fetch for 0.12.0.
        driver.pump(16, Some(1_700_000_000), false, false);
        assert_eq!(driver.fetch_slots.len(), 1);
        assert!(take_toasts().is_empty());

        // Pump 2 enters main UI on the exact frame Fetched(0.12.0) lands: only ONE toast for 0.12.0.
        driver.pump(32, Some(1_700_000_001), true, false);
        let toasts = take_toasts();
        assert_eq!(toasts.len(), 1, "expected single coalesced toast, got {toasts:?}");
        assert!(toasts[0].contains("0.12.0"), "expected newest version in toast: {toasts:?}");
        assert!(!toasts[0].contains("0.11.5"), "stale cached version must not toast: {toasts:?}");
    }

    #[test]
    fn every_shipped_language_fits_the_update_toast() {
        const LIMIT: usize = 120;
        const LINE: usize = 40;
        const LINES: usize = 3;
        for language in plx_os::i18n::SHIPPED {
            let _guard = plx_os::i18n::language_on_this_thread_for_test(language);
            let tag = language.tag();
            let text = plx_os::i18n::msg::update_toast("0.11.0");
            assert!(!text.trim().is_empty(), "{tag}: empty");
            assert!(!text.contains('\n'), "{tag}: unexpected newline: {text}");
            let length = text.chars().count();
            assert!(length <= LIMIT, "{tag}: {length} chars, over {LIMIT}: {text}");
            assert!(text.contains("0.11.0"), "{tag}: must carry version: {text}");
            let mut lines = 1;
            let mut width = 0;
            for word in text.split_whitespace() {
                let w = word.chars().count();
                if width != 0 && width + 1 + w > LINE {
                    lines += 1;
                    width = w;
                } else {
                    width += if width == 0 { w } else { 1 + w };
                }
            }
            assert!(lines <= LINES, "{tag}: wraps to {lines} lines at {LINE}: {text}");
        }
    }

    #[test]
    fn request_open_is_single_flight_and_clears_on_erase() {
        use plx_os::tv::updater::Opened;
        fn open_absent() -> Opened {
            Opened::Absent
        }
        let init = Init {
            current: v("0.11.0"),
            policy: Policy {
                checks: true,
                endpoint: DEFAULT_ENDPOINT.to_owned(),
            },
        };
        let mut driver = UpdateDriver::inline_for_test(
            init,
            Vec::new(),
            true,
            get_new,
            record_toast,
        )
        .with_opener(open_absent);

        assert!(driver.request_open());
        assert!(!driver.request_open(), "in-flight open refuses second request");
        assert_eq!(driver.poll_open(), Some(Opened::Absent));
        assert_eq!(driver.poll_open(), None);

        let (_tx, rx) = std::sync::mpsc::channel::<Opened>();
        driver.park_pending_open_for_test(rx);
        assert!(!driver.request_open());
        driver.erased();
        assert_eq!(driver.poll_open(), None, "erased clears pending open slot");
        assert!(driver.request_open(), "open works again after erase");
    }
}
