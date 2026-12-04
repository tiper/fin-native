//! **A map that holds at most `cap` entries**, forgetting the oldest when a new key arrives at the
//! cap. The process-wide caches here ([`super::image_tags`], [`super::favorites`]) fill from every
//! listing the backend reads, so they need a bound, and a bound that drops the older half costs
//! one re-read per entry where emptying the map would cost every one.
//!
//! Two generations: entries are noted into `recent`; when it holds half the cap, it becomes
//! `older` and the previous `older` is dropped. An entry noted again moves to `recent`, so what
//! every listing re-reads is never the one to go.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;

pub struct Bounded<K, V> {
    half: usize,
    recent: HashMap<K, V>,
    older: HashMap<K, V>,
}

impl<K: Hash + Eq, V> Bounded<K, V> {
    pub fn new(cap: usize) -> Self {
        Self { half: cap / 2, recent: HashMap::new(), older: HashMap::new() }
    }

    /// Set `key` to `value` and make it recent, returning the value it held.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        let held = self.older.remove(&key);
        if self.recent.len() >= self.half && !self.recent.contains_key(&key) {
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
        let mut m = Bounded::new(4);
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
