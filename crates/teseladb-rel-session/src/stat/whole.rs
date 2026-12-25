//! Translated from the functions of utils/adt/pgstatfuncs.c of the reference (see NOTICE) that give what is counted of the
//! whole cluster: the reads and writes, the log, the locks and the caches, with the archive, the replication slots and the
//! subscriptions.

use teseladb_rel_core::ids::pg_type::{INT8OID, NUMERICOID, OIDOID, TEXTOID, TIMESTAMPTZOID};
use teseladb_rel_core::{
    Attribute, Datum, FnCall, Oid, PgFn, Row, Session, SqlResult, TupleDesc, functions,
};
use teseladb_rel_data::composite::row::anonymous;

use super::table::{Counters, Key, Kind, backend_key, reset_place};
use super::{BLOCK, CACHES, Given, cache_key, fetch, io, io_key, lock, lock_key, slot_key, wal};
use crate::node::activity::one;

/// The functions, by `prosrc`.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_stat_get_io", all_io),
    ("pg_stat_get_backend_io", session_io),
    ("pg_stat_get_wal", |s, _| {
        let counters = fetch(s, Kind::Wal.whole())?.unwrap_or_default();
        log(s, &counters, 0).map(Some)
    }),
    ("pg_stat_get_backend_wal", |s, c| {
        let Some(counters) = of_session(s, c.arg_i32(0)?)? else { return Ok(None) };
        log(s, &counters, 2 * io::COUNT).map(Some)
    }),
    ("pg_stat_get_lock", locks),
    ("pg_stat_get_slru", caches),
    ("pg_stat_get_archiver", archiver),
    ("pg_stat_get_recovery_prefetch", prefetch),
    ("pg_stat_get_replication_slot", slot),
    ("pg_stat_get_subscription_stats", subscription),
];

/// What is counted of each kind of session, each kind of object and each way to use them: a 1 for each of the reads, the
/// writes, the writes sent on, the extensions, the hits, the evictions, the reuses and the syncs that can happen.
const IO: &str = include_str!("io.tsv");
/// The kind of session that serves the clients.
const CLIENT: &str = "client backend";
/// The columns of `pg_stat_get_io`.
const IO_COLUMNS: usize = 20;
/// The first column of each operation, whether it has its bytes and whether it has its time, in the order of [`IO`].
const OPERATIONS: [(usize, bool, bool); 8] = [
    (3, true, true),
    (6, true, true),
    (9, false, true),
    (11, true, true),
    (14, false, false),
    (15, false, false),
    (16, false, false),
    (17, false, true),
];

/// The names of the locks (`LockTagTypeNames`).
const LOCKS: [&str; 12] = [
    "relation",
    "extend",
    "frozenid",
    "page",
    "tuple",
    "transactionid",
    "virtualxid",
    "spectoken",
    "object",
    "userlock",
    "advisory",
    "applytransaction",
];

fn at(moment: i64) -> Option<Datum> {
    (moment != 0).then_some(Datum::Int8(moment))
}

fn ms(micros: i64) -> Option<Datum> {
    Some(Datum::Float8(micros as f64 * 0.001))
}

fn numeric(s: &mut Session, n: i64) -> Given {
    s.call(functions::F_NUMERIC_INT8, Oid::INVALID, &[Some(Datum::Int8(n))])
}

/// The counters of a session that is there, whose place is of its number.
fn of_session(s: &mut Session, backend: i32) -> SqlResult<Option<Counters>> {
    if one(s, backend)?.is_none() {
        return Ok(None);
    }
    Ok(Some(fetch(s, backend_key(backend))?.unwrap_or_default()))
}

/// A row of `pg_stat_io`. The counters are those of the blocks of its kind, from a place on.
fn io_row(
    s: &mut Session,
    line: &str,
    counted: Option<(&Counters, usize)>,
    reset: i64,
) -> SqlResult<Row> {
    let mut row = vec![None; IO_COLUMNS];
    let mut parts = line.split('\t');
    for column in &mut row[..3] {
        *column = parts.next().map(Datum::text);
    }
    let get = |place: usize| counted.map_or(0, |(c, from)| c.get(from + place));
    for (kept, (column, has_bytes, has_time)) in parts.next().unwrap_or("").bytes().zip(OPERATIONS)
    {
        if kept != b'1' {
            continue;
        }
        let (n, time) = match column {
            3 => (get(io::READS), get(io::READ_TIME)),
            6 => (get(io::WRITES), get(io::WRITE_TIME)),
            14 => (get(io::HITS), 0),
            _ => (0, 0),
        };
        row[column] = Some(Datum::Int8(n));
        if has_bytes {
            row[column + 1] = numeric(s, n * BLOCK)?;
        }
        if has_time {
            row[column + 1 + usize::from(has_bytes)] = ms(time);
        }
    }
    row[IO_COLUMNS - 1] = at(reset);
    Ok(Row(row))
}

/// The blocks that a line of [`IO`] is of, 0 those of the tables and 1 those of the temporary ones, when they are counted.
fn blocks_of(line: &str) -> Option<u64> {
    let kinds = [("\trelation\tnormal\t", 0), ("\ttemp relation\tnormal\t", 1)];
    let line = line.strip_prefix(CLIENT)?;
    kinds.into_iter().find(|(kind, _)| line.starts_with(kind)).map(|(_, blocks)| blocks)
}

fn all_io(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let reset = fetch(s, Kind::Io.whole())?.map_or(0, |c| c.get(reset_place(Kind::Io)));
    let mut rows = Vec::new();
    for line in IO.lines() {
        let counted = match blocks_of(line) {
            Some(blocks) => fetch(s, io_key(blocks))?,
            None => None,
        };
        rows.push(io_row(s, line, counted.as_ref().map(|c| (c, 0)), reset)?);
    }
    call.state.set.rows = Some(rows);
    Ok(None)
}

fn session_io(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let mut rows = Vec::new();
    if let Some(counters) = of_session(s, call.arg_i32(0)?)? {
        let reset = counters.get(reset_place(Kind::Backend));
        for line in IO.lines().filter(|l| l.split('\t').next() == Some(CLIENT)) {
            let counted = blocks_of(line).map(|blocks| (&counters, io::COUNT * blocks as usize));
            rows.push(io_row(s, line, counted, reset)?);
        }
    }
    call.state.set.rows = Some(rows);
    Ok(None)
}

fn desc(columns: &[(&str, Oid)]) -> TupleDesc {
    let column = |(name, of): &(&str, Oid)| Attribute::new(*name, *of, -1, Oid::INVALID);
    TupleDesc::new(columns.iter().map(column).collect())
}

/// What is counted of the log, from a place on.
fn log(s: &mut Session, counters: &Counters, from: usize) -> SqlResult<Datum> {
    let desc = desc(&[
        ("wal_records", INT8OID),
        ("wal_fpi", INT8OID),
        ("wal_bytes", NUMERICOID),
        ("wal_fpi_bytes", NUMERICOID),
        ("wal_buffers_full", INT8OID),
        ("stats_reset", TIMESTAMPTZOID),
    ]);
    let get = |place| Some(Datum::Int8(counters.get(from + place)));
    let images = counters.get(from + wal::IMAGES) * BLOCK;
    let row = vec![
        get(wal::RECORDS),
        get(wal::IMAGES),
        numeric(s, counters.get(from + wal::BYTES))?,
        numeric(s, images)?,
        get(wal::FULL),
        at(counters.get(0)),
    ];
    anonymous(s, &desc, Row(row))
}

fn locks(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let reset = fetch(s, Kind::Lock.whole())?.map_or(0, |c| c.get(0));
    let mut rows = Vec::new();
    for (kind, name) in LOCKS.into_iter().enumerate() {
        let counters = fetch(s, lock_key(kind as u64))?.unwrap_or_default();
        rows.push(Row(vec![
            Some(Datum::text(name)),
            Some(Datum::Int8(counters.get(lock::WAITS))),
            ms(counters.get(lock::TIME)),
            // The weak locks of a node have no limit.
            Some(Datum::Int8(0)),
            Some(Datum::Int8(reset)),
        ]));
    }
    call.state.set.rows = Some(rows);
    Ok(None)
}

/// The state of the transactions is in the ranges and not in caches of its own, so nothing is counted of them.
fn caches(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let all = fetch(s, Kind::Slru.whole())?.map_or(0, |c| c.get(0));
    let mut rows = Vec::new();
    for (place, name) in CACHES.into_iter().enumerate() {
        let reset = fetch(s, cache_key(place))?.map_or(0, |c| c.get(0)).max(all);
        let mut row = vec![Some(Datum::Int8(0)); 9];
        row[0] = Some(Datum::text(name));
        row[8] = Some(Datum::Int8(reset));
        rows.push(Row(row));
    }
    call.state.set.rows = Some(rows);
    Ok(None)
}

/// The log is not archived in files: what is copied away are the ranges.
fn archiver(s: &mut Session, _: &mut FnCall<'_>) -> Given {
    let desc = desc(&[
        ("archived_count", INT8OID),
        ("last_archived_wal", TEXTOID),
        ("last_archived_time", TIMESTAMPTZOID),
        ("failed_count", INT8OID),
        ("last_failed_wal", TEXTOID),
        ("last_failed_time", TIMESTAMPTZOID),
        ("stats_reset", TIMESTAMPTZOID),
    ]);
    let reset = fetch(s, Kind::Archiver.whole())?.map_or(0, |c| c.get(0));
    let none = || Some(Datum::Int8(0));
    let row = vec![none(), None, None, none(), None, None, at(reset)];
    anonymous(s, &desc, Row(row)).map(Some)
}

/// A node does not read its log ahead.
fn prefetch(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    const COUNTS: usize = 6;
    const DISTANCES: usize = 3;
    let mut row = vec![at(fetch(s, Kind::Prefetch.whole())?.map_or(0, |c| c.get(0)))];
    row.extend([const { Some(Datum::Int8(0)) }; COUNTS]);
    row.extend([const { Some(Datum::Int4(0)) }; DISTANCES]);
    call.state.set.rows = Some(vec![Row(row)]);
    Ok(None)
}

/// Some counters from the place 1 on, between the first column and the moment of the reset.
fn counted_row(first: Datum, counters: &Counters, count: usize, moments: &[usize]) -> Row {
    let mut row = vec![Some(first)];
    row.extend((1..=count).map(|place| Some(Datum::Int8(counters.get(place)))));
    row.extend(moments.iter().map(|place| at(counters.get(*place))));
    Row(row)
}

fn slot(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let name = call.arg_str(0)?;
    let desc = desc(&[
        ("slot_name", TEXTOID),
        ("spill_txns", INT8OID),
        ("spill_count", INT8OID),
        ("spill_bytes", INT8OID),
        ("stream_txns", INT8OID),
        ("stream_count", INT8OID),
        ("stream_bytes", INT8OID),
        ("mem_exceeded_count", INT8OID),
        ("total_txns", INT8OID),
        ("total_bytes", INT8OID),
        ("slotsync_skip_count", INT8OID),
        ("slotsync_last_skip", TIMESTAMPTZOID),
        ("stats_reset", TIMESTAMPTZOID),
    ]);
    let counters = fetch(s, slot_key(name))?.unwrap_or_default();
    let row = counted_row(Datum::text(name), &counters, 10, &[11, 0]);
    anonymous(s, &desc, row).map(Some)
}

fn subscription(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let subscription = call.arg_oid(0)?;
    let desc = desc(&[
        ("subid", OIDOID),
        ("apply_error_count", INT8OID),
        ("sync_seq_error_count", INT8OID),
        ("sync_table_error_count", INT8OID),
        ("confl_insert_exists", INT8OID),
        ("confl_update_origin_differs", INT8OID),
        ("confl_update_exists", INT8OID),
        ("confl_update_deleted", INT8OID),
        ("confl_update_missing", INT8OID),
        ("confl_delete_origin_differs", INT8OID),
        ("confl_delete_missing", INT8OID),
        ("confl_multiple_unique_conflicts", INT8OID),
        ("stats_reset", TIMESTAMPTZOID),
    ]);
    let object = u64::from(subscription.0);
    let key = Key { kind: Kind::Subscription, database: Oid::INVALID, object };
    let counters = fetch(s, key)?.unwrap_or_default();
    let row = counted_row(Datum::Oid(subscription), &counters, 11, &[0]);
    anonymous(s, &desc, row).map(Some)
}
