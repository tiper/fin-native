//! Shared durable tier for all Plex image transcodes and for the images the app bakes from them
//! (a collection's fan, [`classify_baked`]). The poster workers own fetch/decode/bake;
//! this module owns canonical identities, bounded disk storage, and sign-out generations.
//!
//! The index is scanned once, lazily on a worker's first access. Steady-state reads/writes use
//! an in-memory ordered LRU, never a directory scan. Files contain only a versioned timestamp
//! header and compressed image bytes; transcode names hash the server, source, and transformation; immutable public content names its verified digest.
//! Fetch time drives refresh independently of recency, which is persisted at most hourly.
//! Limits cover committed files; one atomic-write temporary can additionally occupy MAX_FILE.

use super::storage::{directory_names, open_at, rename_at, unlink_at};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const REFRESH_AFTER: Duration = Duration::from_secs(24 * 3600);
const TOUCH_AFTER: Duration = Duration::from_secs(3600);
/// Compressed image-body bound shared by durable storage and public-content fetches.
pub const MAX_FILE: usize = 4 * 1024 * 1024;
const MAX_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ENTRIES: usize = 8192;
/// Ring of recently written descriptors kept so a deferred `POSIX_FADV_DONTNEED` can evict clean
/// pages after background writeback finishes without blocking the worker on flash sync.
const RECENT_WRITE_CAP: usize = 8;
/// Minimum age a retained write descriptor waits before an idle retry re-issues
/// `POSIX_FADV_DONTNEED` without waiting for further writes to overflow `recent_writes`.
pub const RECENT_WRITE_IDLE_DELAY: Duration = Duration::from_secs(2);
const NO_PENDING_EVICT: u64 = u64::MAX;
const MAGIC: &[u8; 8] = b"PLXIMG02";
const HEADER_LEN: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DiskKey {
    name: String,
    legacy: Option<String>,
}

pub struct CachedImage {
    pub bytes: Vec<u8>,
    pub stale: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Snapshot {
    pub hit: u64,
    pub miss: u64,
    pub write: u64,
    pub eviction: u64,
    pub entries: u64,
    pub bytes: u64,
}

/// Every transcode option participates, except the outer authentication token. Namespace is
/// the stable Plex machine identifier (or server origin when discovery has no identifier).
pub fn classify(server_namespace: &str, built_key: &str) -> Option<DiskKey> {
    let (path, query) = built_key.split_once('?')?;
    if path != "/photo/:/transcode" || server_namespace.is_empty() {
        return None;
    }
    let mut params: Vec<(String, String)> = query
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(k), percent_decode(v))
        })
        .filter(|(k, _)| !k.eq_ignore_ascii_case("X-Plex-Token"))
        .collect();
    let source_indices: Vec<usize> = params
        .iter()
        .enumerate()
        .filter_map(|(i, (k, _))| (k == "url").then_some(i))
        .collect();
    if source_indices.len() != 1 {
        return None;
    }
    let source_index = source_indices[0];
    if params[source_index].1.is_empty() || is_preview_frame(&params[source_index].1) {
        return None;
    }
    let avatar = is_avatar(&params[source_index].1);
    if avatar {
        params[source_index].1 = without_avatar_stamp(&params[source_index].1);
    }
    // The previous avatar cache knew only size/minSize=1, and ignored every source query.
    // Migrate only that exact request shape, never a different format, crop, or version.
    let legacy = if avatar
        && !params[source_index].1.contains('?')
        && params.iter().all(|(k, v)| {
            matches!(k.as_str(), "url" | "width" | "height") || (k == "minSize" && v == "1")
        }) {
        let value = |name: &str| {
            params
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
                .unwrap_or("")
        };
        Some(format!(
            "avatar-{}.img",
            hex_digest(
                format!(
                    "avatar\n{}\n{}x{}",
                    value("url"),
                    value("width"),
                    value("height")
                )
                .as_bytes()
            )
        ))
    } else {
        None
    };
    params.sort();
    let mut identity = Vec::new();
    for field in std::iter::once("plx-image-v2")
        .chain(std::iter::once(server_namespace))
        .chain(params.iter().flat_map(|(k, v)| [k.as_str(), v.as_str()]))
    {
        identity.extend_from_slice(&(field.len() as u64).to_le_bytes());
        identity.extend_from_slice(field.as_bytes());
    }
    Some(DiskKey {
        name: format!("image-{}.img", hex_digest(&identity)),
        legacy,
    })
}

/// Credential-free immutable content uses the same disk LRU and sign-out generation as transcodes.
/// A caller must verify the compressed bytes against this digest before decode or persistence.
pub fn classify_content(sha256: &str) -> Option<DiskKey> {
    if sha256.len() != 64 || !sha256.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) { return None }
    Some(DiskKey { name: format!("image-{}.img", hex_digest(format!("plx-content-v1:{sha256}").as_bytes())), legacy: None })
}

/// The durable key of an image the APP rendered (a collection fan), not one the server sent.
/// It shares the directory, LRU and byte bound with transcodes, but its identity is its own
/// versioned domain: the namespace (server machine identity plus the profile whose visibility
/// chose the members), what was baked, the source item, the server's stamp for that item, and
/// the output size. A new stamp is a new key, so an edited collection re-bakes and the old file
/// ages out of the LRU. No field is a credential; callers pass identities only.
pub fn classify_baked(
    namespace: &str,
    kind: &str,
    rating_key: &str,
    stamp: &str,
    w: u32,
    h: u32,
) -> Option<DiskKey> {
    if [namespace, kind, rating_key, stamp].iter().any(|f| f.is_empty()) || w == 0 || h == 0 {
        return None;
    }
    let dims = format!("{w}x{h}");
    let mut identity = Vec::new();
    for field in ["plx-baked-v1", namespace, kind, rating_key, stamp, &dims] {
        identity.extend_from_slice(&(field.len() as u64).to_le_bytes());
        identity.extend_from_slice(field.as_bytes());
    }
    Some(DiskKey {
        name: format!("image-{}.img", hex_digest(&identity)),
        legacy: None,
    })
}

fn hex_digest(bytes: &[u8]) -> String {
    plx_base::sha256::sha256(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A still out of a part's BIF index (`/library/parts/{id}/indexes/{kind}/{ms}`), the scrub
/// preview's source. Ephemeral by nature — one per scrub position, rarely asked for twice — so it is
/// never given a disk identity: the LRU it would churn is the posters'.
fn is_preview_frame(source: &str) -> bool {
    let mut parts = source.split('?').next().unwrap_or(source).split('/');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(""), Some("library"), Some("parts"), Some(id), Some("indexes")) if !id.is_empty()
    )
}

/// Is `source` a plex.tv account avatar (`https://plex.tv/users/<id>/avatar`)? The cache keys
/// those without their `c` stamp; the Plex client asks plex.tv for them at the size it will draw.
pub fn is_avatar(source: &str) -> bool {
    let Some(rest) = source
        .strip_prefix("https://plex.tv/")
        .or_else(|| source.strip_prefix("http://plex.tv/"))
    else {
        return false;
    };
    let mut parts = rest.split('?').next().unwrap_or(rest).split('/');
    matches!((parts.next(), parts.next(), parts.next()), (Some("users"), Some(id), Some("avatar")) if !id.is_empty())
}

fn without_avatar_stamp(source: &str) -> String {
    let Some((path, query)) = source.split_once('?') else {
        return source.into();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| percent_decode(pair.split_once('=').map_or(*pair, |(k, _)| k)) != "c")
        .collect();
    if kept.is_empty() {
        path.into()
    } else {
        format!("{path}?{}", kept.join("&"))
    }
}

/// RFC3986 decoding: literal `+` is not a form-encoded space.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(hi), Some(lo)) = (
                (b[i + 1] as char).to_digit(16),
                (b[i + 2] as char).to_digit(16),
            ) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Clone, Copy)]
struct Limits {
    bytes: u64,
    entries: usize,
}

struct Entry {
    size: u64,
    order: u64,
    touched: SystemTime,
}

struct RecentWrite {
    name: String,
    file: File,
    written_at: Instant,
}

#[derive(Default)]
struct Index {
    initialized: bool,
    root: Option<File>,
    entries: HashMap<String, Entry>,
    lru: BTreeSet<(u64, String)>,
    bytes: u64,
    sequence: u64,
    /// The byte ceiling for THIS root, set once it is chosen: [`Limits::bytes`] clamped to the
    /// space the filesystem can spare (see [`byte_cap`]). `None` before initialization.
    cap: Option<u64>,
    /// Recently published write descriptors held for deferred `POSIX_FADV_DONTNEED` once async
    /// writeback finishes. Keyed by entry name so eviction, replacement, and removal close
    /// unlinked descriptors immediately and release their disk blocks.
    recent_writes: VecDeque<RecentWrite>,
}

#[derive(Default)]
struct Counters {
    hit: AtomicU64,
    miss: AtomicU64,
    write: AtomicU64,
    eviction: AtomicU64,
    entries: AtomicU64,
    bytes: AtomicU64,
    deferred_evict: AtomicU64,
}

/// All filesystem access shares this gate, including reads and removes: an old worker cannot
/// read or delete a new account's entry after clear. Constructors do no filesystem work.
struct Cache {
    candidates: Vec<PathBuf>,
    limits: Limits,
    generation: AtomicU64,
    index: Mutex<Index>,
    counters: Counters,
    epoch: Instant,
    next_evict_ms: AtomicU64,
}

impl Cache {
    fn new(candidates: Vec<PathBuf>, limits: Limits) -> Self {
        Self {
            candidates,
            limits,
            generation: AtomicU64::new(0),
            index: Mutex::new(Index::default()),
            counters: Counters::default(),
            epoch: Instant::now(),
            next_evict_ms: AtomicU64::new(NO_PENDING_EVICT),
        }
    }

    fn initialize(&self, index: &mut Index) {
        if index.initialized {
            return;
        }
        index.initialized = true;
        let Some((path, root)) = self.candidates.iter().find_map(|path| {
            probe_dir(path, plx_base::paths::image_cache_dir_is_private(path))
                .map(|root| (path, root))
        }) else {
            plx_base::eventlog::log("imgcache: no writable directory; disk cache unavailable");
            return;
        };
        let Ok(names) = directory_names(&root) else {
            return;
        };
        let mut found = Vec::new();
        for name in names {
            if name.contains(".tmp") {
                let _ = unlink_at(&root, &name);
                continue;
            }
            if !cache_name(&name) {
                continue;
            }
            let meta = match open_at(&root, &name, libc::O_RDONLY, 0) {
                Ok(file) => file.metadata(),
                Err(e) => {
                    if e.raw_os_error() == Some(libc::ELOOP) {
                        let _ = unlink_at(&root, &name);
                    }
                    continue;
                }
            };
            let Ok(meta) = meta else { continue };
            if !meta.is_file() {
                let _ = unlink_at(&root, &name);
                continue;
            }
            let max_size = MAX_FILE
                + if name.starts_with("image-") {
                    HEADER_LEN
                } else {
                    0
                };
            if (meta.len() == 0 || meta.len() > max_size as u64)
                && unlink_at(&root, &name).is_ok()
            {
                continue;
            }
            found.push((meta.modified().unwrap_or(UNIX_EPOCH), name, meta.len()));
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));
        for (mtime, name, size) in found {
            index.insert(name, size, mtime);
        }
        let Some(cap) = byte_cap(self.limits.bytes, free_bytes(&root), index.bytes) else {
            plx_base::eventlog::log(&format!(
                "imgcache: {} has too little free space; disk cache unavailable",
                path.display()
            ));
            return;
        };
        index.root = Some(root);
        index.cap = Some(cap);
        self.make_room(index, None, 0, 0);
        self.publish_size(index);
        plx_base::eventlog::log(&format!(
            "imgcache: {} entries={} bytes={} cap={}",
            path.display(),
            index.entries.len(),
            index.bytes,
            index.cap.unwrap_or(self.limits.bytes)
        ));
    }

    fn read_at(&self, generation: u64, key: &DiskKey) -> Option<CachedImage> {
        let mut index = self.index.lock().unwrap_or_else(|e| e.into_inner());
        if self.generation.load(Ordering::Acquire) != generation {
            return None;
        }
        self.initialize(&mut index);
        let result = self.read_locked(&mut index, key);
        if result.is_some() {
            &self.counters.hit
        } else {
            &self.counters.miss
        }
        .fetch_add(1, Ordering::Relaxed);
        result
    }

    fn read_locked(&self, index: &mut Index, key: &DiskKey) -> Option<CachedImage> {
        let now = SystemTime::now();
        if index.entries.contains_key(&key.name) {
            match read_file(index.root.as_ref()?, &key.name, false) {
                Some((bytes, fetched)) => {
                    index.touch(&key.name, now);
                    return Some(CachedImage {
                        bytes,
                        stale: stale(fetched, now),
                    });
                }
                None => {
                    self.remove_locked(index, &key.name);
                }
            }
        }
        let legacy = key.legacy.as_ref()?;
        if !index.entries.contains_key(legacy) {
            return None;
        }
        let Some((bytes, fetched)) = read_file(index.root.as_ref()?, legacy, true) else {
            self.remove_locked(index, legacy);
            return None;
        };
        // Preserve the old refresh clock. A migration is not a successful server refresh.
        if self.write_locked(index, key, &bytes, fetched) {
            self.remove_locked(index, legacy);
        }
        Some(CachedImage {
            bytes,
            stale: stale(fetched, now),
        })
    }

    fn write_at(&self, generation: u64, key: &DiskKey, bytes: &[u8]) -> bool {
        let mut index = self.index.lock().unwrap_or_else(|e| e.into_inner());
        if self.generation.load(Ordering::Acquire) != generation {
            return false;
        }
        self.initialize(&mut index);
        self.write_locked(&mut index, key, bytes, unix_seconds(SystemTime::now()))
    }

    fn write_locked(&self, index: &mut Index, key: &DiskKey, bytes: &[u8], fetched: u64) -> bool {
        self.write_locked_at(index, key, bytes, fetched, Instant::now())
    }

    fn write_locked_at(
        &self,
        index: &mut Index,
        key: &DiskKey,
        bytes: &[u8],
        fetched: u64,
        written_at: Instant,
    ) -> bool {
        if bytes.is_empty() || bytes.len() > MAX_FILE {
            return false;
        }
        let Some(root) = index.root.as_ref() else {
            return false;
        };
        let size = (bytes.len() + HEADER_LEN) as u64;
        if size > self.cap(index) || self.limits.entries == 0 {
            return false;
        }
        // One writer under the gate, and startup removes residue from an interrupted process.
        let tmp = format!("{}.tmp", key.name);
        let Ok(mut f) = open_at(root, &tmp, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY, 0o600)
        else {
            return false;
        };
        let mut write = || -> std::io::Result<()> {
            f.write_all(MAGIC)?;
            f.write_all(&fetched.to_le_bytes())?;
            f.write_all(&(bytes.len() as u64).to_le_bytes())?;
            f.write_all(bytes)
        };
        if write().is_err() {
            let _ = unlink_at(root, &tmp);
            return false;
        }
        // Kick off non-blocking async writeback (`WB_SYNC_NONE`); dirty pages are skipped here and
        // evicted by the deferred `drop_page_cache` pass once this descriptor ages out of
        // `index.recent_writes` or is drained by `flush_idle_writes`.
        drop_page_cache(&f);
        let old_size = index.entries.get(&key.name).map_or(0, |e| e.size);
        let added_entries = usize::from(!index.entries.contains_key(&key.name));
        let enough = self.make_room(
            index,
            Some(&key.name),
            size.saturating_sub(old_size),
            added_entries,
        );
        // A smaller replacement can only reduce bytes; conservatively make_room need not
        // account for that saving until the replacement actually succeeds.
        let root = index.root.as_ref().expect("eviction keeps the directory open");
        if !enough || rename_at(root, &tmp, &key.name).is_err() {
            let _ = unlink_at(root, &tmp);
            self.publish_size(index);
            return false;
        }
        index.forget(&key.name);
        index.insert(key.name.clone(), size, SystemTime::now());
        index.recent_writes.push_back(RecentWrite {
            name: key.name.clone(),
            file: f,
            written_at,
        });
        while index.recent_writes.len() > RECENT_WRITE_CAP
            || index.recent_writes.front().is_some_and(|entry| {
                written_at.saturating_duration_since(entry.written_at) >= RECENT_WRITE_IDLE_DELAY
            })
        {
            if let Some(old) = index.recent_writes.pop_front() {
                self.drop_deferred_write(old.file);
            }
        }
        self.sync_next_evict(index);
        self.counters.write.fetch_add(1, Ordering::Relaxed);
        self.publish_size(index);
        true
    }

    fn elapsed_ms(&self, at: Instant) -> u64 {
        at.saturating_duration_since(self.epoch)
            .as_millis()
            .min((NO_PENDING_EVICT - 1) as u128) as u64
    }

    fn due_ms(&self, written_at: Instant) -> u64 {
        // Add 1 ms so integer ms truncation never reports due before `RECENT_WRITE_IDLE_DELAY`
        // has actually elapsed in `flush_idle_writes_at`.
        self.elapsed_ms(written_at)
            .saturating_add(RECENT_WRITE_IDLE_DELAY.as_millis() as u64)
            .saturating_add(1)
            .min(NO_PENDING_EVICT - 1)
    }

    fn sync_next_evict(&self, index: &Index) {
        let due = index
            .recent_writes
            .front()
            .map_or(NO_PENDING_EVICT, |w| self.due_ms(w.written_at));
        self.next_evict_ms.store(due, Ordering::Release);
    }

    fn drop_deferred_write(&self, file: File) {
        drop_page_cache(&file);
        self.counters.deferred_evict.fetch_add(1, Ordering::Relaxed);
    }

    fn idle_writes_due_at(&self, now: Instant) -> bool {
        self.next_evict_ms.load(Ordering::Acquire) <= self.elapsed_ms(now)
    }

    fn flush_idle_writes(&self) -> usize {
        let now = Instant::now();
        if !self.idle_writes_due_at(now) {
            return 0;
        }
        self.flush_idle_writes_at(now, RECENT_WRITE_IDLE_DELAY)
    }

    fn flush_idle_writes_at(&self, now: Instant, min_age: Duration) -> usize {
        if self.next_evict_ms.load(Ordering::Acquire) == NO_PENDING_EVICT {
            return 0;
        }
        let ready = {
            let mut index = self.index.lock().unwrap_or_else(|e| e.into_inner());
            let mut ready = Vec::new();
            while index
                .recent_writes
                .front()
                .is_some_and(|entry| now.saturating_duration_since(entry.written_at) >= min_age)
            {
                if let Some(old) = index.recent_writes.pop_front() {
                    ready.push(old.file);
                }
            }
            self.sync_next_evict(&index);
            ready
        };
        let count = ready.len();
        for file in ready {
            self.drop_deferred_write(file);
        }
        count
    }

    /// Failed unlinks remain accounted for. If capacity cannot be freed, decline the write.
    fn make_room(
        &self,
        index: &mut Index,
        protected: Option<&str>,
        added_bytes: u64,
        added_entries: usize,
    ) -> bool {
        while index.bytes.saturating_add(added_bytes) > self.cap(index)
            || index.entries.len() + added_entries > self.limits.entries
        {
            let candidate = index
                .lru
                .iter()
                .find(|(_, name)| Some(name.as_str()) != protected)
                .map(|(_, name)| name.clone());
            let Some(name) = candidate else { return false };
            if !self.remove_locked(index, &name) {
                return false;
            }
            self.counters.eviction.fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    fn remove_at(&self, generation: u64, key: &DiskKey) {
        let mut index = self.index.lock().unwrap_or_else(|e| e.into_inner());
        if self.generation.load(Ordering::Acquire) != generation {
            return;
        }
        self.initialize(&mut index);
        self.remove_locked(&mut index, &key.name);
        if let Some(legacy) = &key.legacy {
            self.remove_locked(&mut index, legacy);
        }
    }

    fn remove_locked(&self, index: &mut Index, name: &str) -> bool {
        let Some(root) = index.root.as_ref() else {
            return false;
        };
        match unlink_at(root, name) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
        index.forget(name);
        self.sync_next_evict(index);
        self.publish_size(index);
        true
    }

    fn clear(&self) {
        let mut index = self.index.lock().unwrap_or_else(|e| e.into_inner());
        self.generation.fetch_add(1, Ordering::AcqRel);
        index.recent_writes.clear();
        self.sync_next_evict(&index);
        // The directory we wrote to may no longer be at its original pathname.
        if let Some(root) = &index.root {
            sweep(root);
        }
        // Also sweep locations a previous install may have used.
        for path in &self.candidates {
            let private = plx_base::paths::image_cache_dir_is_private(path);
            if let Some(root) = open_dir(path, private.then(|| unsafe { libc::geteuid() })) {
                sweep(&root);
            }
        }
        *index = Index::default();
        self.sync_next_evict(&index);
        self.publish_size(&index);
    }

    fn publish_size(&self, index: &Index) {
        self.counters
            .entries
            .store(index.entries.len() as u64, Ordering::Relaxed);
        self.counters.bytes.store(index.bytes, Ordering::Relaxed);
    }

    fn stats(&self) -> Snapshot {
        let c = &self.counters;
        Snapshot {
            hit: c.hit.load(Ordering::Relaxed),
            miss: c.miss.load(Ordering::Relaxed),
            write: c.write.load(Ordering::Relaxed),
            eviction: c.eviction.load(Ordering::Relaxed),
            entries: c.entries.load(Ordering::Relaxed),
            bytes: c.bytes.load(Ordering::Relaxed),
        }
    }
}

impl Index {
    fn insert(&mut self, name: String, size: u64, touched: SystemTime) {
        self.sequence += 1;
        self.bytes += size;
        self.lru.insert((self.sequence, name.clone()));
        self.entries.insert(
            name,
            Entry {
                size,
                order: self.sequence,
                touched,
            },
        );
    }

    fn forget(&mut self, name: &str) {
        if let Some(entry) = self.entries.remove(name) {
            self.bytes -= entry.size;
            self.lru.remove(&(entry.order, name.into()));
        }
        self.recent_writes.retain(|entry| entry.name != name);
    }

    fn touch(&mut self, name: &str, now: SystemTime) {
        let Some(entry) = self.entries.get_mut(name) else {
            return;
        };
        self.lru.remove(&(entry.order, name.into()));
        self.sequence += 1;
        entry.order = self.sequence;
        self.lru.insert((entry.order, name.into()));
        if now.duration_since(entry.touched).unwrap_or_default() >= TOUCH_AFTER {
            if let Some(root) = &self.root {
                if open_at(root, name, libc::O_WRONLY, 0)
                    .and_then(|f| f.set_modified(now))
                    .is_ok()
                {
                    entry.touched = now;
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn drop_page_cache(file: &File) {
    use std::os::unix::io::AsRawFd;
    // Best-effort hint: artwork is kept in our own TexCache / decoded buffers, so leaving a
    // duplicate copy in the kernel page cache on swappiness=100 eswap TVs only pushes the app
    // and compositor's anonymous pages into swap.
    unsafe {
        let _ = libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
    }
}

#[cfg(not(target_os = "linux"))]
fn drop_page_cache(_file: &File) {}

fn read_file(root: &File, name: &str, legacy: bool) -> Option<(Vec<u8>, u64)> {
    let max = MAX_FILE + if legacy { 0 } else { HEADER_LEN };
    let file = open_at(root, name, libc::O_RDONLY, 0).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > max as u64 {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    // The bound also holds if another process grows the file after metadata().
    let read_res = (&file)
        .take((max + 1) as u64)
        .read_to_end(&mut bytes);
    drop_page_cache(&file);
    read_res.ok()?;
    if bytes.is_empty() || bytes.len() > max {
        return None;
    }
    if legacy {
        return Some((bytes, unix_seconds(meta.modified().unwrap_or(UNIX_EPOCH))));
    }
    if bytes.len() <= HEADER_LEN || &bytes[..8] != MAGIC {
        return None;
    }
    let fetched = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
    let length = u64::from_le_bytes(bytes[16..24].try_into().ok()?);
    if length != (bytes.len() - HEADER_LEN) as u64 {
        return None;
    }
    bytes.drain(..HEADER_LEN);
    Some((bytes, fetched))
}

fn stale(fetched: u64, now: SystemTime) -> bool {
    let now = unix_seconds(now);
    fetched > now || now - fetched >= REFRESH_AFTER.as_secs()
}

fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn cache_name(name: &str) -> bool {
    name.strip_prefix("image-")
        .or_else(|| name.strip_prefix("avatar-"))
        .and_then(|s| s.strip_suffix(".img"))
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl Cache {
    fn cap(&self, index: &Index) -> u64 {
        index.cap.unwrap_or(self.limits.bytes)
    }
}

/// Below this much spare space the disk tier is not worth having, and taking any of it risks the
/// filesystem the television installs apps onto.
const MIN_CAP: u64 = 8 * 1024 * 1024;

/// The byte ceiling for a root: `limit`, but never more than HALF of what the filesystem could
/// give the cache (its free space plus what the cache already holds). `None` when that half is
/// under [`MIN_CAP`], or the free space is unknown and `limit` would then be a guess. The floor
/// is about the FILESYSTEM, never the configured limit, which may legitimately be small.
///
/// A 2016 set on webOS 3.4.3 has exactly one writable persistent directory a Developer Mode app
/// can reach, `/media/developer/temp`, on the 636 MB partition that also holds installed apps,
/// with 76.5 MB free: the fixed 128 MiB ceiling would have filled it.
fn byte_cap(limit: u64, free: Option<u64>, held: u64) -> Option<u64> {
    let spare = free?.saturating_add(held) / 2;
    (spare >= MIN_CAP).then_some(limit.min(spare))
}

/// Bytes an unprivileged process may still write on the open directory's filesystem.
fn free_bytes(root: &File) -> Option<u64> {
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatvfs(root.as_raw_fd(), &mut st) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)] // the field widths differ between targets
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

/// Open once and, for a shared parent, check ownership and tighten permissions on that handle.
/// All later child operations use this same directory even if its pathname changes.
fn open_dir(path: &Path, owner: Option<u32>) -> Option<File> {
    let flags = libc::O_DIRECTORY | if owner.is_some() { libc::O_NOFOLLOW } else { 0 };
    let dir = OpenOptions::new().read(true).custom_flags(flags).open(path).ok()?;
    if let Some(owner) = owner {
        let meta = dir.metadata().ok()?;
        if meta.uid() != owner {
            return None;
        }
        if meta.mode() & 0o077 != 0 {
            dir.set_permissions(fs::Permissions::from_mode(0o700)).ok()?;
        }
    }
    Some(dir)
}

fn probe_dir(path: &Path, private: bool) -> Option<File> {
    let owner = if private {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        // mkdir does not follow a symlink at the final component.
        let _ = fs::DirBuilder::new().mode(0o700).create(path);
        Some(unsafe { libc::geteuid() })
    } else {
        fs::create_dir_all(path).ok()?;
        None
    };
    let dir = open_dir(path, owner)?;
    // Do not truncate an existing probe. The handle was validated before any child lookup.
    open_at(&dir, ".probe", libc::O_CREAT | libc::O_WRONLY, 0o600).ok()?;
    let _ = unlink_at(&dir, ".probe");
    Some(dir)
}

fn sweep(root: &File) {
    if let Ok(names) = directory_names(root) {
        for name in names {
            if name.ends_with(".img") || name.contains(".tmp") {
                let _ = unlink_at(root, &name);
            }
        }
    }
}

fn cache() -> &'static Cache {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE.get_or_init(|| {
        Cache::new(
            plx_base::paths::image_cache_candidates(),
            Limits {
                bytes: MAX_BYTES,
                entries: MAX_ENTRIES,
            },
        )
    })
}

pub fn generation() -> u64 {
    cache().generation.load(Ordering::Acquire)
}
pub fn read_at(generation: u64, key: &DiskKey) -> Option<CachedImage> {
    cache().read_at(generation, key)
}
pub fn write_at(generation: u64, key: &DiskKey, bytes: &[u8]) -> bool {
    cache().write_at(generation, key, bytes)
}
pub fn remove_at(generation: u64, key: &DiskKey) {
    cache().remove_at(generation, key);
}
pub fn clear() {
    cache().clear();
}
/// Lock-free check for whether any retained write descriptor has aged past
/// [`RECENT_WRITE_IDLE_DELAY`] and is ready for deferred `POSIX_FADV_DONTNEED` cleanup.
pub fn idle_writes_due() -> bool {
    cache().idle_writes_due_at(Instant::now())
}
/// Re-issue `POSIX_FADV_DONTNEED` on retained write descriptors that have aged past
/// [`RECENT_WRITE_IDLE_DELAY`] and close them. Safe to call from idle background workers:
/// lock-free and never initializes the disk index when nothing is due.
pub fn flush_idle_writes() -> usize {
    cache().flush_idle_writes()
}
/// Lock-free and does not initialize the index: safe for frame-loop diagnostics.
pub fn stats() -> Snapshot {
    cache().stats()
}

#[cfg(test)]
mod tests;
