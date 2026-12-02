//! A map and a set that keep their keys in the order they came in (025 FR-009).
//!
//! The rules of the plan walk what they collected in the order they found it, so that the same statement gives
//! the same plan. The keys live in a vector, in their order, and the node's open table finds the place of a key
//! by its hash.

use crate::common::HashMap;
use std::borrow::Borrow;
use std::collections::hash_map::Entry;
use std::fmt;
use std::hash::{BuildHasher, BuildHasherDefault, Hash, Hasher};

use crate::common::DefaultHashBuilder;

/// The hasher of a table whose keys are hashes already: it gives back the hash it is fed.
#[derive(Debug, Default, Clone, Copy)]
struct Hashed(u64);

impl Hasher for Hashed {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(*byte);
        }
    }

    fn write_u64(&mut self, hash: u64) {
        self.0 = hash;
    }
}

/// A value that stands for a key without being one, such as a pair of references for a pair of values: it hashes
/// as the key does and says whether it is equal to one. A lookup with it copies nothing.
pub trait Equivalent<K: ?Sized> {
    /// Whether this value stands for `key`.
    fn equivalent(&self, key: &K) -> bool;
}

/// Where the keys of one hash are among the entries: nearly always one place.
#[derive(Debug, Clone)]
enum Places {
    One(usize),
    Several(Vec<usize>),
}

/// A map whose entries are walked in the order their keys were first put in.
#[derive(Clone)]
pub struct IndexMap<K, V> {
    entries: Vec<(K, V)>,
    /// The places in `entries` of the keys of each hash.
    places: HashMap<u64, Places, BuildHasherDefault<Hashed>>,
    hasher: DefaultHashBuilder,
}

impl<K, V> Default for IndexMap<K, V> {
    fn default() -> Self {
        Self::with_capacity(0)
    }
}

impl<K, V> IndexMap<K, V> {
    /// A map with no entries.
    pub fn new() -> Self {
        Self::default()
    }

    /// A map with no entries and room for so many.
    pub fn with_capacity(entries: usize) -> Self {
        Self {
            entries: Vec::with_capacity(entries),
            places: HashMap::with_capacity_and_hasher(entries, BuildHasherDefault::default()),
            hasher: DefaultHashBuilder::default(),
        }
    }

    /// How many entries the map has.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the map has no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The entries in the order their keys came in.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&K, &V)> + ExactSizeIterator {
        self.entries.iter().map(|(key, value)| (key, value))
    }

    /// The keys in the order they came in.
    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &K> + ExactSizeIterator {
        self.entries.iter().map(|(key, _)| key)
    }

    /// The values in the order their keys came in.
    pub fn values(&self) -> impl DoubleEndedIterator<Item = &V> + ExactSizeIterator {
        self.entries.iter().map(|(_, value)| value)
    }

    /// The keys in the order they came in, taken out of the map.
    pub fn into_keys(self) -> impl DoubleEndedIterator<Item = K> + ExactSizeIterator {
        self.entries.into_iter().map(|(key, _)| key)
    }

    /// The values in the order their keys came in, taken out of the map.
    pub fn into_values(self) -> impl DoubleEndedIterator<Item = V> + ExactSizeIterator {
        self.entries.into_iter().map(|(_, value)| value)
    }
}

impl<K: Hash + Eq, V> IndexMap<K, V> {
    /// The place of a key among the entries, when the map has it.
    pub fn get_index_of<Q>(&self, key: &Q) -> Option<usize>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let is_key = |place: &usize| self.entries[*place].0.borrow() == key;
        match self.places.get(&self.hasher.hash_one(key))? {
            Places::One(place) => is_key(place).then_some(*place),
            Places::Several(places) => places.iter().copied().find(|place| is_key(place)),
        }
    }

    /// The place of the key a value stands for, when the map has it.
    pub fn get_index_of_equivalent<Q>(&self, key: &Q) -> Option<usize>
    where
        Q: Hash + Equivalent<K> + ?Sized,
    {
        let is_key = |place: &usize| key.equivalent(&self.entries[*place].0);
        match self.places.get(&self.hasher.hash_one(key))? {
            Places::One(place) => is_key(place).then_some(*place),
            Places::Several(places) => places.iter().copied().find(|place| is_key(place)),
        }
    }

    /// Whether the map has the key.
    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.get_index_of(key).is_some()
    }

    /// The value under a key, when the map has it.
    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.get_index_of(key).map(|place| &self.entries[place].1)
    }

    /// The value under a key, to change it, when the map has it.
    pub fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.get_index_of(key).map(|place| &mut self.entries[place].1)
    }

    /// Puts a value under a key. A key the map already has keeps its place and gives back the value it had.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        if let Some(place) = self.get_index_of(&key) {
            return Some(std::mem::replace(&mut self.entries[place].1, value));
        }
        let place = self.entries.len();
        match self.places.entry(self.hasher.hash_one(&key)) {
            Entry::Vacant(free) => {
                free.insert(Places::One(place));
            }
            Entry::Occupied(mut taken) => match taken.get_mut() {
                Places::One(other) => *taken.get_mut() = Places::Several(vec![*other, place]),
                Places::Several(places) => places.push(place),
            },
        }
        self.entries.push((key, value));
        None
    }

    /// Takes a key out with its value. The last entry takes its place, so the order of the others stays and the
    /// last one moves: it is the way that costs the same whatever the size of the map.
    pub fn swap_remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let place = self.get_index_of(key)?;
        self.forget(self.hasher.hash_one(key), place);
        let (_, value) = self.entries.swap_remove(place);
        // The entry that was last is at the place of the one that left: its hash must say so.
        if let Some((moved, _)) = self.entries.get(place) {
            let last = self.entries.len();
            match self.places.get_mut(&self.hasher.hash_one(moved)) {
                Some(Places::One(old)) => *old = place,
                Some(Places::Several(places)) => {
                    for old in places.iter_mut().filter(|old| **old == last) {
                        *old = place;
                    }
                }
                None => {}
            }
        }
        Some(value)
    }

    /// Takes a place out of those of a hash.
    fn forget(&mut self, hash: u64, place: usize) {
        if let Entry::Occupied(mut taken) = self.places.entry(hash) {
            match taken.get_mut() {
                Places::One(_) => {
                    taken.remove();
                }
                Places::Several(places) => {
                    places.retain(|other| *other != place);
                    if let [only] = places.as_slice() {
                        *taken.get_mut() = Places::One(*only);
                    }
                }
            }
        }
    }
}

impl<K: fmt::Debug, V: fmt::Debug> fmt::Debug for IndexMap<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

/// Two maps are equal when they hold the same entries, whatever the order they came in.
impl<K: Hash + Eq, V: PartialEq> PartialEq for IndexMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().all(|(key, value)| other.get(key) == Some(value))
    }
}

impl<K: Hash + Eq, V: Eq> Eq for IndexMap<K, V> {}

impl<K: Hash + Eq, V> Extend<(K, V)> for IndexMap<K, V> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, entries: I) {
        for (key, value) in entries {
            self.insert(key, value);
        }
    }
}

impl<K: Hash + Eq, V> FromIterator<(K, V)> for IndexMap<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(entries: I) -> Self {
        let mut map = Self::new();
        map.extend(entries);
        map
    }
}

impl<K, V> IntoIterator for IndexMap<K, V> {
    type Item = (K, V);
    type IntoIter = std::vec::IntoIter<(K, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

/// A set whose values are walked in the order they were first put in.
pub struct IndexSet<T> {
    map: IndexMap<T, ()>,
}

impl<T> Default for IndexSet<T> {
    fn default() -> Self {
        Self { map: IndexMap::default() }
    }
}

impl<T> IndexSet<T> {
    /// A set with no values.
    pub fn new() -> Self {
        Self::default()
    }

    /// A set with no values and room for so many.
    pub fn with_capacity(values: usize) -> Self {
        Self { map: IndexMap::with_capacity(values) }
    }

    /// How many values the set has.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether the set has no values.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// The values in the order they came in.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> + ExactSizeIterator {
        self.map.keys()
    }
}

impl<T: Hash + Eq> IndexSet<T> {
    /// Puts a value in. False when the set already had it, and then the value keeps its place.
    pub fn insert(&mut self, value: T) -> bool {
        if self.map.contains_key(&value) {
            return false;
        }
        self.map.insert(value, ());
        true
    }

    /// Whether the set has the value.
    pub fn contains<Q>(&self, value: &Q) -> bool
    where
        T: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.map.contains_key(value)
    }

    /// Whether the set has the value another stands for.
    pub fn contains_equivalent<Q>(&self, value: &Q) -> bool
    where
        Q: Hash + Equivalent<T> + ?Sized,
    {
        self.map.get_index_of_equivalent(value).is_some()
    }

    /// Takes a value out. The last value takes its place. False when the set did not have it.
    pub fn swap_remove<Q>(&mut self, value: &Q) -> bool
    where
        T: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.map.swap_remove(value).is_some()
    }

    /// The place of a value among those of the set, when the set has it.
    pub fn get_index_of<Q>(&self, value: &Q) -> Option<usize>
    where
        T: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.map.get_index_of(value)
    }
}

impl<T: Clone> Clone for IndexSet<T> {
    fn clone(&self) -> Self {
        Self { map: self.map.clone() }
    }
}

impl<T: fmt::Debug> fmt::Debug for IndexSet<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

/// Two sets are equal when they hold the same values, whatever the order they came in.
impl<T: Hash + Eq> PartialEq for IndexSet<T> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().all(|value| other.contains(value))
    }
}

impl<T: Hash + Eq> Eq for IndexSet<T> {}

impl<T: Hash + Eq> Extend<T> for IndexSet<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, values: I) {
        for value in values {
            self.insert(value);
        }
    }
}

impl<T: Hash + Eq> FromIterator<T> for IndexSet<T> {
    fn from_iter<I: IntoIterator<Item = T>>(values: I) -> Self {
        let mut set = Self::new();
        set.extend(values);
        set
    }
}

impl<T: Hash + Eq, const N: usize> From<[T; N]> for IndexSet<T> {
    fn from(values: [T; N]) -> Self {
        values.into_iter().collect()
    }
}

impl<T> IntoIterator for IndexSet<T> {
    type Item = T;
    type IntoIter = std::iter::Map<std::vec::IntoIter<(T, ())>, fn((T, ())) -> T>;

    fn into_iter(self) -> Self::IntoIter {
        fn value<T>(entry: (T, ())) -> T {
            entry.0
        }
        self.map.entries.into_iter().map(value as fn((T, ())) -> T)
    }
}

impl<'a, T> IntoIterator for &'a IndexSet<T> {
    type Item = &'a T;
    type IntoIter = std::iter::Map<std::slice::Iter<'a, (T, ())>, fn(&'a (T, ())) -> &'a T>;

    fn into_iter(self) -> Self::IntoIter {
        fn value<T>(entry: &(T, ())) -> &T {
            &entry.0
        }
        self.map.entries.iter().map(value as fn(&'a (T, ())) -> &'a T)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_map_is_walked_in_the_order_its_keys_came_in() {
        let mut map = IndexMap::new();
        for (place, name) in ["tesela", "nodo", "lote", "fila"].into_iter().enumerate() {
            assert_eq!(map.insert(name.to_string(), place), None);
        }
        assert_eq!(
            map.keys().map(String::as_str).collect::<Vec<_>>(),
            ["tesela", "nodo", "lote", "fila"]
        );
        assert_eq!(map.values().copied().collect::<Vec<_>>(), [0, 1, 2, 3]);
        assert_eq!(
            (map.len(), map.is_empty(), IndexMap::<u8, u8>::new().is_empty()),
            (4, false, true)
        );
        assert_eq!(
            (map.get("lote"), map.get("otro"), map.get_index_of("fila")),
            (Some(&2), None, Some(3))
        );
        assert!(map.contains_key("nodo") && !map.contains_key("otro"));
        assert_eq!(map.into_values().collect::<Vec<_>>(), [0, 1, 2, 3]);
    }

    #[test]
    fn a_key_put_in_again_keeps_its_place_and_gives_back_its_value() {
        let mut map: IndexMap<u32, &str> = [(3, "c"), (1, "a"), (2, "b")].into_iter().collect();
        assert_eq!(map.insert(1, "A"), Some("a"));
        assert_eq!(map.iter().collect::<Vec<_>>(), [(&3, &"c"), (&1, &"A"), (&2, &"b")]);
        *map.get_mut(&2).expect("a key of the map") = "B";
        assert_eq!(map.clone().into_iter().collect::<Vec<_>>(), [(3, "c"), (1, "A"), (2, "B")]);
        assert_eq!(map.clone().into_keys().collect::<Vec<_>>(), [3, 1, 2]);
        assert_eq!(format!("{map:?}"), r#"{3: "c", 1: "A", 2: "B"}"#);
    }

    #[test]
    fn many_keys_are_all_found_and_a_copy_finds_them_too() {
        let mut map = IndexMap::new();
        for key in 0..5_000_u64 {
            map.insert(key * 7, key);
        }
        let copy = map.clone();
        assert!(
            (0..5_000_u64)
                .all(|key| map.get(&(key * 7)) == Some(&key) && copy.get(&(key * 7)) == Some(&key))
        );
        assert!((0..5_000_u64).all(|key| map.get(&(key * 7 + 1)).is_none()));
        assert_eq!(
            copy.keys().copied().collect::<Vec<_>>(),
            (0..5_000_u64).map(|key| key * 7).collect::<Vec<_>>()
        );
    }

    #[test]
    fn maps_and_sets_are_equal_whatever_the_order_their_entries_came_in() {
        let one: IndexMap<u8, u8> = [(1, 1), (2, 2)].into_iter().collect();
        let turned: IndexMap<u8, u8> = [(2, 2), (1, 1)].into_iter().collect();
        let other: IndexMap<u8, u8> = [(1, 1), (2, 3)].into_iter().collect();
        assert!(one == turned && one != other && one != IndexMap::new());
        assert!(IndexSet::from([1, 2, 3]) == IndexSet::from([3, 2, 1]));
        assert!(
            IndexSet::from([1, 2, 3]) != IndexSet::from([1, 2])
                && IndexSet::from([1, 2]) != IndexSet::from([1, 4])
        );
    }

    #[test]
    fn a_key_taken_out_leaves_its_place_to_the_last_one_and_the_rest_are_still_found() {
        let mut map: IndexMap<u64, u64> = (0..1_000).map(|key| (key * 3, key)).collect();
        assert_eq!(map.swap_remove(&9), Some(3));
        assert_eq!(map.swap_remove(&9), None, "it was already out");
        assert_eq!(
            (map.len(), map.get_index_of(&2_997)),
            (999, Some(3)),
            "the last one took the place"
        );
        assert!((0..1_000).filter(|key| *key != 3).all(|key| map.get(&(key * 3)) == Some(&key)));
        for key in (0..1_000).filter(|key| key % 2 == 0) {
            map.swap_remove(&(key * 3));
        }
        assert!((0..1_000).all(|key| map.contains_key(&(key * 3)) == (key % 2 == 1 && key != 3)));
        assert_eq!(map.insert(0, 7), None);
        assert_eq!(map.get(&0), Some(&7));
        let mut set = IndexSet::with_capacity(4);
        set.extend(["a", "b", "c"]);
        assert!(set.swap_remove("a") && !set.swap_remove("z"));
        assert_eq!(set.iter().copied().collect::<Vec<_>>(), ["c", "b"]);
        assert!(IndexMap::<u8, u8>::with_capacity(8).is_empty());
    }

    /// A key whose every value has the same hash, so that all of them share one place in the table.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Colliding(u8);

    impl Hash for Colliding {
        fn hash<H: Hasher>(&self, _state: &mut H) {}
    }

    #[test]
    fn keys_of_one_hash_are_found_and_taken_out_one_by_one() {
        let mut map: IndexMap<Colliding, u8> = (0..3).map(|key| (Colliding(key), key)).collect();
        assert!((0..3).all(|key| map.get(&Colliding(key)) == Some(&key)));
        assert_eq!(map.swap_remove(&Colliding(0)), Some(0), "two keys keep the hash");
        assert_eq!((map.get(&Colliding(1)), map.get(&Colliding(2))), (Some(&1), Some(&2)));
        assert_eq!(map.swap_remove(&Colliding(1)), Some(1), "one key keeps the hash");
        assert_eq!(map.get(&Colliding(2)), Some(&2));
        assert_eq!(map.swap_remove(&Colliding(2)), Some(2));
        assert!(map.is_empty() && map.get(&Colliding(2)).is_none());
    }

    #[test]
    fn a_set_keeps_each_value_once_and_in_its_order() {
        let mut set = IndexSet::new();
        assert!(set.insert("b") && set.insert("a") && !set.insert("b"));
        set.extend(["c", "a"]);
        assert_eq!(set.iter().copied().collect::<Vec<_>>(), ["b", "a", "c"]);
        assert_eq!((set.len(), set.is_empty(), IndexSet::<u8>::new().is_empty()), (3, false, true));
        assert!(set.contains("a") && !set.contains("z"));
        assert_eq!((set.get_index_of("c"), set.get_index_of("z")), (Some(2), None));
        assert_eq!((&set).into_iter().copied().collect::<Vec<_>>(), ["b", "a", "c"]);
        assert_eq!(format!("{:?}", set.clone()), r#"{"b", "a", "c"}"#);
        assert_eq!(set.into_iter().collect::<Vec<_>>(), ["b", "a", "c"]);
    }
}
