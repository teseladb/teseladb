//! Translated from utils/activity/pgstat_shmem.c of the reference (see NOTICE): what a node has counted of each object.
//! Every node keeps what its own sessions did, and who reads them adds the counters of all of them.

use std::collections::{BTreeMap, VecDeque};

use teseladb_rel_core::Oid;
use teseladb_types::{Decoder, Encoder};

use crate::node::message::{Decoded, bad, get_all};

/// What the counters are of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Kind {
    /// A database; the one without number is of the shared relations.
    Database = 1,
    /// A table or an index.
    Relation = 2,
    /// A function.
    Function = 3,
    /// A replication slot.
    Slot = 4,
    /// A subscription.
    Subscription = 5,
    /// A session, by its number.
    Backend = 6,
    /// The archive of the log.
    Archiver = 7,
    /// The writer of the blocks.
    BgWriter = 8,
    /// The checkpoints.
    Checkpointer = 9,
    /// Reads and writes, by kind of session, object and context.
    Io = 10,
    /// The waits for locks, by the kind of the lock.
    Lock = 11,
    /// The caches of the state of the transactions, by cache.
    Slru = 12,
    /// The log.
    Wal = 13,
    /// What is read ahead of the log while a node recovers: only the moment of its reset.
    Prefetch = 14,
}

/// Every kind, with the name that the functions know it by. The last one is none of theirs.
pub const KINDS: [(Kind, &str); 14] = [
    (Kind::Database, "database"),
    (Kind::Relation, "relation"),
    (Kind::Function, "function"),
    (Kind::Slot, "replslot"),
    (Kind::Subscription, "subscription"),
    (Kind::Backend, "backend"),
    (Kind::Archiver, "archiver"),
    (Kind::BgWriter, "bgwriter"),
    (Kind::Checkpointer, "checkpointer"),
    (Kind::Io, "io"),
    (Kind::Lock, "lock"),
    (Kind::Slru, "slru"),
    (Kind::Wal, "wal"),
    (Kind::Prefetch, "recovery_prefetch"),
];

impl Kind {
    /// The name that the functions know it by.
    #[must_use]
    pub fn name(self) -> &'static str {
        KINDS.into_iter().find(|(kind, _)| *kind == self).map_or("", |(_, name)| name)
    }

    /// Whether there is always one of them, for the whole cluster.
    #[must_use]
    pub fn is_fixed(self) -> bool {
        self >= Kind::Archiver
    }

    /// What has the moment of its last reset, when it is fixed.
    #[must_use]
    pub fn whole(self) -> Key {
        Key { kind: self, database: Oid::INVALID, object: 0 }
    }
}

/// The object the counters are of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key {
    /// Its kind.
    pub kind: Kind,
    /// Its database, invalid for what is of the whole cluster.
    pub database: Oid,
    /// Its number.
    pub object: u64,
}

/// The counters of a database, by place.
pub mod database {
    use super::fields;
    fields! {
        COMMITS, ROLLBACKS, FETCHED, HIT, RETURNED, FOUND, INSERTED, UPDATED, DELETED, TEMP_FILES, TEMP_BYTES, DEADLOCKS,
        READ_TIME, WRITE_TIME, SESSIONS, SESSION_TIME, ACTIVE_TIME, IDLE_TIME, ABANDONED, FATAL, KILLED, TO_LAUNCH,
        LAUNCHED, RESET
    }
}

/// The counters of a table or an index, by place.
pub mod relation {
    use super::fields;
    fields! {
        SCANS, LAST_SCAN, RETURNED, FOUND, INSERTED, UPDATED, DELETED, HOT, NEW_PAGE, LIVE, DEAD, CHANGED,
        SINCE_VACUUM, FETCHED, HIT, LAST_VACUUM, VACUUMS, LAST_AUTO_VACUUM, AUTO_VACUUMS, LAST_ANALYZE, ANALYZES,
        LAST_AUTO_ANALYZE, AUTO_ANALYZES, VACUUM_TIME, AUTO_VACUUM_TIME, ANALYZE_TIME, AUTO_ANALYZE_TIME, RESET
    }
}

/// The counters of the checkpoints, by place: the moment of their reset goes first.
pub mod checkpoint {
    /// Those that someone asked for.
    pub const REQUESTED: usize = 1;
}

/// The counters of a function, by place.
pub mod function {
    use super::fields;
    fields! { CALLS, TOTAL, OWN, RESET }
}

/// Numbers names from 0, and says how many they are.
macro_rules! fields {
    ($($name:ident),*) => {
        #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
        enum Place { $($name,)* Count }
        $(#[doc = concat!("The place of ", stringify!($name), ".")] pub const $name: usize = Place::$name as usize;)*
        /// How many there are.
        pub const COUNT: usize = Place::Count as usize;
    };
}
use fields;

/// The places that are moments: of several nodes, the last one counts.
fn is_moment(kind: Kind, place: usize) -> bool {
    match kind {
        Kind::Database => place == database::RESET,
        Kind::Relation => matches!(
            place,
            relation::LAST_SCAN
                | relation::LAST_VACUUM
                | relation::LAST_AUTO_VACUUM
                | relation::LAST_ANALYZE
                | relation::LAST_AUTO_ANALYZE
                | relation::RESET
        ),
        Kind::Function => place == function::RESET,
        // The others have the moment of their reset first.
        _ => place == 0,
    }
}

/// Counters, by place. Those that are missing at the end are 0.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counters(pub Vec<i64>);

impl Counters {
    /// One of them.
    #[must_use]
    pub fn get(&self, place: usize) -> i64 {
        self.0.get(place).copied().unwrap_or(0)
    }

    /// One of them, to change it.
    pub fn at(&mut self, place: usize) -> &mut i64 {
        if self.0.len() <= place {
            self.0.resize(place + 1, 0);
        }
        &mut self.0[place]
    }

    /// Adds those of another count of the same kind.
    pub fn merge(&mut self, kind: Kind, other: &Counters) {
        for (place, n) in other.0.iter().enumerate() {
            let mine = self.at(place);
            *mine = if is_moment(kind, place) { (*mine).max(*n) } else { mine.saturating_add(*n) };
        }
    }
}

/// The counters of some objects, with the key of each one.
pub type Counted = Vec<(Key, Counters)>;

/// Something to do with the counters of a node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatAsk {
    /// To give those of a kind in a database, of one object or of all.
    Read(Kind, Oid, Option<u64>),
    /// To give those of a kind in every database.
    ReadAll(Kind),
    /// To leave at 0 some places of an object that has them, before one of the nodes says what they are.
    Zero(Key, Vec<u8>),
    /// To leave at 0 all those of an object, with the moment.
    Reset(Key, i64),
    /// To leave at 0 those of a kind, in a database or everywhere, with the moment.
    ResetAll(Kind, Option<Oid>, i64),
    /// To leave at 0 everything of a database, with the moment.
    ResetDatabase(Oid, i64),
    /// To note only the moment.
    Moment(Key, i64),
    /// To forget an object that does not exist any more.
    Forget(Key),
}

/// What a node has counted.
#[derive(Clone, Debug, Default)]
pub struct StatTable(BTreeMap<Key, Counters>, Gone);

/// The last tables and functions that were dropped, whose number nothing else takes soon.
#[derive(Clone, Debug, Default)]
struct Gone(VecDeque<Key>);

impl Gone {
    const MOST: usize = 1024;

    fn note(&mut self, key: Key) {
        if matches!(key.kind, Kind::Relation | Kind::Function) {
            if self.0.len() == Self::MOST {
                self.0.pop_front();
            }
            self.0.push_back(key);
        }
    }
}

impl StatTable {
    /// Adds what a session counted. What it used before another one dropped it does not come back.
    pub fn add(&mut self, mut counted: Counted) {
        if !self.1.0.is_empty() {
            counted.retain(|(key, _)| !self.1.0.contains(key));
        }
        for (key, counters) in counted {
            self.0.entry(key).or_default().merge(key.kind, &counters);
        }
    }

    /// Notes when the count of what there is always one of began, unless it is known from before.
    pub fn start(&mut self, now: i64) {
        for (kind, _) in KINDS.into_iter().filter(|(k, _)| k.is_fixed()) {
            let counters = self.0.entry(kind.whole()).or_default();
            if counters.get(reset_place(kind)) == 0 {
                *counters.at(reset_place(kind)) = now;
            }
        }
    }

    /// Forgets a session that ends.
    pub fn leave(&mut self, backend: i32) {
        self.0.remove(&backend_key(backend));
    }

    /// Everything, to keep it while the node is stopped.
    #[must_use]
    pub fn all(&self) -> Counted {
        self.0.iter().map(|(k, c)| (*k, c.clone())).collect()
    }

    /// Everything as bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        // The sessions end with the node.
        let kept: Counted =
            self.all().into_iter().filter(|(k, _)| k.kind != Kind::Backend).collect();
        put_counted(&mut e, &kept);
        e.finish()
    }

    /// Adds what [`Self::encode`] gave before the node stopped. What cannot be read is as if it was not there: the count
    /// starts again. Gives whether it was read.
    pub fn restore(&mut self, bytes: &[u8]) -> bool {
        let mut d = Decoder::new(bytes);
        let counted = get_counted(&mut d);
        let good = counted.is_ok() && d.remaining() == 0;
        if good {
            self.add(counted.unwrap_or_default());
        }
        good
    }

    fn of_kind(&self, kind: Kind, database: Option<Oid>) -> Counted {
        let first = Key { kind, database: database.unwrap_or(Oid::INVALID), object: 0 };
        let inside = |k: &Key| k.kind == kind && database.is_none_or(|d| d == k.database);
        self.0.range(first..).take_while(|(k, _)| inside(k)).map(|(k, c)| (*k, c.clone())).collect()
    }

    /// Does what another node, or this one, asks, and gives what it asks for.
    pub fn answer(&mut self, ask: &StatAsk) -> Counted {
        match ask {
            StatAsk::Read(kind, database, Some(object)) => {
                let key = Key { kind: *kind, database: *database, object: *object };
                return self.0.get(&key).map(|c| (key, c.clone())).into_iter().collect();
            }
            StatAsk::Read(kind, database, None) => return self.of_kind(*kind, Some(*database)),
            StatAsk::ReadAll(kind) => return self.of_kind(*kind, None),
            StatAsk::Zero(key, places) => {
                if let Some(counters) = self.0.get_mut(key) {
                    places.iter().for_each(|p| *counters.at(usize::from(*p)) = 0);
                }
            }
            StatAsk::Reset(key, at) => {
                if let Some(counters) = self.0.get_mut(key) {
                    *counters = reset(key.kind, *at);
                }
            }
            StatAsk::ResetAll(kind, database, at) => {
                for (key, _) in self.of_kind(*kind, *database) {
                    self.0.insert(key, reset(key.kind, *at));
                }
                if kind.is_fixed() {
                    self.0.insert(kind.whole(), reset(*kind, *at));
                }
            }
            StatAsk::ResetDatabase(database, at) => {
                for (key, counters) in self.0.iter_mut().filter(|(k, _)| k.database == *database) {
                    *counters = reset(key.kind, *at);
                }
            }
            StatAsk::Moment(key, at) => {
                *self.0.entry(*key).or_default().at(reset_place(key.kind)) = *at;
            }
            StatAsk::Forget(key) => {
                self.0.remove(key);
                self.1.note(*key);
                if key.kind == Kind::Database {
                    self.0.retain(|k, _| k.database != key.database);
                }
            }
        }
        Vec::new()
    }
}

/// What has the counters of a session.
#[must_use]
pub fn backend_key(backend: i32) -> Key {
    let object = u64::from(backend.cast_unsigned());
    Key { kind: Kind::Backend, database: Oid::INVALID, object }
}

/// The place of the moment of the last reset of a kind.
#[must_use]
pub fn reset_place(kind: Kind) -> usize {
    match kind {
        Kind::Database => database::RESET,
        Kind::Relation => relation::RESET,
        Kind::Function => function::RESET,
        _ => 0,
    }
}

fn reset(kind: Kind, at: i64) -> Counters {
    let mut counters = Counters::default();
    *counters.at(reset_place(kind)) = at;
    counters
}

/// Adds what several nodes counted. What each one keeps may be under 0, as a row made in one is removed in another, but
/// not all of it.
#[must_use]
pub fn together(answers: impl IntoIterator<Item = Counted>) -> BTreeMap<Key, Counters> {
    let mut all = StatTable::default();
    answers.into_iter().for_each(|counted| all.add(counted));
    for (key, counters) in &mut all.0 {
        if key.kind == Kind::Relation {
            for place in [relation::LIVE, relation::DEAD] {
                let n = counters.at(place);
                *n = (*n).max(0);
            }
        }
    }
    all.0
}

/// The fewest bytes of a key.
const KEY_LEN: usize = 6;

pub(super) fn put_key(e: &mut Encoder, key: &Key) {
    e.u8(key.kind as u8).u32(key.database.0).var(key.object);
}

fn get_kind(d: &mut Decoder<'_>) -> Decoded<Kind> {
    let code = d.u8()?;
    match KINDS.into_iter().find(|(k, _)| *k as u8 == code) {
        Some((kind, _)) => Ok(kind),
        None => bad(d),
    }
}

pub(super) fn get_key(d: &mut Decoder<'_>) -> Decoded<Key> {
    Ok(Key { kind: get_kind(d)?, database: Oid(d.u32()?), object: d.var()? })
}

/// Writes some counters.
pub(crate) fn put_counted(e: &mut Encoder, counted: &Counted) {
    e.var(counted.len() as u64);
    for (key, counters) in counted {
        put_key(e, key);
        e.var(counters.0.len() as u64);
        counters.0.iter().for_each(|n| {
            e.i64(*n);
        });
    }
}

/// Reads what [`put_counted`] wrote.
pub(crate) fn get_counted(d: &mut Decoder<'_>) -> Decoded<Counted> {
    get_all(d, KEY_LEN + 1, |d| Ok((get_key(d)?, Counters(get_all(d, 8, |d| d.i64())?))))
}

/// Writes what is asked.
pub(crate) fn put_ask(e: &mut Encoder, ask: &StatAsk) {
    match ask {
        StatAsk::Read(kind, database, object) => {
            e.u8(1).u8(*kind as u8).u32(database.0).bool(object.is_some());
            e.var(object.unwrap_or(0));
        }
        StatAsk::ReadAll(kind) => {
            e.u8(2).u8(*kind as u8);
        }
        StatAsk::Zero(key, places) => {
            put_key(e.u8(3), key);
            e.bytes(places);
        }
        StatAsk::Reset(key, at) => {
            put_key(e.u8(4), key);
            e.i64(*at);
        }
        StatAsk::ResetAll(kind, database, at) => {
            e.u8(5).u8(*kind as u8).bool(database.is_some());
            e.u32(database.unwrap_or_default().0).i64(*at);
        }
        StatAsk::Forget(key) => put_key(e.u8(6), key),
        StatAsk::ResetDatabase(database, at) => {
            e.u8(7).u32(database.0).i64(*at);
        }
        StatAsk::Moment(key, at) => {
            put_key(e.u8(8), key);
            e.i64(*at);
        }
    }
}

/// Reads what [`put_ask`] wrote.
pub(crate) fn get_ask(d: &mut Decoder<'_>) -> Decoded<StatAsk> {
    Ok(match d.u8()? {
        1 => {
            let (kind, database) = (get_kind(d)?, Oid(d.u32()?));
            let (one, object) = (d.bool()?, d.var()?);
            StatAsk::Read(kind, database, one.then_some(object))
        }
        2 => StatAsk::ReadAll(get_kind(d)?),
        3 => {
            let (key, places) = (get_key(d)?, d.bytes()?.to_vec());
            // A place out of those of a table would make the counters grow as much as it says.
            if places.iter().any(|p| usize::from(*p) >= relation::COUNT) {
                return bad(d);
            }
            StatAsk::Zero(key, places)
        }
        4 => StatAsk::Reset(get_key(d)?, d.i64()?),
        5 => {
            let (kind, one) = (get_kind(d)?, d.bool()?);
            let database = Oid(d.u32()?);
            StatAsk::ResetAll(kind, one.then_some(database), d.i64()?)
        }
        6 => StatAsk::Forget(get_key(d)?),
        7 => StatAsk::ResetDatabase(Oid(d.u32()?), d.i64()?),
        8 => StatAsk::Moment(get_key(d)?, d.i64()?),
        _ => return bad(d),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(object: u64) -> Key {
        Key { kind: Kind::Relation, database: Oid(5), object }
    }

    fn with(values: &[(usize, i64)]) -> Counters {
        let mut counters = Counters::default();
        values.iter().for_each(|(place, n)| *counters.at(*place) = *n);
        counters
    }

    #[test]
    fn the_nodes_add_up() {
        let (mut a, mut b) = (StatTable::default(), StatTable::default());
        a.add(vec![(table(1), with(&[(relation::LIVE, 3), (relation::LAST_SCAN, 50)]))]);
        b.add(vec![(table(1), with(&[(relation::LIVE, -2), (relation::LAST_SCAN, 40)]))]);
        let read = StatAsk::Read(Kind::Relation, Oid(5), Some(1));
        let all = together([a.answer(&read), b.answer(&read)]);
        assert_eq!(all[&table(1)].get(relation::LIVE), 1);
        assert_eq!(all[&table(1)].get(relation::LAST_SCAN), 50);
        // Together they cannot be under 0.
        let all = together([b.answer(&read)]);
        assert_eq!(all[&table(1)].get(relation::LIVE), 0);
    }

    #[test]
    fn a_kind_is_read_and_reset_by_itself() {
        let mut t = StatTable::default();
        let of = |kind, database, object| Key { kind, database: Oid(database), object };
        let keys = [
            of(Kind::Database, 5, 0),
            of(Kind::Relation, 4, 9),
            of(Kind::Relation, 5, 1),
            of(Kind::Relation, 5, 2),
            of(Kind::Function, 5, 1),
        ];
        t.add(keys.iter().map(|k| (*k, with(&[(0, 1)]))).collect());
        let read = |t: &mut StatTable, ask| {
            t.answer(&ask).into_iter().map(|(k, c)| (k, c.get(0))).collect::<Vec<_>>()
        };
        let of_five = StatAsk::Read(Kind::Relation, Oid(5), None);
        assert_eq!(read(&mut t, of_five.clone()), [(keys[2], 1), (keys[3], 1)]);
        assert_eq!(read(&mut t, StatAsk::ReadAll(Kind::Relation)).len(), 3);
        t.answer(&StatAsk::Reset(keys[2], 77));
        assert_eq!(read(&mut t, of_five.clone()), [(keys[2], 0), (keys[3], 1)]);
        t.answer(&StatAsk::ResetAll(Kind::Relation, Some(Oid(5)), 80));
        assert_eq!(t.answer(&of_five)[1].1.get(relation::RESET), 80);
        assert_eq!(read(&mut t, StatAsk::Read(Kind::Relation, Oid(4), None)), [(keys[1], 1)]);
        t.answer(&StatAsk::Forget(keys[0]));
        assert_eq!(t.all().len(), 1);
        t.answer(&StatAsk::Forget(keys[1]));
        t.add(keys.iter().map(|k| (*k, with(&[(0, 1)]))).collect());
        let all: Vec<Key> = t.all().into_iter().map(|(k, _)| k).collect();
        assert_eq!(
            all,
            [keys[0], keys[2], keys[3], keys[4]],
            "a table that was dropped does not come back"
        );
    }

    #[test]
    fn what_there_is_always_has_the_moment_it_began() {
        let mut t = StatTable::default();
        t.start(10);
        t.start(20);
        let moment = |t: &mut StatTable| t.answer(&StatAsk::ReadAll(Kind::Wal))[0].1.get(0);
        assert_eq!(moment(&mut t), 10);
        t.answer(&StatAsk::ResetAll(Kind::Wal, None, 30));
        assert_eq!(moment(&mut t), 30);
        t.add(vec![(backend_key(4), with(&[(1, 1)]))]);
        t.leave(4);
        assert!(t.answer(&StatAsk::ReadAll(Kind::Backend)).is_empty());
    }

    #[test]
    fn what_is_asked_and_answered_travels() {
        let key = table(1 << 40);
        let asks = [
            StatAsk::Read(Kind::Io, Oid(1), None),
            StatAsk::Read(Kind::Relation, Oid(1), Some(8)),
            StatAsk::ReadAll(Kind::Lock),
            StatAsk::Zero(key, vec![relation::LIVE as u8]),
            StatAsk::Reset(key, -4),
            StatAsk::ResetAll(Kind::Function, Some(Oid(2)), 9),
            StatAsk::ResetAll(Kind::Slot, None, 9),
            StatAsk::Forget(key),
            StatAsk::ResetDatabase(Oid(5), 1),
            StatAsk::Moment(key, 1),
        ];
        for ask in asks {
            let mut e = Encoder::new();
            put_ask(&mut e, &ask);
            assert_eq!(get_ask(&mut Decoder::new(&e.finish())), Ok(ask));
        }
        let counted = vec![(key, with(&[(3, -1)])), (table(2), Counters::default())];
        let mut e = Encoder::new();
        put_counted(&mut e, &counted);
        assert_eq!(get_counted(&mut Decoder::new(&e.finish())), Ok(counted));
        let mut e = Encoder::new();
        put_ask(&mut e, &StatAsk::Zero(key, vec![255]));
        assert!(get_ask(&mut Decoder::new(&e.finish())).is_err());
    }
}
