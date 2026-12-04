//! **A map that holds at most `cap` entries**, forgetting the one noted longest ago when a new key
//! arrives at the cap (a key noted again counts as new). The process-wide caches here
//! ([`super::image_tags`], [`super::favorites`])
//! fill from every listing the backend reads, so they need a bound, and a bound that drops one
//! old entry costs one re-read where emptying the map would cost all of them.

use std::borrow::Borrow;
use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;

pub struct Bounded<K, V> {
    cap: usize,
    map: HashMap<K, (u64, V)>,
    /// Keys by the tick they were last noted at; the first is the next to go.
    order: BTreeMap<u64, K>,
    tick: u64,
}

impl<K: Hash + Eq + Clone, V> Bounded<K, V> {
    pub fn new(cap: usize) -> Self {
        Self { cap, map: HashMap::new(), order: BTreeMap::new(), tick: 0 }
    }

    /// Set `key` to `value` and make it the newest, returning the value it held; at the cap a new
    /// key evicts the one noted longest ago.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        self.tick += 1;
        let held = self.map.insert(key.clone(), (self.tick, value));
        match &held {
            Some((old, _)) => {
                self.order.remove(old);
            }
            None if self.map.len() > self.cap => {
                if let Some((_, oldest)) = self.order.pop_first() {
                    self.map.remove(&oldest);
                }
            }
            None => {}
        }
        self.order.insert(self.tick, key);
        held.map(|(_, v)| v)
    }

    pub fn get<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.map.get(key).map(|(_, v)| v)
    }

    /// Set `key` to `value` only while it still holds `expected`; whether it did.
    pub fn replace_if(&mut self, key: &K, expected: &V, value: V) -> bool
    where
        V: PartialEq,
    {
        match self.map.get_mut(key) {
            Some((_, held)) if held == expected => {
                *held = value;
                true
            }
            _ => false,
        }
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
    fn the_key_noted_longest_ago_goes_first_and_a_noted_again_key_stays() {
        let mut m = Bounded::new(3);
        for (k, v) in [("a", 1), ("b", 2), ("c", 3)] {
            assert_eq!(m.insert(k, v), None);
        }
        assert_eq!(m.insert("a", 10), Some(1), "an update returns what it replaced");
        assert_eq!(m.len(), 3);
        m.insert("d", 4);
        assert_eq!((m.get(&"a"), m.get(&"b"), m.get(&"d")), (Some(&10), None, Some(&4)));
        assert_eq!(m.len(), 3);
    }
}
