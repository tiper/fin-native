//! **A map that holds at most `cap` entries**, forgetting the one noted longest ago when a new key
//! arrives at the cap. The process-wide caches here ([`super::image_tags`], [`super::favorites`])
//! fill from every listing the backend reads, so they need a bound, and a bound that drops one
//! old entry costs one re-read where emptying the map would cost all of them.

use std::borrow::Borrow;
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

pub struct Bounded<K, V> {
    cap: usize,
    map: HashMap<K, V>,
    /// Keys in the order they first arrived; the front is the next to go.
    order: VecDeque<K>,
}

impl<K: Hash + Eq + Clone, V> Bounded<K, V> {
    pub fn new(cap: usize) -> Self {
        Self { cap, map: HashMap::new(), order: VecDeque::new() }
    }

    /// Set `key` to `value`, returning the value it held; at the cap a new key evicts the oldest.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        if let Some(held) = self.map.get_mut(&key) {
            return Some(std::mem::replace(held, value));
        }
        if self.map.len() >= self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, value);
        None
    }

    pub fn get<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.map.get(key)
    }

    /// Set `key` to `value` only while it still holds `expected`; whether it did.
    pub fn replace_if(&mut self, key: &K, expected: &V, value: V) -> bool
    where
        V: PartialEq,
    {
        match self.map.get_mut(key) {
            Some(held) if held == expected => {
                *held = value;
                true
            }
            _ => false,
        }
    }

    /// Forget every entry (a different user's marks are not this user's).
    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_oldest_key_goes_first_and_an_update_neither_grows_nor_reorders() {
        let mut m = Bounded::new(3);
        for (k, v) in [("a", 1), ("b", 2), ("c", 3)] {
            assert_eq!(m.insert(k, v), None);
        }
        assert_eq!(m.insert("a", 10), Some(1), "an update returns what it replaced");
        assert_eq!(m.len(), 3);
        m.insert("d", 4);
        assert_eq!((m.get(&"a"), m.get(&"b"), m.get(&"d")), (None, Some(&2), Some(&4)));
        assert_eq!(m.len(), 3);
    }
}
