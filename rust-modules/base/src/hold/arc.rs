//! Pure Sans-IO Adaptive Replacement Cache (ARC, Megiddo & Modha 2003) extended with dual
//! row-count and byte-weight budgets plus active-band (`pinned`) immunity.
//!
//! Used by both Home (`plx_data::pms`) and Library Recommended (`plx_data::browse::section_hubs`)
//! to retain already-loaded row metadata in memory across scroll moves and refreshes while
//! strictly bounding memory against hostile or oversized servers (many hubs, multiple shared
//! servers, or server-supplied padded strings):
//!
//! - `T1`: resident rows seen once (recency). One-pass deep scans fill `T1` and evict from `T1`
//!   before disturbing frequently visited rows in `T2`.
//! - `T2`: resident rows visited at least twice (frequency). Revisiting rows in the active hold
//!   band promotes them to `T2`, giving scan resistance.
//! - `B1`, `B2`: lightweight key-only ghost histories of evicted `T1` / `T2` rows (zero card
//!   payload bytes), bounded to `|B1| <= max_rows` and `|B1| + |B2| <= 2 * max_rows`. A hit in
//!   `B1` increases the adaptive target `p` toward recency; a hit in `B2` decreases `p` toward
//!   frequency.
//! - `pinned`: rows currently inside the clamped active viewport hold band (`HOLD_ROWS = 16`) are
//!   never evicted while held. Non-pinned rows that exceed `max_row_bytes` (or cannot fit within
//!   `(max_rows, max_bytes)` without evicting pinned rows) are refused residency and drop straight
//!   back to lightweight descriptors.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

use super::{RETAIN_BYTES_MAX, RETAIN_ROWS_MAX, RETAIN_ROW_BYTES_MAX};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum List {
    T1,
    T2,
    B1,
    B2,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry<K> {
    key: K,
    bytes: usize,
}

/// Result of [`ArcCache::touch`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TouchOutcome<K> {
    /// Whether `key` is now resident in `T1` or `T2`. `false` means the unpinned row was refused
    /// residency (e.g. its estimated bytes exceeded `max_row_bytes` or only pinned rows remained
    /// within the budget), so the caller should release its payload to a lightweight descriptor.
    pub admitted: bool,
    /// Resident keys evicted from `T1`/`T2` to make room; callers release each key's payload to
    /// its descriptor so scrolling back reloads it cleanly.
    pub evicted: Vec<K>,
}

/// Adaptive Replacement Cache bounded by both row count and estimated byte weight.
#[derive(Clone, Debug)]
pub struct ArcCache<K> {
    t1: VecDeque<Entry<K>>,
    t2: VecDeque<Entry<K>>,
    b1: VecDeque<K>,
    b2: VecDeque<K>,
    index: HashMap<K, List>,
    t1_bytes: usize,
    t2_bytes: usize,
    p: usize,
    max_rows: usize,
    max_bytes: usize,
    max_row_bytes: usize,
}

impl<K: Eq + Hash + Clone> Default for ArcCache<K> {
    fn default() -> Self {
        Self::new(RETAIN_ROWS_MAX, RETAIN_BYTES_MAX, RETAIN_ROW_BYTES_MAX)
    }
}

impl<K: Eq + Hash + Clone> ArcCache<K> {
    /// Create a cache with explicit `(max_rows, max_bytes, max_row_bytes)` bounds.
    pub fn new(max_rows: usize, max_bytes: usize, max_row_bytes: usize) -> Self {
        Self {
            t1: VecDeque::new(),
            t2: VecDeque::new(),
            b1: VecDeque::new(),
            b2: VecDeque::new(),
            index: HashMap::new(),
            t1_bytes: 0,
            t2_bytes: 0,
            p: 0,
            max_rows: max_rows.max(1),
            max_bytes: max_bytes.max(1),
            max_row_bytes: max_row_bytes.max(1),
        }
    }

    pub fn max_rows(&self) -> usize { self.max_rows }
    pub fn max_bytes(&self) -> usize { self.max_bytes }
    pub fn max_row_bytes(&self) -> usize { self.max_row_bytes }
    pub fn resident_rows(&self) -> usize { self.t1.len() + self.t2.len() }
    pub fn resident_bytes(&self) -> usize { self.t1_bytes.saturating_add(self.t2_bytes) }
    pub fn t1_len(&self) -> usize { self.t1.len() }
    pub fn t2_len(&self) -> usize { self.t2.len() }
    pub fn b1_len(&self) -> usize { self.b1.len() }
    pub fn b2_len(&self) -> usize { self.b2.len() }
    pub fn ghost_len(&self) -> usize { self.b1.len() + self.b2.len() }
    pub fn target_p(&self) -> usize { self.p }

    pub fn contains_resident(&self, key: &K) -> bool {
        matches!(self.index.get(key), Some(List::T1 | List::T2))
    }

    /// Clear every resident entry and ghost history, resetting `p` to 0.
    pub fn clear(&mut self) {
        self.t1.clear();
        self.t2.clear();
        self.b1.clear();
        self.b2.clear();
        self.index.clear();
        self.t1_bytes = 0;
        self.t2_bytes = 0;
        self.p = 0;
    }

    /// Remove `key` from whichever resident or ghost list holds it.
    pub fn remove(&mut self, key: &K) -> bool {
        let Some(where_) = self.index.remove(key) else { return false };
        match where_ {
            List::T1 => {
                if let Some(pos) = self.t1.iter().position(|e| &e.key == key) {
                    if let Some(e) = self.t1.remove(pos) {
                        self.t1_bytes = self.t1_bytes.saturating_sub(e.bytes);
                    }
                }
            }
            List::T2 => {
                if let Some(pos) = self.t2.iter().position(|e| &e.key == key) {
                    if let Some(e) = self.t2.remove(pos) {
                        self.t2_bytes = self.t2_bytes.saturating_sub(e.bytes);
                    }
                }
            }
            List::B1 => {
                if let Some(pos) = self.b1.iter().position(|k| k == key) {
                    self.b1.remove(pos);
                }
            }
            List::B2 => {
                if let Some(pos) = self.b2.iter().position(|k| k == key) {
                    self.b2.remove(pos);
                }
            }
        }
        true
    }

    /// Prune any resident or ghost keys for which `keep(key)` is `false` (e.g. hubs removed from a
    /// server or dropped sources).
    pub fn retain_keys(&mut self, keep: &dyn Fn(&K) -> bool) {
        let mut new_t1_bytes = 0;
        self.t1.retain(|e| {
            let ok = keep(&e.key);
            if ok {
                new_t1_bytes += e.bytes;
            } else {
                self.index.remove(&e.key);
            }
            ok
        });
        self.t1_bytes = new_t1_bytes;

        let mut new_t2_bytes = 0;
        self.t2.retain(|e| {
            let ok = keep(&e.key);
            if ok {
                new_t2_bytes += e.bytes;
            } else {
                self.index.remove(&e.key);
            }
            ok
        });
        self.t2_bytes = new_t2_bytes;

        self.b1.retain(|k| {
            let ok = keep(k);
            if !ok { self.index.remove(k); }
            ok
        });
        self.b2.retain(|k| {
            let ok = keep(k);
            if !ok { self.index.remove(k); }
            ok
        });
    }

    /// Update the byte weight of an already-resident key without promoting `T1 -> T2` (used when
    /// a background refresh lands new previews for unviewed rows), or admit a non-resident key via
    /// [`Self::touch`].
    pub fn sync_resident(&mut self, key: K, bytes: usize, pinned: &dyn Fn(&K) -> bool) -> TouchOutcome<K> {
        let is_pinned = pinned(&key);
        match self.index.get(&key).copied() {
            Some(List::T1) => {
                if !is_pinned && bytes > self.max_row_bytes {
                    self.remove(&key);
                    return TouchOutcome { admitted: false, evicted: Vec::new() };
                }
                if let Some(entry) = self.t1.iter_mut().find(|e| e.key == key) {
                    self.t1_bytes = self.t1_bytes.saturating_sub(entry.bytes).saturating_add(bytes);
                    entry.bytes = bytes;
                }
                let evicted = self.enforce_budget_protecting(&key, pinned);
                TouchOutcome { admitted: self.contains_resident(&key), evicted }
            }
            Some(List::T2) => {
                if !is_pinned && bytes > self.max_row_bytes {
                    self.remove(&key);
                    return TouchOutcome { admitted: false, evicted: Vec::new() };
                }
                if let Some(entry) = self.t2.iter_mut().find(|e| e.key == key) {
                    self.t2_bytes = self.t2_bytes.saturating_sub(entry.bytes).saturating_add(bytes);
                    entry.bytes = bytes;
                }
                let evicted = self.enforce_budget_protecting(&key, pinned);
                TouchOutcome { admitted: self.contains_resident(&key), evicted }
            }
            Some(List::B1 | List::B2) | None => self.touch(key, bytes, pinned),
        }
    }

    /// Record an access or admission of `key` with estimated payload size `bytes`.
    ///
    /// - Hits in `T1` promote to `T2` MRU; hits in `T2` refresh `T2` MRU.
    /// - Hits in `B1` / `B2` adapt `p` up / down respectively and re-admit into `T2` MRU.
    /// - Complete misses admit into `T1` MRU.
    /// - `pinned(k)` marks keys inside the active `HOLD_ROWS` band that must not be evicted.
    pub fn touch(&mut self, key: K, bytes: usize, pinned: &dyn Fn(&K) -> bool) -> TouchOutcome<K> {
        let is_pinned = pinned(&key);
        match self.index.get(&key).copied() {
            Some(List::T1) => {
                if let Some(pos) = self.t1.iter().position(|e| e.key == key) {
                    if let Some(old) = self.t1.remove(pos) {
                        self.t1_bytes = self.t1_bytes.saturating_sub(old.bytes);
                    }
                }
                if !is_pinned && bytes > self.max_row_bytes {
                    self.index.remove(&key);
                    return TouchOutcome { admitted: false, evicted: Vec::new() };
                }
                self.t2.push_back(Entry { key: key.clone(), bytes });
                self.t2_bytes = self.t2_bytes.saturating_add(bytes);
                self.index.insert(key.clone(), List::T2);
                let evicted = self.enforce_budget_protecting(&key, pinned);
                TouchOutcome { admitted: self.contains_resident(&key), evicted }
            }
            Some(List::T2) => {
                if let Some(pos) = self.t2.iter().position(|e| e.key == key) {
                    if let Some(old) = self.t2.remove(pos) {
                        self.t2_bytes = self.t2_bytes.saturating_sub(old.bytes);
                    }
                }
                if !is_pinned && bytes > self.max_row_bytes {
                    self.index.remove(&key);
                    return TouchOutcome { admitted: false, evicted: Vec::new() };
                }
                self.t2.push_back(Entry { key: key.clone(), bytes });
                self.t2_bytes = self.t2_bytes.saturating_add(bytes);
                self.index.insert(key.clone(), List::T2);
                let evicted = self.enforce_budget_protecting(&key, pinned);
                TouchOutcome { admitted: self.contains_resident(&key), evicted }
            }
            Some(List::B1) => {
                let delta = if self.b1.len() >= self.b2.len() {
                    1
                } else {
                    (self.b2.len() / self.b1.len().max(1)).max(1)
                };
                self.p = self.p.saturating_add(delta).min(self.max_rows);
                self.remove(&key);
                if !is_pinned && bytes > self.max_row_bytes {
                    return TouchOutcome { admitted: false, evicted: Vec::new() };
                }
                let mut evicted = Vec::new();
                let fits = self.make_room(false, bytes, is_pinned, pinned, &mut evicted);
                if !fits && !is_pinned {
                    return TouchOutcome { admitted: false, evicted };
                }
                self.t2.push_back(Entry { key: key.clone(), bytes });
                self.t2_bytes = self.t2_bytes.saturating_add(bytes);
                self.index.insert(key, List::T2);
                self.trim_ghosts();
                TouchOutcome { admitted: true, evicted }
            }
            Some(List::B2) => {
                let delta = if self.b2.len() >= self.b1.len() {
                    1
                } else {
                    (self.b1.len() / self.b2.len().max(1)).max(1)
                };
                self.p = self.p.saturating_sub(delta);
                self.remove(&key);
                if !is_pinned && bytes > self.max_row_bytes {
                    return TouchOutcome { admitted: false, evicted: Vec::new() };
                }
                let mut evicted = Vec::new();
                let fits = self.make_room(true, bytes, is_pinned, pinned, &mut evicted);
                if !fits && !is_pinned {
                    return TouchOutcome { admitted: false, evicted };
                }
                self.t2.push_back(Entry { key: key.clone(), bytes });
                self.t2_bytes = self.t2_bytes.saturating_add(bytes);
                self.index.insert(key, List::T2);
                self.trim_ghosts();
                TouchOutcome { admitted: true, evicted }
            }
            None => {
                if !is_pinned && bytes > self.max_row_bytes {
                    return TouchOutcome { admitted: false, evicted: Vec::new() };
                }
                let mut evicted = Vec::new();
                // Standard ARC L1 / L2 ghost sizing before admitting into T1.
                let l1_len = self.t1.len() + self.b1.len();
                if l1_len >= self.max_rows {
                    if self.t1.len() < self.max_rows {
                        self.drop_oldest_b1();
                    } else if let Some(victim) = self.evict_from_t1(pinned, false) {
                        evicted.push(victim);
                    }
                } else {
                    let total = l1_len + self.t2.len() + self.b2.len();
                    if total >= 2 * self.max_rows {
                        self.drop_oldest_b2();
                    }
                }
                let fits = self.make_room(false, bytes, is_pinned, pinned, &mut evicted);
                if !fits && !is_pinned {
                    return TouchOutcome { admitted: false, evicted };
                }
                self.t1.push_back(Entry { key: key.clone(), bytes });
                self.t1_bytes = self.t1_bytes.saturating_add(bytes);
                self.index.insert(key, List::T1);
                self.trim_ghosts();
                TouchOutcome { admitted: true, evicted }
            }
        }
    }

    /// Evict non-pinned resident entries according to ARC's `p` target until both `max_rows` and
    /// `max_bytes` (and `max_row_bytes` for unpinned entries) are satisfied, or only pinned entries
    /// remain.
    pub fn enforce_budget(&mut self, pinned: &dyn Fn(&K) -> bool) -> Vec<K> {
        let mut evicted = Vec::new();
        // First evict any unpinned entry whose individual size exceeds `max_row_bytes` (e.g. an
        // oversized row that just left the active hold band).
        self.evict_oversized_unpinned(pinned, &mut evicted);
        while self.resident_rows() > self.max_rows || self.resident_bytes() > self.max_bytes {
            let Some(victim) = self.replace_one(false, pinned) else { break };
            evicted.push(victim);
        }
        self.trim_ghosts();
        evicted
    }

    fn enforce_budget_protecting(&mut self, protect: &K, pinned: &dyn Fn(&K) -> bool) -> Vec<K> {
        let mut evicted = Vec::new();
        while self.resident_rows() > self.max_rows || self.resident_bytes() > self.max_bytes {
            let guard = |k: &K| k == protect || pinned(k);
            let Some(victim) = self.replace_one(false, &guard) else { break };
            evicted.push(victim);
        }
        // If still over byte budget and `protect` itself isn't pinned, evict `protect` rather than
        // breaching `max_bytes`.
        if !pinned(protect)
            && (self.resident_rows() > self.max_rows || self.resident_bytes() > self.max_bytes)
            && self.remove(protect)
        {
            evicted.push(protect.clone());
        }
        self.trim_ghosts();
        evicted
    }

    fn evict_oversized_unpinned(&mut self, pinned: &dyn Fn(&K) -> bool, evicted: &mut Vec<K>) {
        let mut i = 0;
        while i < self.t1.len() {
            if self.t1[i].bytes > self.max_row_bytes && !pinned(&self.t1[i].key) {
                if let Some(entry) = self.t1.remove(i) {
                    self.t1_bytes = self.t1_bytes.saturating_sub(entry.bytes);
                    self.index.remove(&entry.key);
                    evicted.push(entry.key);
                }
            } else {
                i += 1;
            }
        }
        let mut i = 0;
        while i < self.t2.len() {
            if self.t2[i].bytes > self.max_row_bytes && !pinned(&self.t2[i].key) {
                if let Some(entry) = self.t2.remove(i) {
                    self.t2_bytes = self.t2_bytes.saturating_sub(entry.bytes);
                    self.index.remove(&entry.key);
                    evicted.push(entry.key);
                }
            } else {
                i += 1;
            }
        }
    }

    /// Evict non-pinned victims until adding one row of `incoming_bytes` fits within
    /// `(max_rows, max_bytes)`. Returns `true` if the budget now has room.
    fn make_room(
        &mut self,
        incoming_in_b2: bool,
        incoming_bytes: usize,
        incoming_pinned: bool,
        pinned: &dyn Fn(&K) -> bool,
        evicted: &mut Vec<K>,
    ) -> bool {
        // Never evict healthy resident entries for an unpinned row that cannot possibly fit even
        // after evicting every unpinned entry.
        if !incoming_pinned {
            let pinned_rows = self.t1.iter().filter(|e| pinned(&e.key)).count()
                + self.t2.iter().filter(|e| pinned(&e.key)).count();
            let pinned_bytes: usize = self.t1.iter().filter(|e| pinned(&e.key)).map(|e| e.bytes).sum::<usize>()
                + self.t2.iter().filter(|e| pinned(&e.key)).map(|e| e.bytes).sum::<usize>();
            if pinned_rows + 1 > self.max_rows || pinned_bytes.saturating_add(incoming_bytes) > self.max_bytes {
                return false;
            }
        }
        while self.resident_rows() + 1 > self.max_rows
            || self.resident_bytes().saturating_add(incoming_bytes) > self.max_bytes
        {
            let Some(victim) = self.replace_one(incoming_in_b2, pinned) else {
                return false;
            };
            evicted.push(victim);
        }
        true
    }

    /// ARC `REPLACE` step: evict one non-pinned LRU entry from `T1` or `T2` and record its key in
    /// the corresponding ghost list (`B1` or `B2`).
    fn replace_one(&mut self, incoming_in_b2: bool, pinned: &dyn Fn(&K) -> bool) -> Option<K> {
        let t1_has_victim = self.t1.iter().any(|e| !pinned(&e.key));
        let t2_has_victim = self.t2.iter().any(|e| !pinned(&e.key));
        if !t1_has_victim && !t2_has_victim {
            return None;
        }
        let pick_t1 = t1_has_victim
            && (!t2_has_victim
                || self.t1.len() > self.p
                || (incoming_in_b2 && self.t1.len() == self.p));
        if pick_t1 {
            self.evict_from_t1(pinned, true)
        } else {
            self.evict_from_t2(pinned)
        }
    }

    fn evict_from_t1(&mut self, pinned: &dyn Fn(&K) -> bool, record_ghost: bool) -> Option<K> {
        let pos = self.t1.iter().position(|e| !pinned(&e.key))?;
        let entry = self.t1.remove(pos)?;
        self.t1_bytes = self.t1_bytes.saturating_sub(entry.bytes);
        if record_ghost {
            self.b1.push_back(entry.key.clone());
            self.index.insert(entry.key.clone(), List::B1);
        } else {
            self.index.remove(&entry.key);
        }
        Some(entry.key)
    }

    fn evict_from_t2(&mut self, pinned: &dyn Fn(&K) -> bool) -> Option<K> {
        let pos = self.t2.iter().position(|e| !pinned(&e.key))?;
        let entry = self.t2.remove(pos)?;
        self.t2_bytes = self.t2_bytes.saturating_sub(entry.bytes);
        self.b2.push_back(entry.key.clone());
        self.index.insert(entry.key.clone(), List::B2);
        Some(entry.key)
    }

    fn drop_oldest_b1(&mut self) {
        if let Some(old) = self.b1.pop_front() {
            self.index.remove(&old);
        }
    }

    fn drop_oldest_b2(&mut self) {
        if let Some(old) = self.b2.pop_front() {
            self.index.remove(&old);
        }
    }

    fn trim_ghosts(&mut self) {
        while self.b1.len() > self.max_rows {
            self.drop_oldest_b1();
        }
        while self.b2.len() > self.max_rows {
            self.drop_oldest_b2();
        }
        while self.b1.len() + self.b2.len() > 2 * self.max_rows {
            if self.b2.len() >= self.b1.len() {
                self.drop_oldest_b2();
            } else {
                self.drop_oldest_b1();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none_pinned(_: &usize) -> bool { false }

    #[test]
    fn t1_promotes_to_t2_on_second_touch() {
        let mut cache = ArcCache::new(4, 1024, 256);
        let first = cache.touch(10, 64, &none_pinned);
        assert!(first.admitted && first.evicted.is_empty());
        assert_eq!((cache.t1_len(), cache.t2_len(), cache.resident_bytes()), (1, 0, 64));

        let second = cache.touch(10, 80, &none_pinned);
        assert!(second.admitted && second.evicted.is_empty());
        assert_eq!((cache.t1_len(), cache.t2_len(), cache.resident_bytes()), (0, 1, 80));
    }

    #[test]
    fn b1_ghost_hit_increases_p_and_b2_ghost_hit_decreases_p() {
        let mut cache = ArcCache::new(4, 4096, 1024);
        // Promote key 99 into T2 so |T1| < max_rows (standard ARC Case IV(B)), then fill T1 with 0..3.
        assert!(cache.touch(99, 100, &none_pinned).admitted);
        assert!(cache.touch(99, 100, &none_pinned).admitted);
        for k in 0..3 {
            assert!(cache.touch(k, 100, &none_pinned).admitted);
        }
        assert_eq!((cache.t1_len(), cache.t2_len()), (3, 1));
        // Pushing key 3 evicts LRU of T1 (0) into B1.
        let ev = cache.touch(3, 100, &none_pinned);
        assert_eq!(ev.evicted, vec![0]);
        assert_eq!(cache.b1_len(), 1);
        assert_eq!(cache.target_p(), 0);

        // Touching ghost 0 in B1 adapts p UP and promotes 0 into T2.
        let hit_b1 = cache.touch(0, 100, &none_pinned);
        assert!(hit_b1.admitted);
        assert!(cache.target_p() >= 1, "B1 hit must adapt p upward");
        assert!(cache.contains_resident(&0));

        // Promote more keys into T2 and push new keys until a T2 entry is evicted into B2.
        for k in [1, 2, 3] {
            let _ = cache.touch(k, 100, &none_pinned);
            let _ = cache.touch(k, 100, &none_pinned);
        }
        // Adapt p high enough so REPLACE eventually evicts from T2 into B2.
        let mut b2_victim = None;
        for k in 10..40 {
            let out = cache.touch(k, 100, &none_pinned);
            if cache.b2_len() > 0 {
                b2_victim = out.evicted.into_iter().find(|v| cache.b2.contains(v));
                if b2_victim.is_some() { break; }
            }
        }
        let victim = b2_victim.expect("a T2 entry moved into B2");
        let p_before_b2 = cache.target_p();
        let hit_b2 = cache.touch(victim, 100, &none_pinned);
        assert!(hit_b2.admitted);
        assert!(cache.target_p() < p_before_b2 || p_before_b2 == 0,
            "B2 hit must adapt p downward (before={p_before_b2}, after={})",
            cache.target_p());
    }

    #[test]
    fn scan_resistance_protects_frequently_visited_t2_rows_from_one_pass_scan() {
        let mut cache = ArcCache::new(8, 8192, 1024);
        // Visit top rows 0..4 twice so they live in T2 (frequently visited).
        for k in 0..4 {
            assert!(cache.touch(k, 100, &none_pinned).admitted);
            assert!(cache.touch(k, 100, &none_pinned).admitted);
        }
        assert_eq!(cache.t2_len(), 4);
        // Scan 100 one-off rows: each enters T1 and evicts older T1 entries rather than T2.
        for k in 100..200 {
            assert!(cache.touch(k, 100, &none_pinned).admitted);
            assert!(cache.resident_rows() <= 8);
        }
        for k in 0..4 {
            assert!(cache.contains_resident(&k), "frequently visited T2 row {k} must survive a one-pass scan");
        }
    }

    #[test]
    fn byte_weight_budget_evicts_padded_rows_and_refuses_oversized_unpinned_row() {
        let mut cache = ArcCache::new(64, 1000, 400);
        // Promote row 0 into T2.
        assert!(cache.touch(0, 200, &none_pinned).admitted);
        assert!(cache.touch(0, 200, &none_pinned).admitted);
        // Admit padded rows totaling > 1000 bytes: resident_bytes stays <= 1000.
        for k in 1..20 {
            let out = cache.touch(k, 300, &none_pinned);
            assert!(out.admitted);
            assert!(cache.resident_bytes() <= 1000, "resident bytes {} exceeded 1000", cache.resident_bytes());
        }
        assert!(cache.contains_resident(&0), "T2 row 0 survived padded T1 scan");

        // A single adversarial row exceeding max_row_bytes (400) is refused when unpinned and
        // evicts nothing from healthy resident rows.
        let before_rows = cache.resident_rows();
        let refused = cache.touch(999, 600, &none_pinned);
        assert!(!refused.admitted, "oversized unpinned row must be refused residency");
        assert!(refused.evicted.is_empty(), "refusing an oversized row must not evict healthy rows");
        assert_eq!(cache.resident_rows(), before_rows);

        // When pinned (inside the active HOLD_ROWS band), it is admitted so the viewport is never blanked,
        // and once unpinned, enforce_budget evicts it immediately.
        let pin_999 = |k: &usize| *k == 999;
        let pinned_in = cache.touch(999, 600, &pin_999);
        assert!(pinned_in.admitted);
        let evicted = cache.enforce_budget(&none_pinned);
        assert!(evicted.contains(&999), "oversized row must evict once it leaves the active hold band");
        assert!(!cache.contains_resident(&999));
    }

    #[test]
    fn pinned_rows_are_never_evicted_and_ghost_lists_stay_bounded() {
        let mut cache = ArcCache::new(6, 600, 200);
        let pinned = |k: &usize| *k < 4;
        for k in 0..4 {
            assert!(cache.touch(k, 100, &pinned).admitted);
        }
        for k in 4..200 {
            let out = cache.touch(k, 100, &pinned);
            assert!(out.admitted);
            for p in 0..4 {
                assert!(cache.contains_resident(&p), "pinned key {p} must never be evicted");
            }
            assert!(cache.resident_rows() <= 6);
            assert!(cache.resident_bytes() <= 600);
            assert!(cache.b1_len() <= 6);
            assert!(cache.b2_len() <= 6);
            assert!(cache.ghost_len() <= 12);
        }
    }

    #[test]
    fn retain_keys_prunes_removed_resident_and_ghost_entries() {
        let mut cache = ArcCache::new(4, 1024, 256);
        for k in 0..10 {
            let _ = cache.touch(k, 100, &none_pinned);
        }
        cache.retain_keys(&|k| *k % 2 == 0);
        assert_eq!(cache.resident_bytes(), cache.resident_rows() * 100);
        for k in (1..10).step_by(2) {
            assert!(!cache.contains_resident(&k));
            assert!(!cache.b1.contains(&k) && !cache.b2.contains(&k));
        }
    }

    #[test]
    fn sync_resident_updates_weight_without_promoting_t1_to_t2() {
        let mut cache = ArcCache::new(4, 1024, 512);
        assert!(cache.touch(1, 100, &none_pinned).admitted);
        assert_eq!((cache.t1_len(), cache.t2_len(), cache.resident_bytes()), (1, 0, 100));

        // Re-syncing a T1 entry updates its weight in place without promoting it into T2.
        let out = cache.sync_resident(1, 250, &none_pinned);
        assert!(out.admitted && out.evicted.is_empty());
        assert_eq!((cache.t1_len(), cache.t2_len(), cache.resident_bytes()), (1, 0, 250));

        // A genuine second touch still promotes it into T2.
        let out2 = cache.touch(1, 250, &none_pinned);
        assert!(out2.admitted);
        assert_eq!((cache.t1_len(), cache.t2_len(), cache.resident_bytes()), (0, 1, 250));
    }
}
