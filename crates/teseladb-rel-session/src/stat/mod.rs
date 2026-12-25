//! Translated from utils/activity/pgstat.c, pgstat_database.c and pgstat_function.c of the reference (see NOTICE): what a
//! session counts of the use of the tables, the functions and the databases, and how it reads what all of them counted. A
//! session tells its node when a transaction ends and it waits for its client, so what it tells never waits for a timer.

mod functions;
pub mod meter;
pub mod pending;
pub mod server;
mod sessions;
pub mod spi;
pub(crate) mod statements;
pub mod store;
pub mod table;
mod whole;
pub(crate) mod workers;

pub use statements::are_kept as statements_are_kept;

use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_rel_catalog::dependency::{Deletion, Droppers};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_proc;
use teseladb_rel_core::usage::{BlockUsage, Usage};
use teseladb_rel_core::{
    Datum, HashMap, Oid, PgFn, Session, Severity, SqlError, SqlResult, states,
};
use teseladb_rel_store::maintenance::{Report, Work};
use teseladb_rel_txn::locks::{Object, tables};
use teseladb_rel_types::hash::hash_bytes_extended;

use self::pending::{Fate, Pending};
use self::store::ScanCounts;
use self::table::{
    Counters, Key, Kind, StatAsk, backend_key, checkpoint, database, relation, together,
};
use crate::channel;
use crate::node::{Activity, Answer, Ask, State, activity, peers};

/// What a function of SQL gives.
type Given = SqlResult<Option<Datum>>;

/// The functions, by `prosrc`.
pub const FUNCTIONS: [&[(&str, PgFn)]; 4] =
    [functions::FUNCTIONS, sessions::FUNCTIONS, whole::FUNCTIONS, server::FUNCTIONS];

/// The names of the caches of the state of the transactions. The last one is of all the others.
const CACHES: [&str; 8] = [
    "commit_timestamp",
    "multixact_member",
    "multixact_offset",
    "notify",
    "serializable",
    "subtransaction",
    "transaction",
    "other",
];

/// The bytes of a block.
const BLOCK: i64 = 8192;
/// How many objects of a kind are asked for one by one in a transaction before all of them are read at once.
const ONE_BY_ONE: usize = 8;

/// The counters of the log, by place: the first one of every kind without its own list is the moment of its reset.
pub mod wal {
    /// The records.
    pub const RECORDS: usize = 1;
    /// The whole blocks.
    pub const IMAGES: usize = 2;
    /// The bytes.
    pub const BYTES: usize = 3;
    /// How many times its buffers were full.
    pub const FULL: usize = 4;
}

/// The counters of the reads and writes of some blocks, by place.
pub mod io {
    /// The blocks found in memory.
    pub const HITS: usize = 1;
    /// The blocks read.
    pub const READS: usize = 2;
    /// The blocks written.
    pub const WRITES: usize = 3;
    /// How long the reads took, in microseconds.
    pub const READ_TIME: usize = 4;
    /// How long the writes took.
    pub const WRITE_TIME: usize = 5;
    /// How many places a kind of blocks has: in the counters of a session, those of the tables come first, then those of
    /// the temporary ones, and then those of the log.
    pub const COUNT: usize = 5;
}

/// The waits for the locks of a kind, by place.
pub mod lock {
    /// How many there were longer than `deadlock_timeout`.
    pub const WAITS: usize = 1;
    /// How long they took, in microseconds.
    pub const TIME: usize = 2;
}

/// How a connection ends, when it is not its client who says goodbye.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The client was gone.
    Abandoned,
    /// An error.
    Fatal,
    /// Someone asked for it.
    Killed,
}

/// How much of a kind was read in the transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Extent {
    /// So many objects, one by one.
    Some(usize),
    /// All of them.
    Whole,
}

/// What was read in the transaction.
#[derive(Default)]
pub(crate) struct Read {
    /// What every session did.
    pub sessions: Option<Rc<[Activity]>>,
    /// The objects asked for, without counters if nobody counted anything of them.
    objects: HashMap<Key, Option<Counters>>,
    /// How much of each kind, in a database or in all of them.
    extents: HashMap<(Kind, Option<Oid>), Extent>,
    /// When everything was read, with `snapshot`.
    at: Option<i64>,
    /// How long it lasted when it was read: what was read with another setting is forgotten.
    lasts: Option<Consistency>,
}

/// What a session counts.
#[derive(Default)]
pub(crate) struct Stats {
    pub pending: Pending,
    /// What the scans of each table by each index, or by none, count while they go.
    pub scans: HashMap<(Oid, Oid, Oid), Rc<ScanCounts>>,
    /// The table whose rows a command writes again, with the relation they are read through.
    pub again: Option<(Oid, Oid)>,
    /// What the prepared transaction that the session ends did.
    ending: Option<Vec<u8>>,
    /// The microseconds spent in functions that are counted.
    pub functions: i64,
    /// What the store had used the last time it was looked at.
    used: Usage,
    commits: i64,
    rollbacks: i64,
    /// The state the session is in, since when, and how long it was working and waiting in a transaction.
    state: (State, i64),
    active: i64,
    idle: i64,
    /// Until when the time of the session is counted; none before it has its database.
    reported: Option<i64>,
    pub read: Read,
    /// Why the connection ends, when an error ends it.
    end: Option<End>,
}

/// Those of a session.
pub(crate) fn of(s: &mut Session) -> &mut Stats {
    s.slot::<Stats>()
}

/// Whether the use of the tables is counted.
pub(crate) fn counts(s: &Session) -> bool {
    s.guc.on("track_counts", true)
}

/// Takes what [`Report`] says of the tables.
pub fn install(s: &mut Session) {
    *s.slot::<Report>() = Report(Some(maintained));
}

/// Counts a checkpoint that someone asked for.
pub(crate) fn checkpoint(s: &mut Session) {
    *of(s).pending.other(Kind::Checkpointer.whole()).at(checkpoint::REQUESTED) += 1;
}

/// The database that the counters of a table are of: none when it is of all of them.
pub(crate) fn database_of(s: &Session, table: Oid) -> Oid {
    match tables::relation(s.database, table) {
        Object::Relation { database, .. } => database,
        _ => s.database,
    }
}

/// The key of a table or an index.
pub(crate) fn relation_key(s: &Session, table: Oid) -> Key {
    Key { kind: Kind::Relation, database: database_of(s, table), object: u64::from(table.0) }
}

/// The key of a function.
pub(crate) fn function_key(s: &Session, function: Oid) -> Key {
    Key { kind: Kind::Function, database: s.database, object: u64::from(function.0) }
}

/// The key of a database.
pub(crate) fn database_key(database: Oid) -> Key {
    Key { kind: Kind::Database, database, object: 0 }
}

/// The key of the waits for the locks of a kind, by its number.
pub(crate) fn lock_key(kind: u64) -> Key {
    Key { object: kind + 1, ..Kind::Lock.whole() }
}

/// The key of a cache of the state of the transactions, by its place in [`CACHES`].
fn cache_key(place: usize) -> Key {
    Key { object: place as u64 + 1, ..Kind::Slru.whole() }
}

/// The key of a replication slot, which has a number made of its name.
pub(crate) fn slot_key(name: &str) -> Key {
    let object = hash_bytes_extended(name.as_bytes(), 0);
    Key { kind: Kind::Slot, database: Oid::INVALID, object }
}

/// The session has its database and starts to work: `pgstat_report_connect`.
pub fn connected(s: &mut Session, at: i64) {
    let key = database_key(s.database);
    let stats = of(s);
    stats.reported = Some(at);
    *stats.pending.other(key).at(database::SESSIONS) += 1;
}

/// Notes that an error ends the connection, if it does.
pub(crate) fn failed(s: &mut Session, e: &SqlError) {
    if e.severity < Severity::Fatal {
        return;
    }
    of(s).end.get_or_insert(match e.code {
        states::ADMIN_SHUTDOWN => End::Killed,
        states::CONNECTION_FAILURE => End::Abandoned,
        _ => End::Fatal,
    });
}

/// The connection ends, because its client was gone or not: `pgstat_report_disconnect`, with what was not told yet.
pub fn disconnected(s: &mut Session, abandoned: bool) {
    if of(s).reported.is_none() {
        return;
    }
    let end = of(s).end.or(abandoned.then_some(End::Abandoned));
    let place = end.map(|end| match end {
        End::Abandoned => database::ABANDONED,
        End::Fatal => database::FATAL,
        End::Killed => database::KILLED,
    });
    if let Some(place) = place {
        let key = database_key(s.database);
        *of(s).pending.other(key).at(place) += 1;
    }
    flush(s);
}

/// Counts how long the session was in the state it leaves.
pub(crate) fn state(s: &mut Session, state: State, now: i64) {
    let stats = of(s);
    let (before, since) = std::mem::replace(&mut stats.state, (state, now));
    let time = (now - since).max(0);
    match before {
        State::Running | State::FastPath => stats.active += time,
        State::IdleInTransaction | State::IdleInTransactionAborted => stats.idle += time,
        _ => {}
    }
}

/// Counts a deadlock that the session broke.
pub(crate) fn deadlock(s: &mut Session) {
    if counts(s) {
        let key = database_key(s.database);
        *of(s).pending.other(key).at(database::DEADLOCKS) += 1;
    }
}

/// Counts what the scans did until now with the rest of what is of their tables.
pub(crate) fn gather_scans(s: &mut Session) {
    let stats = of(s);
    for ((database, table, index), scan) in &stats.scans {
        scan.take(*database, *table, *index, &mut stats.pending);
    }
    stats.scans.retain(|_, scan| Rc::strong_count(scan) > 1);
}

/// The transaction ends.
pub(crate) fn ended(s: &mut Session, commit: bool) {
    meter::ended(s, commit);
    crate::limits::holds_rows(s, false);
    // What was read of an object that goes with the transaction goes with it too.
    gather_scans(s);
    let stats = of(s);
    stats.read = Read::default();
    if commit {
        stats.commits += 1;
    } else {
        stats.rollbacks += 1;
    }
    let gone = stats.pending.ended(commit);
    forget(s, gone);
}

/// The kind of what [`keep_prepared`] leaves with a transaction that is prepared.
pub(crate) const PREPARED: &str = "statistics";

/// Leaves what the transaction did with it: it counts when it ends.
pub(crate) fn keep_prepared(s: &mut Session) -> SqlResult<()> {
    match of(s).pending.of_transaction() {
        Some(bytes) => s.txn().keep_prepared(s, PREPARED, bytes),
        None => Ok(()),
    }
}

/// The transaction is prepared, and what it did is not of the session.
pub(crate) fn prepared(s: &mut Session) {
    let stats = of(s);
    stats.read = Read::default();
    stats.pending.left();
}

/// Takes what [`keep_prepared`] left with the transaction that the session ends.
pub(crate) fn end_prepared(s: &mut Session, bytes: &[u8], _: bool) -> SqlResult<()> {
    of(s).ending = Some(bytes.to_vec());
    Ok(())
}

/// A prepared transaction ended. It is one more, besides that of the statement that ends it.
pub(crate) fn prepared_ended(s: &mut Session, commit: bool) -> SqlResult<()> {
    if let Some(bytes) = of(s).ending.take() {
        let taken = of(s).pending.taken(&bytes);
        taken
            .map_err(|e| SqlError::internal(format!("the use of a prepared transaction: {e:?}")))?;
    }
    ended(s, commit);
    Ok(())
}

/// A part of the transaction ends.
pub(crate) fn sub_ended(s: &mut Session, commit: bool, depth: usize) {
    gather_scans(s);
    let gone = of(s).pending.sub_ended(commit, depth);
    forget(s, gone);
}

fn forget(s: &mut Session, gone: Vec<Key>) {
    for key in gone {
        tell(s, StatAsk::Forget(key));
    }
}

/// Tells every node something about what they count. A session without nodes tells nobody.
fn tell(s: &mut Session, ask: StatAsk) {
    if let Ok(peers) = peers(s) {
        peers.tell(&Ask::Stats(ask));
    }
}

/// Notes that the transaction makes or drops something that is counted.
pub(crate) fn fated(s: &mut Session, key: Key, fate: Fate) {
    let depth = s.txn().depth(s).max(1);
    if fate == Fate::Dropped {
        gather_scans(s);
    }
    of(s).pending.fated(key, depth, fate);
    if fate == Fate::Made && key.kind == Kind::Subscription {
        // The nodes have a subscription from the start, so that what is left at 0 has its moment.
        of(s).pending.other(key);
    }
}

/// Who dropped the functions before the statistics did it too.
#[derive(Default)]
struct DropFunction(Option<fn(&mut Session, ObjectAddress, Deletion) -> SqlResult<()>>);

/// Takes away what is counted of a function with it: `pgstat_drop_function`. After the crate that drops them is there.
pub(crate) fn install_functions(s: &mut Session) {
    let droppers = &mut s.slot::<Droppers>().by_catalog;
    let before = droppers.insert(pg_proc::PROCEDURE_RELATION_ID, |s, of, how| {
        let Some(drop) = s.slot::<DropFunction>().0 else {
            return Err(SqlError::internal("nobody drops the functions"));
        };
        drop(s, of, how)?;
        let key = function_key(s, of.object);
        fated(s, key, Fate::Dropped);
        Ok(())
    });
    s.slot::<DropFunction>().0 = before;
}

/// Adds the use of some blocks from a place on.
fn add_blocks(c: &mut Counters, from: usize, used: &BlockUsage) {
    for (place, n) in [
        (io::HITS, used.hit),
        (io::READS, used.read),
        (io::WRITES, used.written),
        (io::READ_TIME, used.read_time),
        (io::WRITE_TIME, used.write_time),
    ] {
        *c.at(from + place) += n.cast_signed();
    }
}

/// The key of the reads and writes of the sessions of the clients: of the tables (0) or of the temporary ones (1).
pub(crate) fn io_key(object: u64) -> Key {
    Key { object: object + 1, ..Kind::Io.whole() }
}

/// Counts what the statements used since the last time: the blocks, the log and the files.
fn gather_usage(s: &mut Session, backend: Option<i32>) {
    let now = *s.slot::<Usage>();
    let database = s.database;
    let stats = of(s);
    let used = now.since(std::mem::replace(&mut stats.used, now));
    if used == Usage::default() {
        return;
    }
    let pending = &mut stats.pending;
    let spilled = used.temporary.written * BLOCK.cast_unsigned();
    if database.is_valid() {
        let all = pending.other(database_key(database));
        let (tables, own) = (&used.shared, &used.local);
        *all.at(database::TEMP_BYTES) += used.temporary.written.cast_signed() * BLOCK;
        *all.at(database::READ_TIME) += (tables.read_time + own.read_time).cast_signed();
        *all.at(database::WRITE_TIME) += (tables.write_time + own.write_time).cast_signed();
    }
    for (object, blocks) in [&used.shared, &used.local].into_iter().enumerate() {
        if *blocks == BlockUsage::default() {
            continue;
        }
        add_blocks(pending.other(io_key(object as u64)), 0, blocks);
        if let Some(backend) = backend {
            add_blocks(pending.other(backend_key(backend)), io::COUNT * object, blocks);
        }
    }
    if spilled > 0 {
        meter::spilled(s, spilled);
    }
    let pending = &mut of(s).pending;
    let log = [
        (wal::RECORDS, used.log_records),
        (wal::IMAGES, used.log_images),
        (wal::BYTES, used.log_bytes),
        (wal::FULL, used.log_full),
    ];
    if log.iter().all(|(_, n)| *n == 0) {
        return;
    }
    let of_session = backend.map(|b| (backend_key(b), 2 * io::COUNT));
    for (key, from) in [Some((Kind::Wal.whole(), 0)), of_session].into_iter().flatten() {
        let counters = pending.other(key);
        for (place, n) in log {
            *counters.at(from + place) += n.cast_signed();
        }
    }
}

/// Tells the node what is counted: `pgstat_report_stat`. Outside a transaction.
pub(crate) fn flush(s: &mut Session) {
    statements::flush(s);
    let backend = channel::of(s).ok().map(|c| c.port().backend());
    gather_scans(s);
    gather_usage(s, backend);
    meter::flush(s);
    let (now, database) = (s.env().now(), s.database);
    let stats = of(s);
    if let Some(reported) = stats.reported {
        let whole = stats.pending.other(database_key(database));
        *whole.at(database::COMMITS) += std::mem::take(&mut stats.commits);
        *whole.at(database::ROLLBACKS) += std::mem::take(&mut stats.rollbacks);
        *whole.at(database::SESSION_TIME) += (now - reported).max(0);
        *whole.at(database::ACTIVE_TIME) += std::mem::take(&mut stats.active);
        *whole.at(database::IDLE_TIME) += std::mem::take(&mut stats.idle);
        stats.reported = Some(now);
    }
    if stats.pending.is_empty() {
        return;
    }
    let (emptied, counted) = stats.pending.take(now);
    for key in emptied {
        let places = [relation::LIVE, relation::DEAD, relation::SINCE_VACUUM];
        tell(s, StatAsk::Zero(key, places.map(|p| p as u8).to_vec()));
    }
    activity::note(s, |a| a.counted = counted);
}

/// A table was vacuumed or analyzed: `pgstat_report_vacuum` and `pgstat_report_analyze`.
fn maintained(s: &mut Session, table: Oid, work: Work) {
    if !counts(s) {
        return;
    }
    let (now, since, key) = (s.env().now(), s.env().statement_start(), relation_key(s, table));
    let rows = s
        .relation(table)
        .ok()
        .and_then(|rel| rel.row.get(teseladb_rel_core::ids::pg_class::RELTUPLES)?.as_f32().ok());
    let mut live = rows.filter(|n| *n >= 0.0).map(|n| n as i64);
    // The versions of the rows that nobody sees are taken away by the ranges: a table that was looked at has none.
    let mut places = vec![relation::DEAD];
    let (last, count, time) = match work {
        Work::Vacuum => {
            places.push(relation::SINCE_VACUUM);
            (relation::LAST_VACUUM, relation::VACUUMS, relation::VACUUM_TIME)
        }
        Work::Analyze { auto } => {
            places.push(relation::CHANGED);
            let (uncounted, _) = of(s).pending.uncounted(key.database, table);
            live = live.map(|n| (n - uncounted).max(0));
            if auto {
                (relation::LAST_AUTO_ANALYZE, relation::AUTO_ANALYZES, relation::AUTO_ANALYZE_TIME)
            } else {
                (relation::LAST_ANALYZE, relation::ANALYZES, relation::ANALYZE_TIME)
            }
        }
    };
    let mut counters = Counters::default();
    if let Some(live) = live {
        places.push(relation::LIVE);
        *counters.at(relation::LIVE) = live;
    }
    *counters.at(last) = now;
    *counters.at(count) = 1;
    *counters.at(time) = (now - since).max(0) / 1000;
    tell(s, StatAsk::Zero(key, places.into_iter().map(|p| p as u8).collect()));
    activity::note(s, |a| a.counted = vec![(key, counters)]);
}

fn ask(s: &mut Session, ask: StatAsk) -> SqlResult<BTreeMap<Key, Counters>> {
    let answers = peers(s)?.ask(&Ask::Stats(ask))?;
    let mut counted = Vec::with_capacity(answers.len());
    for answer in answers {
        match answer {
            Answer::Stats(of_it) => counted.push(of_it),
            other => return Err(SqlError::internal(format!("unexpected answer {other:?}"))),
        }
    }
    Ok(together(counted))
}

fn ask_one(s: &mut Session, key: Key) -> SqlResult<Option<Counters>> {
    Ok(ask(s, StatAsk::Read(key.kind, key.database, Some(key.object)))?.remove(&key))
}

/// Reads all of a kind, in a database or in all of them, and keeps it for the transaction.
fn read_whole(s: &mut Session, kind: Kind, database: Option<Oid>) -> SqlResult<()> {
    let what = match database {
        Some(database) => StatAsk::Read(kind, database, None),
        None => StatAsk::ReadAll(kind),
    };
    let all = ask(s, what)?;
    let read = &mut of(s).read;
    for (key, counters) in all {
        // What was read before in the transaction does not change.
        read.objects.entry(key).or_insert(Some(counters));
    }
    read.extents.insert((kind, database), Extent::Whole);
    Ok(())
}

/// How long what is read lasts (`stats_fetch_consistency`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Consistency {
    /// It is read each time.
    None,
    /// Each object is read once in the transaction.
    Cache,
    /// Everything is read once in the transaction.
    Snapshot,
}

fn consistency(s: &Session) -> Consistency {
    match s.guc.get("stats_fetch_consistency") {
        Some("none") => Consistency::None,
        Some("snapshot") => Consistency::Snapshot,
        _ => Consistency::Cache,
    }
}

/// How long what is read lasts, after forgetting what was read when it lasted otherwise.
fn lasting(s: &mut Session) -> Consistency {
    let lasts = consistency(s);
    let read = &mut of(s).read;
    if read.lasts.is_some_and(|before| before != lasts) {
        *read = Read::default();
    }
    read.lasts = Some(lasts);
    lasts
}

/// Reads everything a session can see, once in the transaction.
fn snapshot(s: &mut Session) -> SqlResult<()> {
    if of(s).read.at.is_some() {
        return Ok(());
    }
    let (now, own) = (s.env().now(), s.database);
    read_whole(s, Kind::Relation, Some(own))?;
    read_whole(s, Kind::Relation, Some(Oid::INVALID))?;
    read_whole(s, Kind::Function, Some(own))?;
    for (kind, _) in table::KINDS {
        if !matches!(kind, Kind::Relation | Kind::Function) {
            read_whole(s, kind, None)?;
        }
    }
    of(s).read.at = Some(now);
    Ok(())
}

/// When everything was read, if it was.
pub(crate) fn snapshot_time(s: &mut Session) -> Option<i64> {
    lasting(s);
    of(s).read.at
}

/// Forgets what was read, so that it is read again.
pub(crate) fn clear(s: &mut Session) {
    of(s).read = Read::default();
}

/// The counters of an object, those of every node together; `None` if nobody counted anything of it.
pub(crate) fn fetch(s: &mut Session, key: Key) -> SqlResult<Option<Counters>> {
    match lasting(s) {
        Consistency::None => return ask_one(s, key),
        Consistency::Snapshot => snapshot(s)?,
        Consistency::Cache => {}
    }
    let read = &mut of(s).read;
    if let Some(found) = read.objects.get(&key) {
        return Ok(found.clone());
    }
    let own = (key.kind, Some(key.database));
    if [own, (key.kind, None)].iter().any(|w| read.extents.get(w) == Some(&Extent::Whole)) {
        return Ok(None);
    }
    let times = match read.extents.get(&own) {
        Some(Extent::Some(times)) => times + 1,
        _ => 1,
    };
    if times > ONE_BY_ONE {
        read_whole(s, key.kind, Some(key.database))?;
        return Ok(of(s).read.objects.get(&key).cloned().flatten());
    }
    read.extents.insert(own, Extent::Some(times));
    let found = ask_one(s, key)?;
    of(s).read.objects.insert(key, found.clone());
    Ok(found)
}

/// Leaves at 0 the counters of an object: `pgstat_reset`.
pub(crate) fn reset(s: &mut Session, key: Key) -> SqlResult<()> {
    let now = s.env().now();
    ask(s, StatAsk::Reset(key, now))?;
    if matches!(key.kind, Kind::Relation | Kind::Function) {
        ask(s, StatAsk::Moment(database_key(key.database), now))?;
    }
    Ok(())
}

/// Notes when an object was left at 0, for one of which nothing is counted.
fn tell_moment(s: &mut Session, key: Key) -> SqlResult<()> {
    let now = s.env().now();
    ask(s, StatAsk::Moment(key, now)).map(drop)
}

/// Leaves at 0 all of a kind.
pub(crate) fn reset_kind(s: &mut Session, kind: Kind) -> SqlResult<()> {
    let now = s.env().now();
    ask(s, StatAsk::ResetAll(kind, None, now)).map(drop)
}

/// Leaves at 0 all of the database of the session: `pgstat_reset_counters`.
pub(crate) fn reset_database(s: &mut Session) -> SqlResult<()> {
    let (now, database) = (s.env().now(), s.database);
    ask(s, StatAsk::ResetDatabase(database, now)).map(drop)
}

/// The kind of a name.
pub(crate) fn kind_of(name: &str) -> SqlResult<Kind> {
    let named = |(kind, n): &(Kind, &str)| *kind != Kind::Prefetch && n.eq_ignore_ascii_case(name);
    let found = table::KINDS.into_iter().find(named);
    found.map(|(kind, _)| kind).ok_or_else(|| {
        let message = format!("invalid statistics kind: \"{name}\"");
        SqlError::new(states::INVALID_PARAMETER_VALUE, message)
    })
}
