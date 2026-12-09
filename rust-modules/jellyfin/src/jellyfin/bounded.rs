//! **A map that always holds the newest `keep` entries and at most twice that**, forgetting the
//! oldest as new keys arrive. The process-wide caches here
//! ([`super::image_tags`], [`super::favorites`]) fill from every listing the backend reads, so they
//! need a bound, and a bound that drops the older entries costs
//! one re-read each where emptying the map would cost every one.
//!
//! Two generations: entries are noted into `recent`; when it holds `keep`, it becomes
//! `older` and the previous `older` is dropped. An entry noted again moves to `recent`, so what
//! every listing re-reads is never the one to go.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;

pub struct Bounded<K, V> {
    keep: usize,
    recent: HashMap<K, V>,
    older: HashMap<K, V>,
}

impl<K: Hash + Eq, V> Bounded<K, V> {
    pub fn new(keep: usize) -> Self {
        Self { keep, recent: HashMap::new(), older: HashMap::new() }
    }

    /// Set `key` to `value` and make it recent, returning the value it held.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        let held = self.older.remove(&key);
        if self.recent.len() >= self.keep && !self.recent.contains_key(&key) {
            self.older = std::mem::take(&mut self.recent);
        }
        self.recent.insert(key, value).or(held)
    }

    pub fn get<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.recent.get(key).or_else(|| self.older.get(key))
    }

    pub fn get_mut<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        match self.recent.get_mut(key) {
            Some(held) => Some(held),
            None => self.older.get_mut(key),
        }
    }

    /// `key`'s value, made recent, or `make()`'s, inserted. The key is copied only when it is not held
    /// in the recent half (a value found in the older half moves with its own key).
    pub fn get_or_insert_with<Q>(&mut self, key: &Q, make: impl FnOnce() -> V) -> &mut V
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ToOwned<Owned = K> + ?Sized,
    {
        if !self.recent.contains_key(key) {
            let (key, value) = self.older.remove_entry(key).unwrap_or_else(|| (key.to_owned(), make()));
            if self.recent.len() >= self.keep {
                self.older = std::mem::take(&mut self.recent);
            }
            return self.recent.entry(key).or_insert(value);
        }
        self.recent.get_mut(key).expect("held in the recent half, as just checked")
    }

    /// Set `key` to `value` only while it still holds `expected`; whether it did.
    pub fn replace_if(&mut self, key: &K, expected: &V, value: V) -> bool
    where
        V: PartialEq,
    {
        match self.recent.get_mut(key).or_else(|| self.older.get_mut(key)) {
            Some(held) if held == expected => {
                *held = value;
                true
            }
            _ => false,
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.recent.len() + self.older.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_older_half_goes_first_and_a_noted_again_key_stays() {
        let mut m = Bounded::new(2);
        for (k, v) in [("a", 1), ("b", 2), ("c", 3)] {
            assert_eq!(m.insert(k, v), None);
        }
        assert_eq!(m.insert("a", 10), Some(1), "a key noted again returns what it held");
        m.insert("d", 4);
        assert_eq!(m.insert("a", 11), Some(10), "still held, now from the older half");
        m.insert("e", 5);
        assert_eq!((m.get(&"a"), m.get(&"b"), m.get(&"c"), m.get(&"e")), (Some(&11), None, None, Some(&5)));
        assert!(m.len() <= 4);
    }
}
