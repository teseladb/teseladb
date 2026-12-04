//! Tests of the hash table (025 FR-011) against an ordered map as the oracle: what goes in is found, what did not
//! is not, keys that share a hash stay apart, and the table grows a stretch of blocks at a time.

use std::collections::BTreeMap;

use teseladb_columns::hash_table::{Entry, GROWTH_STRETCH, HashTable};
use teseladb_hash::Keyed;
use teseladb_types::Rng;

/// What the tests keep in a table: a key and what goes with it.
type Pair = (u64, u64);

/// How many times fewer entries the tests take under Miri, which runs them some thousand times slower: enough
/// to grow the table several times, and no more.
const FEWER: u64 = if cfg!(miri) { 25 } else { 1 };

fn same(key: u64) -> impl Fn(&Pair) -> bool {
    move |entry| entry.0 == key
}

/// Checks that the table holds what the oracle holds and nothing else.
fn assert_holds(table: &HashTable<Pair>, oracle: &BTreeMap<u64, u64>, hash: impl Fn(u64) -> u64) {
    assert_eq!(table.len(), oracle.len());
    assert_eq!(table.is_empty(), oracle.is_empty());
    for (key, value) in oracle {
        assert_eq!(table.find(hash(*key), same(*key)), Some(&(*key, *value)), "key {key}");
    }
    let mut seen: Vec<Pair> = table
        .iter()
        .map(|(entry_hash, entry)| {
            assert_eq!(entry_hash, hash(entry.0), "the hash kept with key {}", entry.0);
            *entry
        })
        .collect();
    seen.sort_unstable();
    assert_eq!(seen, oracle.iter().map(|(key, value)| (*key, *value)).collect::<Vec<_>>());
}

#[test]
fn what_goes_in_is_found_and_what_did_not_is_not() {
    let keyed = Keyed::new(0x5eed);
    let hash = |key: u64| keyed.word(key);
    let mut rng = Rng::new(1);
    let mut table = HashTable::new();
    let mut oracle = BTreeMap::new();
    for _ in 0..20_000 / FEWER {
        let key = rng.range(0, 1 << 40);
        if oracle.insert(key, key ^ 0xff).is_none() {
            table.insert(hash(key), (key, key ^ 0xff));
        }
    }
    assert_holds(&table, &oracle, hash);
    for _ in 0..20_000 / FEWER {
        let absent = rng.range(1 << 40, 1 << 41);
        assert_eq!(table.find(hash(absent), same(absent)), None);
    }
}

#[test]
fn a_key_is_inserted_once_and_found_after() {
    // The use of an aggregation: one entry for each group, whatever times its key comes.
    let keyed = Keyed::new(9);
    let mut rng = Rng::new(2);
    let mut table = HashTable::new();
    let mut oracle = BTreeMap::new();
    for _ in 0..50_000 / FEWER {
        let key = rng.range(0, 3_000 / FEWER);
        let (entry, inserted) = table.find_or_insert_with(keyed.word(key), same(key), || (key, 0));
        entry.1 += 1;
        let count = oracle.entry(key).or_insert(0);
        assert_eq!(inserted, *count == 0, "key {key}");
        *count += 1;
    }
    assert_holds(&table, &oracle, |key| keyed.word(key));
}

#[test]
fn keys_that_share_a_hash_stay_apart() {
    // The worst a hash can do: every key the same hash, the same slot mark with another position, and the same
    // position with another mark.
    let hashes: [(&str, fn(u64) -> u64); 4] = [
        ("one hash for all", |_| 0x1234_5678_9abc_def0),
        ("one mark for all", |key| key << 7 | 0x55),
        ("one position for all", |key| 0xabcd << 7 | key & 0x7f),
        ("a few hashes", |key| (key % 5) * 0x0101_0101_0101_0101),
    ];
    for (name, hash) in hashes {
        let mut table = HashTable::new();
        let mut oracle = BTreeMap::new();
        // Keys that share a hash are searched one after another, so many of them cost their square.
        let keys = if cfg!(miri) { 150 } else { 600 };
        for key in 0..keys {
            table.insert(hash(key), (key, key * 3));
            oracle.insert(key, key * 3);
        }
        assert_holds(&table, &oracle, hash);
        for absent in keys..keys + 100 {
            assert_eq!(table.find(hash(absent), same(absent)), None, "{name}: key {absent}");
        }
    }
}

#[test]
fn the_table_grows_a_stretch_of_blocks_at_a_time() {
    let keyed = Keyed::new(77);
    let hash = |key: u64| keyed.word(key);
    let mut table = HashTable::new();
    let mut oracle = BTreeMap::new();
    let (mut growths, mut steps_growing) = (0, 0);
    for key in 0..40_000 / FEWER {
        let (was_growing, pending) = (table.is_growing(), table.pending_blocks());
        table.insert(hash(key), (key, key));
        oracle.insert(key, key);
        if table.is_growing() && !was_growing {
            growths += 1;
        } else {
            // No insertion moves more than a stretch of the blocks that were left to move.
            assert!(pending - table.pending_blocks().min(pending) <= GROWTH_STRETCH, "key {key}");
        }
        if table.is_growing() {
            steps_growing += 1;
            // While it grows, what is in either table is found.
            for probe in [0, key / 2, key] {
                assert_eq!(
                    table.find(hash(probe), same(probe)),
                    Some(&(probe, probe)),
                    "key {probe} at {key}"
                );
            }
            assert_eq!(table.find(hash(key + 1), same(key + 1)), None);
        }
        if key % 4_099 == 0 {
            assert_holds(&table, &oracle, hash);
        }
    }
    // The first tables are of a stretch of blocks or less and are left in one insertion.
    assert!(growths >= if cfg!(miri) { 3 } else { 8 }, "{growths} growths");
    assert!(steps_growing > growths * 2, "{steps_growing} insertions found the table growing");
    assert_holds(&table, &oracle, hash);
}

#[test]
fn what_changes_while_the_table_grows_is_kept() {
    let keyed = Keyed::new(5);
    let hash = |key: u64| keyed.word(key);
    let mut table = HashTable::new();
    let mut oracle = BTreeMap::new();
    let mut rng = Rng::new(3);
    for round in 0..30_000 / FEWER {
        table.insert(hash(round), (round, 0));
        oracle.insert(round, 0);
        // An entry of before changes, wherever it is by now.
        let key = rng.range(0, round + 1);
        let entry = table.find_mut(hash(key), same(key)).expect("it went in");
        entry.1 += round;
        *oracle.get_mut(&key).expect("it went in") += round;
    }
    assert_holds(&table, &oracle, hash);
}

#[test]
fn spare_work_finishes_a_growth() {
    let keyed = Keyed::new(6);
    let hash = |key: u64| keyed.word(key);
    let mut table = HashTable::new();
    let mut oracle = BTreeMap::new();
    let mut key = 0;
    while !(table.is_growing() && table.pending_blocks() > 3 * GROWTH_STRETCH) {
        table.insert(hash(key), (key, key));
        oracle.insert(key, key);
        key += 1;
    }
    let pending = table.pending_blocks();
    assert!(table.grow(GROWTH_STRETCH));
    assert_eq!(table.pending_blocks(), pending - GROWTH_STRETCH);
    assert_holds(&table, &oracle, hash);
    assert!(!table.grow(usize::MAX));
    assert!(!table.is_growing() && table.pending_blocks() == 0);
    assert!(!table.grow(1));
    assert_holds(&table, &oracle, hash);
}

/// Asking the processor for the places of a hash is a hint: it takes any hash, of a table with no entry, with
/// entries or growing, and what the table holds is what it held.
#[test]
fn asking_for_the_places_of_a_hash_changes_nothing() {
    let keyed = Keyed::new(11);
    let hash = |key: u64| keyed.word(key);
    let mut table: HashTable<Pair> = HashTable::new();
    let mut oracle = BTreeMap::new();
    for asked in [0, 1, u64::MAX, 1 << 63, 0x7f, 0x80] {
        table.prefetch(asked);
    }
    for key in 0..5_000 / FEWER {
        table.prefetch(hash(key + 8));
        table.insert(hash(key), (key, !key));
        oracle.insert(key, !key);
        table.prefetch(u64::MAX - key);
    }
    for key in 0..10_000 / FEWER {
        table.prefetch(hash(key));
    }
    assert_holds(&table, &oracle, hash);
}

#[test]
fn a_table_made_for_its_entries_does_not_grow() {
    let keyed = Keyed::new(8);
    for entries in [0, 1, 7, 8, 1_000, if cfg!(miri) { 2_000 } else { 30_000 }] {
        let mut table = HashTable::with_capacity(entries);
        let reserved = table.allocated_bytes();
        for key in 0..entries as u64 {
            table.insert(keyed.word(key), (key, key));
            assert!(!table.is_growing(), "{entries} entries: grew at {key}");
        }
        assert_eq!(table.allocated_bytes(), reserved);
        assert_eq!(table.len(), entries);
    }
}

#[test]
fn the_memory_of_a_table_follows_its_entries() {
    let keyed = Keyed::new(8);
    let mut table = HashTable::new();
    let empty = table.allocated_bytes();
    let per_entry = size_of::<(u64, Pair)>() + 1;
    assert!(empty <= 8 * per_entry, "{empty} bytes with no entry");
    let mut most = 0;
    for key in 0..50_000 / FEWER {
        table.insert(keyed.word(key), (key, key));
        let reserved = table.allocated_bytes();
        // Twice the entries at most when it has just grown, and the old table beside it while it moves.
        let bound = if table.is_growing() { 5 } else { 3 };
        assert!(
            reserved <= (table.len() + 8) * per_entry * bound,
            "{reserved} bytes for {} entries",
            table.len()
        );
        most = most.max(reserved);
    }
    assert!(table.allocated_bytes() >= table.len() * per_entry);
    assert!(most >= table.allocated_bytes());
}

#[test]
fn an_emptied_table_keeps_its_room_and_takes_entries_again() {
    let keyed = Keyed::new(10);
    let hash = |key: u64| keyed.word(key);
    for growing in [false, true] {
        let mut table = HashTable::new();
        let mut key = 0;
        // Emptied at rest, and emptied in the middle of a growth.
        while table.len() < 500 || table.is_growing() != growing {
            table.insert(hash(key), (key, key));
            key += 1;
        }
        let capacity = table.capacity();
        assert!(capacity >= table.len());
        table.clear();
        assert!(table.is_empty() && !table.is_growing() && table.pending_blocks() == 0);
        assert!(
            table.capacity() >= capacity,
            "{} entries of room after {capacity}",
            table.capacity()
        );
        assert_eq!(table.iter().count(), 0);
        assert_eq!(table.find(hash(1), same(1)), None);
        let reserved = table.allocated_bytes();
        let mut oracle = BTreeMap::new();
        for key in 0..capacity as u64 {
            table.insert(hash(key), (key, key + 1));
            oracle.insert(key, key + 1);
        }
        assert_eq!(table.allocated_bytes(), reserved);
        assert_holds(&table, &oracle, hash);
    }
    assert_eq!(HashTable::<Pair>::with_capacity(100).capacity(), 112);
    assert_eq!(HashTable::<Pair>::new().capacity(), 7);
}

#[test]
fn an_entry_is_the_value_that_is_there_or_the_place_for_one() {
    // The use of a dictionary: the table keeps the number of each word, and the words live in a list that the
    // search reads and the insertion writes.
    let keyed = Keyed::new(12);
    let mut words: Vec<String> = Vec::new();
    let mut table: HashTable<usize> = HashTable::new();
    let mut numbers = Vec::new();
    for round in 0..3_000 / FEWER {
        let word = format!("word {}", round % 700 / FEWER.min(7));
        let hash = keyed.bytes(word.as_bytes());
        let number = match table.entry(hash, |number| words[*number] == word) {
            Entry::Occupied(number) => *number,
            Entry::Vacant(place) => {
                words.push(word.clone());
                *place.insert(words.len() - 1)
            }
        };
        assert_eq!(words[number], word);
        numbers.push(number);
    }
    assert_eq!(table.len(), words.len());
    assert!(words.len() < numbers.len() && numbers.iter().all(|number| *number < words.len()));
    // The short forms of the same.
    let hash = keyed.bytes(b"another");
    let fresh = words.len();
    assert_eq!(*table.entry(hash, |number| words[*number] == "another").or_insert(fresh), fresh);
    words.push("another".to_string());
    assert_eq!(
        *table.entry(hash, |number| words[*number] == "another").or_insert(usize::MAX),
        fresh
    );
    assert_eq!(
        *table.entry(hash, |number| words[*number] == "another").or_insert_with(|| usize::MAX),
        fresh
    );
    let last = keyed.bytes(b"last");
    assert_eq!(
        *table.entry(last, |number| words[*number] == "last").or_insert_with(|| fresh + 1),
        fresh + 1
    );
    assert_eq!(table.len(), fresh + 2);
}

#[test]
fn a_thread_has_the_seed_it_is_given_for_the_tables_no_statement_owns() {
    use teseladb_columns::hash_table::{set_thread_seed, thread_keyed};
    // Tests run each in a thread of their own, so this one starts with the seed of a thread that was given none.
    let unset = thread_keyed();
    assert_eq!(unset.word(7), thread_keyed().word(7));
    set_thread_seed(0xfeed);
    assert_eq!(thread_keyed(), Keyed::new(0xfeed));
    assert_ne!(thread_keyed().word(7), unset.word(7));
    // Another thread does not see it.
    let elsewhere = std::thread::spawn(|| thread_keyed().word(7)).join().expect("the thread ends");
    assert_eq!(elsewhere, unset.word(7));
}

#[test]
fn the_standard_maps_of_the_sql_hash_with_the_seed_of_their_thread() {
    use std::hash::BuildHasher;
    use teseladb_columns::hash_table::{DefaultHashBuilder, HashMap, HashSet, set_thread_seed};
    set_thread_seed(0xabc);
    let builder = DefaultHashBuilder::default();
    assert_eq!(builder.hash_one(42_u64), Keyed::new(0xabc).hash_one(42_u64));
    let mut map: HashMap<u64, u64> = HashMap::default();
    map.insert(1, 2);
    assert_eq!(
        map.hasher().hash_one(42_u64),
        builder.hash_one(42_u64),
        "a map takes the thread's seed"
    );
    let set: HashSet<u64> = (0..10).collect();
    assert_eq!(set.hasher().hash_one(7_u64), builder.hash_one(7_u64), "so does a set collected");
    let sized = <HashSet<u64>>::with_capacity_and_hasher(8, Default::default());
    assert_eq!(sized.hasher().hash_one(7_u64), builder.hash_one(7_u64));
    // The standard library's hasher is 16 bytes, the node's four keys 32: the aliases never name the former.
    assert_eq!(size_of::<DefaultHashBuilder>(), 32);
    assert_eq!(
        size_of::<HashMap<u64, u64>>(),
        size_of::<std::collections::HashMap<u64, u64, Keyed>>()
    );
    set_thread_seed(0xdef);
    assert_ne!(DefaultHashBuilder::default().hash_one(42_u64), builder.hash_one(42_u64));
    assert_eq!(
        map.hasher().hash_one(42_u64),
        builder.hash_one(42_u64),
        "a map keeps the seed it was built with"
    );
}

#[test]
fn a_value_of_any_size_is_kept() {
    let keyed = Keyed::new(4);
    let mut small: HashTable<u8> = HashTable::default();
    let mut wide: HashTable<[u64; 5]> = HashTable::default();
    for key in 0..200_u8 {
        small.insert(keyed.word(u64::from(key)), key);
        wide.insert(keyed.word(u64::from(key)), [u64::from(key); 5]);
    }
    for key in 0..200_u8 {
        assert_eq!(small.find(keyed.word(u64::from(key)), |value| *value == key), Some(&key));
        assert_eq!(
            wide.find(keyed.word(u64::from(key)), |value| value[0] == u64::from(key)),
            Some(&[u64::from(key); 5])
        );
    }
    assert_eq!(
        format!("{:?}", HashTable::<u8>::new()),
        "HashTable { len: 0, blocks: 1, pending_blocks: 0 }"
    );
}
