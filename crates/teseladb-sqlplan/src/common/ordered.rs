//! A map and a set that keep their keys in the order they came in (025 FR-009).
//!
//! The rules of the plan walk what they collected in the order they found it, so that the same statement gives
//! the same plan. The keys live in a vector, in their order, and the node's open table finds the place of a key
//! by its hash.

use std::borrow::Borrow;
use std::fmt;
use std::hash::{BuildHasher, Hash};

use teseladb_columns::hash_table::HashTable;

use crate::common::DefaultHashBuilder;

/// A map whose entries are walked in the order their keys were first put in.
pub struct IndexMap<K, V> {
    entries: Vec<(K, V)>,
    /// The place in `entries` of each key, found by the hash of the key.
    places: HashTable<usize>,
    hasher: DefaultHashBuilder,
}

impl<K, V> Default for IndexMap<K, V> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            places: HashTable::new(),
            hasher: DefaultHashBuilder::default(),
        }
    }
}

impl<K, V> IndexMap<K, V> {
    /// A map with no entries.
    pub fn new() -> Self {
        Self::default()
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
        let hash = self.hasher.hash_one(key);
        self.places.find(hash, |place| self.entries[*place].0.borrow() == key).copied()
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
        self.places.insert(self.hasher.hash_one(&key), self.entries.len());
        self.entries.push((key, value));
        None
    }
}

impl<K: Clone, V: Clone> Clone for IndexMap<K, V> {
    fn clone(&self) -> Self {
        // The places are found by hashes of this map's hasher, which the copy keeps: they are the same table.
        let mut places = HashTable::with_capacity(self.entries.len());
        for (hash, place) in self.places.iter() {
            places.insert(hash, *place);
        }
        Self { entries: self.entries.clone(), places, hasher: self.hasher }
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
