//! Bounded stale-while-revalidate lane. Cached pixels reach the render queue immediately;
//! slow or offline servers cannot occupy a demand decoder or the main-thread store lock.
//! Only idle source periods start refreshes. A key gets at most one attempt per account epoch
//! within the bounded recent-attempt set, so revisiting stale art cannot hammer an offline PMS.

use plx_os::imgcache::DiskKey;
use std::collections::{HashSet, VecDeque};
use std::sync::{Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const QUEUE_CAP: usize = 32;
const RECENT_CAP: usize = 8192;
/// Wait this long after the last moving-layout frame before revalidating stale disk-cache entries
/// so background HTTPS fetches and full RGBA verification decodes never compete with scrolling.
const MOTION_GRACE_MS: u64 = 2000;

struct Job {
    client: &'static plx_plex::plex::Client,
    path: String,
    key: DiskKey,
    epoch: u64,
    token_gen: u32,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    seen: HashSet<DiskKey>,
    order: VecDeque<DiskKey>,
    epoch: u64,
    running: bool,
    quiet_until_ms: u64,
}
impl Queue {
    fn push(&mut self, job: Job) -> bool {
        if !self.running || job.epoch < self.epoch { return false; }
        if self.epoch != job.epoch {
            self.jobs.clear();
            self.seen.clear();
            self.order.clear();
            self.epoch = job.epoch;
        }
        if self.jobs.len() >= QUEUE_CAP || self.seen.contains(&job.key) { return false; }
        if self.order.len() == RECENT_CAP {
            if let Some(old) = self.order.pop_front() { self.seen.remove(&old); }
        }
        self.seen.insert(job.key.clone());
        self.order.push_back(job.key.clone());
        self.jobs.push_back(job);
        true
    }

    fn note_motion(&mut self, now_ms: u64) {
        self.quiet_until_ms = self.quiet_until_ms.max(now_ms.saturating_add(MOTION_GRACE_MS));
    }

    fn ready_at(&self, now_ms: u64) -> bool {
        !self.jobs.is_empty() && now_ms >= self.quiet_until_ms
    }
}

static QUEUE: Mutex<Option<Queue>> = Mutex::new(None);
static READY: Condvar = Condvar::new();
static WORKER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

fn now_ms() -> u64 {
    plx_base::diag::heartbeat::now_us() / 1000
}

pub(super) fn note_motion(now_ms: u64) {
    if let Ok(mut q) = QUEUE.try_lock() {
        if let Some(q) = q.as_mut() {
            q.note_motion(now_ms);
        }
    }
}

pub(super) fn enqueue(client: &'static plx_plex::plex::Client, path: String, key: DiskKey, epoch: u64, token_gen: u32) {
    if epoch != plx_os::imgcache::generation() { return; }
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if q.as_mut().is_some_and(|q| q.push(Job { client, path, key, epoch, token_gen })) {
        READY.notify_one();
    }
}

pub(super) fn init() {
    *QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Queue { running: true, ..Default::default() });
    let worker = plx_base::task::spawn("image-refresh", run);
    if worker.is_none() {
        QUEUE.lock().unwrap_or_else(|e| e.into_inner()).as_mut().unwrap().running = false;
    }
    *WORKER.lock().unwrap_or_else(|e| e.into_inner()) = worker;
}

pub(super) fn shutdown() {
    if let Some(q) = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        q.running = false;
        q.jobs.clear();
    }
    READY.notify_all();
    if let Some(h) = WORKER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        plx_base::task::join("image-refresh", h);
    }
}

enum IdleWork {
    Exit,
    Refresh(Job),
    FlushIdleWrites,
}

fn next_work_with(
    mut ready_for_refresh: impl FnMut(&Queue) -> bool,
    mut idle_writes_due: impl FnMut() -> bool,
    wait_timeout: Duration,
) -> IdleWork {
    let mut guard = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let Some(q) = guard.as_mut() else { return IdleWork::Exit; };
        if !q.running { return IdleWork::Exit; }
        if ready_for_refresh(q) {
            return IdleWork::Refresh(q.jobs.pop_front().unwrap());
        }
        if idle_writes_due() {
            return IdleWork::FlushIdleWrites;
        }
        guard = READY.wait_timeout(guard, wait_timeout)
            .map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0);
    }
}

fn run() {
    plx_base::task::lower_priority(15);
    loop {
        let job = match next_work_with(
            |q| q.ready_at(now_ms()) && super::store_idle() && plx_ui::tex::pending_bytes() == 0,
            plx_os::imgcache::idle_writes_due,
            Duration::from_millis(250),
        ) {
            IdleWork::Exit => return,
            IdleWork::FlushIdleWrites => {
                plx_os::imgcache::flush_idle_writes();
                continue;
            }
            IdleWork::Refresh(job) => job,
        };
        if job.epoch != plx_os::imgcache::generation() || !grant_is_current(&job) { continue; }
        // A deck card's cover or composite is not a transcode: it is re-BAKED, which fetches its
        // sources from the server again (a re-bake never reads the cached logo, so a replaced one
        // reaches the card) and writes only what came back whole. Anything else is refreshed as the
        // one transcode it is.
        if super::workers::rebake(job.client, &job.path, job.epoch, job.token_gen) { continue; }
        // Failed refresh leaves both the cached file and already-published texture untouched.
        if let Some(bytes) = super::fetch_image(job.client, &job.path) {
            let (mut w, mut h) = (0, 0);
            let px = plx_gfx::img::img_decode_rgba(bytes.as_ptr(), bytes.len() as i32, &mut w, &mut h);
            if !px.is_null() {
                plx_gfx::img::img_free(px);
                plx_os::imgcache::write_at(job.epoch, &job.key, &bytes);
            }
        }
    }
}

/// Profile changes retain disk images but retire their old request credentials. A client can
/// also be replaced at a new origin without changing the account's disk-cache epoch.
fn grant_is_current(job: &Job) -> bool {
    plx_plex::plex::client_for(job.client.id()).is_some_and(|live|
        std::ptr::eq(live, job.client) && live.token_gen() == job.token_gen)
}

/// Arm the lane without its worker: `enqueue` queues, nothing runs. Callers hold
/// `plx_base::testlock::serial()` (the queue is a process global).
#[cfg(test)]
pub(super) fn arm_for_test() {
    *QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Queue { running: true, ..Default::default() });
}

/// Take down what `enqueue` queued since `arm_for_test`, as the request paths, and disarm.
#[cfg(test)]
pub(super) fn take_queued_for_test() -> Vec<String> {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).take().map_or_else(Vec::new, |q| q.jobs.into_iter().map(|j| j.path).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn job(client: &'static plx_plex::plex::Client, i: usize, epoch: u64) -> Job {
        let path = format!("/photo/:/transcode?url=%2Fthumb%2F{i}&width=250&height=375");
        Job { client, key: plx_os::imgcache::classify("fixture", &path).unwrap(), path, epoch, token_gen: client.token_gen() }
    }
    #[test]
    fn refreshes_are_bounded_deduplicated_and_retired_with_the_account() {
        let _guard = plx_base::testlock::serial();
        plx_plex::plex::reset_servers_for_test();
        let sid = plx_plex::plex::register_for_test("refresh-fixture", "127.0.0.1", 1, "fixture", "fixture");
        let client = plx_plex::plex::client_for(sid).unwrap();
        let old_grant = job(client, 0, 1);
        assert!(grant_is_current(&old_grant));
        let job = |i, epoch| job(client, i, epoch);
        let mut q = Queue { running: true, ..Default::default() };
        assert!(q.push(job(0, 1)));
        assert!(!q.push(job(0, 1)));
        q.jobs.pop_front();
        assert!(!q.push(job(0, 1)), "failed attempts must not spin on every revisit");
        for i in 1..=QUEUE_CAP { assert!(q.push(job(i, 1))); }
        assert!(!q.push(job(QUEUE_CAP + 1, 1)));
        assert!(q.push(job(0, 2)));
        assert_eq!(q.jobs.len(), 1);
        assert_eq!(q.seen.len(), 1);
        assert!(!q.push(job(1, 1)), "delayed old-account work cannot displace current refreshes");
        assert_eq!(q.jobs.len(), 1);
        assert_eq!(q.epoch, 2);
        q.running = false;
        assert!(!q.push(job(1, 2)));
        plx_plex::plex::register_for_test("refresh-fixture", "127.0.0.1", 1, "changed-grant", "fixture");
        assert!(!grant_is_current(&old_grant), "queued old-profile credentials must never refresh");
        plx_plex::plex::reset_servers_for_test();
    }

    #[test]
    fn refresh_waits_for_motion_grace_window_before_running() {
        let _guard = plx_base::testlock::serial();
        plx_plex::plex::reset_servers_for_test();
        let sid = plx_plex::plex::register_for_test("refresh-motion", "127.0.0.1", 1, "fixture", "fixture");
        let client = plx_plex::plex::client_for(sid).unwrap();
        let mut q = Queue { running: true, ..Default::default() };
        assert!(!q.ready_at(10_000), "empty queue is not ready");
        assert!(q.push(job(client, 0, 1)));
        assert!(q.ready_at(10_000), "idle queue is ready immediately");
        q.note_motion(10_000);
        assert!(!q.ready_at(10_000), "suppressed on the moving frame");
        assert!(!q.ready_at(10_000 + MOTION_GRACE_MS - 1), "suppressed throughout grace window");
        assert!(q.ready_at(10_000 + MOTION_GRACE_MS), "resumes once grace expires");
        q.note_motion(11_000);
        assert!(!q.ready_at(12_500), "subsequent motion extends the grace window");
        assert!(q.ready_at(11_000 + MOTION_GRACE_MS));
        plx_plex::plex::reset_servers_for_test();
    }

    #[test]
    fn idle_worker_flushes_due_imgcache_writes_and_still_exits_promptly() {
        let _guard = plx_base::testlock::serial();
        *QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Queue { running: true, ..Default::default() });
        let mut polls = 0usize;
        let work = next_work_with(
            |_| false,
            || {
                polls += 1;
                polls >= 2
            },
            Duration::from_millis(1),
        );
        assert!(matches!(work, IdleWork::FlushIdleWrites));
        assert_eq!(polls, 2);

        // Shutdown takes precedence over idle write flushing so exit never stalls.
        QUEUE.lock().unwrap_or_else(|e| e.into_inner()).as_mut().unwrap().running = false;
        let work = next_work_with(|_| false, || true, Duration::from_millis(1));
        assert!(matches!(work, IdleWork::Exit));
        *QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}
