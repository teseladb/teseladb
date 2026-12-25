//! Translated from the functions of utils/adt/pgstatfuncs.c of the reference (see NOTICE) that give a counter or leave some
//! at 0.

use teseladb_rel_core::{Datum, FnCall, Oid, PgFn, Session, SqlError, SqlResult, states};

use super::table::{
    Counters, Key, Kind, backend_key, checkpoint, database, function, relation, reset_place,
};
use super::{
    CACHES, Given, cache_key, clear, database_key, fetch, function_key, gather_scans, kind_of, of,
    relation_key, reset, reset_database, reset_kind, slot_key, snapshot_time, tell_moment,
};
use crate::node::activity;

/// The functions, by `prosrc`.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_stat_get_analyze_count", table::<{ relation::ANALYZES }>),
    ("pg_stat_get_autoanalyze_count", table::<{ relation::AUTO_ANALYZES }>),
    ("pg_stat_get_autovacuum_count", table::<{ relation::AUTO_VACUUMS }>),
    ("pg_stat_get_blocks_fetched", table::<{ relation::FETCHED }>),
    ("pg_stat_get_blocks_hit", table::<{ relation::HIT }>),
    ("pg_stat_get_dead_tuples", table::<{ relation::DEAD }>),
    ("pg_stat_get_ins_since_vacuum", table::<{ relation::SINCE_VACUUM }>),
    ("pg_stat_get_live_tuples", table::<{ relation::LIVE }>),
    ("pg_stat_get_mod_since_analyze", table::<{ relation::CHANGED }>),
    ("pg_stat_get_numscans", table::<{ relation::SCANS }>),
    ("pg_stat_get_tuples_deleted", table::<{ relation::DELETED }>),
    ("pg_stat_get_tuples_fetched", table::<{ relation::FOUND }>),
    ("pg_stat_get_tuples_hot_updated", table::<{ relation::HOT }>),
    ("pg_stat_get_tuples_newpage_updated", table::<{ relation::NEW_PAGE }>),
    ("pg_stat_get_tuples_inserted", table::<{ relation::INSERTED }>),
    ("pg_stat_get_tuples_returned", table::<{ relation::RETURNED }>),
    ("pg_stat_get_tuples_updated", table::<{ relation::UPDATED }>),
    ("pg_stat_get_vacuum_count", table::<{ relation::VACUUMS }>),
    ("pg_stat_get_total_vacuum_time", table_time::<{ relation::VACUUM_TIME }>),
    ("pg_stat_get_total_autovacuum_time", table_time::<{ relation::AUTO_VACUUM_TIME }>),
    ("pg_stat_get_total_analyze_time", table_time::<{ relation::ANALYZE_TIME }>),
    ("pg_stat_get_total_autoanalyze_time", table_time::<{ relation::AUTO_ANALYZE_TIME }>),
    ("pg_stat_get_last_analyze_time", table_moment::<{ relation::LAST_ANALYZE }>),
    ("pg_stat_get_last_autoanalyze_time", table_moment::<{ relation::LAST_AUTO_ANALYZE }>),
    ("pg_stat_get_last_autovacuum_time", table_moment::<{ relation::LAST_AUTO_VACUUM }>),
    ("pg_stat_get_last_vacuum_time", table_moment::<{ relation::LAST_VACUUM }>),
    ("pg_stat_get_lastscan", table_moment::<{ relation::LAST_SCAN }>),
    ("pg_stat_get_stat_reset_time", table_moment::<{ relation::RESET }>),
    ("pg_stat_get_xact_numscans", so_far::<{ relation::SCANS }>),
    ("pg_stat_get_xact_tuples_returned", so_far::<{ relation::RETURNED }>),
    ("pg_stat_get_xact_tuples_fetched", so_far::<{ relation::FOUND }>),
    ("pg_stat_get_xact_tuples_hot_updated", so_far::<{ relation::HOT }>),
    ("pg_stat_get_xact_tuples_newpage_updated", so_far::<{ relation::NEW_PAGE }>),
    ("pg_stat_get_xact_blocks_fetched", so_far::<{ relation::FETCHED }>),
    ("pg_stat_get_xact_blocks_hit", so_far::<{ relation::HIT }>),
    ("pg_stat_get_xact_tuples_inserted", so_far::<{ relation::INSERTED }>),
    ("pg_stat_get_xact_tuples_updated", so_far::<{ relation::UPDATED }>),
    ("pg_stat_get_xact_tuples_deleted", so_far::<{ relation::DELETED }>),
    ("pg_stat_get_db_blocks_fetched", base::<{ database::FETCHED }>),
    ("pg_stat_get_db_blocks_hit", base::<{ database::HIT }>),
    ("pg_stat_get_db_deadlocks", base::<{ database::DEADLOCKS }>),
    ("pg_stat_get_db_sessions", base::<{ database::SESSIONS }>),
    ("pg_stat_get_db_sessions_abandoned", base::<{ database::ABANDONED }>),
    ("pg_stat_get_db_sessions_fatal", base::<{ database::FATAL }>),
    ("pg_stat_get_db_sessions_killed", base::<{ database::KILLED }>),
    ("pg_stat_get_db_parallel_workers_to_launch", base::<{ database::TO_LAUNCH }>),
    ("pg_stat_get_db_parallel_workers_launched", base::<{ database::LAUNCHED }>),
    ("pg_stat_get_db_temp_bytes", base::<{ database::TEMP_BYTES }>),
    ("pg_stat_get_db_temp_files", base::<{ database::TEMP_FILES }>),
    ("pg_stat_get_db_tuples_deleted", base::<{ database::DELETED }>),
    ("pg_stat_get_db_tuples_fetched", base::<{ database::FOUND }>),
    ("pg_stat_get_db_tuples_inserted", base::<{ database::INSERTED }>),
    ("pg_stat_get_db_tuples_returned", base::<{ database::RETURNED }>),
    ("pg_stat_get_db_tuples_updated", base::<{ database::UPDATED }>),
    ("pg_stat_get_db_xact_commit", base::<{ database::COMMITS }>),
    ("pg_stat_get_db_xact_rollback", base::<{ database::ROLLBACKS }>),
    ("pg_stat_get_db_active_time", base_time::<{ database::ACTIVE_TIME }>),
    ("pg_stat_get_db_blk_read_time", base_time::<{ database::READ_TIME }>),
    ("pg_stat_get_db_blk_write_time", base_time::<{ database::WRITE_TIME }>),
    ("pg_stat_get_db_idle_in_transaction_time", base_time::<{ database::IDLE_TIME }>),
    ("pg_stat_get_db_session_time", base_time::<{ database::SESSION_TIME }>),
    ("pg_stat_get_db_stat_reset_time", base_moment),
    ("pg_stat_get_db_conflict_all", none),
    ("pg_stat_get_db_conflict_bufferpin", none),
    ("pg_stat_get_db_conflict_lock", none),
    ("pg_stat_get_db_conflict_logicalslot", none),
    ("pg_stat_get_db_conflict_snapshot", none),
    ("pg_stat_get_db_conflict_startup_deadlock", none),
    ("pg_stat_get_db_conflict_tablespace", none),
    ("pg_stat_get_db_checksum_failures", checksum_failures),
    ("pg_stat_get_db_checksum_last_failure", no_moment),
    ("pg_stat_get_function_calls", calls),
    ("pg_stat_get_function_total_time", function_time::<{ function::TOTAL }>),
    ("pg_stat_get_function_self_time", function_time::<{ function::OWN }>),
    ("pg_stat_get_function_stat_reset_time", function_moment),
    ("pg_stat_get_xact_function_calls", own_calls),
    ("pg_stat_get_xact_function_total_time", own_function_time::<{ function::TOTAL }>),
    ("pg_stat_get_xact_function_self_time", own_function_time::<{ function::OWN }>),
    ("pg_stat_get_checkpointer_num_timed", none),
    ("pg_stat_get_checkpointer_num_requested", checkpoints),
    ("pg_stat_get_checkpointer_num_performed", checkpoints),
    ("pg_stat_get_checkpointer_restartpoints_timed", none),
    ("pg_stat_get_checkpointer_restartpoints_requested", none),
    ("pg_stat_get_checkpointer_restartpoints_performed", none),
    ("pg_stat_get_checkpointer_buffers_written", none),
    ("pg_stat_get_checkpointer_slru_written", none),
    ("pg_stat_get_checkpointer_write_time", no_time),
    ("pg_stat_get_checkpointer_sync_time", no_time),
    ("pg_stat_get_checkpointer_stat_reset_time", |s, _| whole_moment(s, Kind::Checkpointer)),
    ("pg_stat_get_bgwriter_buf_written_clean", none),
    ("pg_stat_get_bgwriter_maxwritten_clean", none),
    ("pg_stat_get_buf_alloc", none),
    ("pg_stat_get_bgwriter_stat_reset_time", |s, _| whole_moment(s, Kind::BgWriter)),
    ("pg_stat_get_snapshot_timestamp", |s, _| Ok(snapshot_time(s).map(Datum::Int8))),
    ("pg_stat_clear_snapshot", clear_snapshot),
    ("pg_stat_force_next_flush", force_next_flush),
    ("pg_stat_reset", reset_all),
    ("pg_stat_reset_shared", reset_shared),
    ("pg_stat_reset_single_table_counters", reset_table),
    ("pg_stat_reset_single_function_counters", reset_function),
    ("pg_stat_reset_backend_stats", reset_backend),
    ("pg_stat_reset_slru", reset_cache),
    ("pg_stat_reset_replication_slot", reset_slot),
    ("pg_stat_reset_subscription_stats", reset_subscription),
    ("pg_stat_have_stats", have),
];

const MS: f64 = 1000.0;

fn void() -> Given {
    Ok(Some(Datum::text("")))
}

/// Nothing is ever counted of it here.
fn none(_: &mut Session, _: &mut FnCall<'_>) -> Given {
    Ok(Some(Datum::Int8(0)))
}

/// All of those that are asked for are done, as nothing is confirmed before it is on disk.
fn checkpoints(s: &mut Session, _: &mut FnCall<'_>) -> Given {
    let counters = fetch(s, Kind::Checkpointer.whole())?;
    Ok(Some(Datum::Int8(count(counters.as_ref(), checkpoint::REQUESTED))))
}

fn no_time(_: &mut Session, _: &mut FnCall<'_>) -> Given {
    Ok(Some(Datum::Float8(0.0)))
}

fn no_moment(_: &mut Session, _: &mut FnCall<'_>) -> Given {
    Ok(None)
}

/// A moment, which is null while there is none.
fn moment(counters: Option<&Counters>, place: usize) -> Option<Datum> {
    counters.map(|c| c.get(place)).filter(|at| *at != 0).map(Datum::Int8)
}

fn count(counters: Option<&Counters>, place: usize) -> i64 {
    counters.map_or(0, |c| c.get(place))
}

fn of_table(s: &mut Session, call: &FnCall<'_>) -> SqlResult<Option<Counters>> {
    let key = relation_key(s, call.arg_oid(0)?);
    fetch(s, key)
}

fn table<const PLACE: usize>(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    Ok(Some(Datum::Int8(count(of_table(s, call)?.as_ref(), PLACE))))
}

/// A time of a table, which is counted in milliseconds.
fn table_time<const PLACE: usize>(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    Ok(Some(Datum::Float8(count(of_table(s, call)?.as_ref(), PLACE) as f64)))
}

fn table_moment<const PLACE: usize>(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    Ok(moment(of_table(s, call)?.as_ref(), PLACE))
}

/// What the session counted and did not tell yet.
fn so_far<const PLACE: usize>(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    gather_scans(s);
    let table = call.arg_oid(0)?;
    let key = relation_key(s, table);
    let counters = of(s).pending.so_far(key.database, table);
    Ok(Some(Datum::Int8(count(counters.as_ref(), PLACE))))
}

fn of_database(s: &mut Session, call: &FnCall<'_>) -> SqlResult<Option<Counters>> {
    fetch(s, database_key(call.arg_oid(0)?))
}

fn base<const PLACE: usize>(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    Ok(Some(Datum::Int8(count(of_database(s, call)?.as_ref(), PLACE))))
}

/// A time of a database, which is counted in microseconds.
fn base_time<const PLACE: usize>(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    Ok(Some(Datum::Float8(count(of_database(s, call)?.as_ref(), PLACE) as f64 / MS)))
}

fn base_moment(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    Ok(moment(of_database(s, call)?.as_ref(), database::RESET))
}

/// A range that fails its check is repaired from another copy and is not counted by database.
fn checksum_failures(s: &mut Session, _: &mut FnCall<'_>) -> Given {
    Ok(s.guc.on("data_checksums", true).then_some(Datum::Int8(0)))
}

fn of_function(s: &mut Session, call: &FnCall<'_>) -> SqlResult<Option<Counters>> {
    let key = function_key(s, call.arg_oid(0)?);
    // One that was called and not told yet is known of already.
    Ok(fetch(s, key)?.or_else(|| of(s).pending.has(&key).then(Counters::default)))
}

fn calls(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    Ok(of_function(s, call)?.map(|c| Datum::Int8(c.get(function::CALLS))))
}

fn function_time<const PLACE: usize>(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    Ok(of_function(s, call)?.map(|c| Datum::Float8(c.get(PLACE) as f64 / MS)))
}

fn function_moment(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    Ok(moment(of_function(s, call)?.as_ref(), function::RESET))
}

fn own_calls(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let key = function_key(s, call.arg_oid(0)?);
    Ok(of(s).pending.of(&key).map(|c| Datum::Int8(c.get(function::CALLS))))
}

fn own_function_time<const PLACE: usize>(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let key = function_key(s, call.arg_oid(0)?);
    Ok(of(s).pending.of(&key).map(|c| Datum::Float8(c.get(PLACE) as f64 / MS)))
}

/// When what there is always one of was left at 0.
fn whole_moment(s: &mut Session, kind: Kind) -> Given {
    let counters = fetch(s, kind.whole())?;
    Ok(Some(Datum::Int8(count(counters.as_ref(), reset_place(kind)))))
}

fn clear_snapshot(s: &mut Session, _: &mut FnCall<'_>) -> Given {
    clear(s);
    void()
}

/// Every session tells what it counted as soon as its transaction ends, so there is nothing to force.
fn force_next_flush(_: &mut Session, _: &mut FnCall<'_>) -> Given {
    void()
}

fn reset_all(s: &mut Session, _: &mut FnCall<'_>) -> Given {
    reset_database(s)?;
    void()
}

fn reset_shared(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let fixed = [
        Kind::Archiver,
        Kind::BgWriter,
        Kind::Checkpointer,
        Kind::Io,
        Kind::Lock,
        Kind::Prefetch,
        Kind::Slru,
        Kind::Wal,
    ];
    let Some(target) = call.arg_opt(0) else {
        for kind in fixed {
            reset_kind(s, kind)?;
        }
        return void();
    };
    let target = target.as_str()?;
    match fixed.into_iter().find(|kind| kind.name() == target) {
        Some(kind) => reset_kind(s, kind)?,
        None => {
            let message = format!("unrecognized reset target: \"{target}\"");
            return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message).hint(
                "Target must be \"archiver\", \"bgwriter\", \"checkpointer\", \"io\", \"lock\", \
                 \"recovery_prefetch\", \"slru\", or \"wal\".",
            ));
        }
    }
    void()
}

fn reset_table(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let key = relation_key(s, call.arg_oid(0)?);
    reset(s, key)?;
    void()
}

fn reset_function(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let key = function_key(s, call.arg_oid(0)?);
    reset(s, key)?;
    void()
}

fn reset_backend(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let backend = call.arg_i32(0)?;
    if activity::one(s, backend)?.is_some() {
        reset(s, backend_key(backend))?;
    }
    void()
}

fn reset_cache(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let Some(name) = call.arg_opt(0) else {
        reset_kind(s, Kind::Slru)?;
        return void();
    };
    let name = name.as_str()?;
    // Any other name is of the last one.
    let at = CACHES.iter().position(|c| *c == name).unwrap_or(CACHES.len() - 1);
    tell_moment(s, cache_key(at))?;
    void()
}

fn reset_slot(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let Some(name) = call.arg_opt(0) else {
        reset_kind(s, Kind::Slot)?;
        return void();
    };
    let name = name.as_str()?;
    let key = slot_key(name);
    if fetch(s, key)?.is_none() {
        let message = format!("replication slot \"{name}\" does not exist");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    }
    reset(s, key)?;
    void()
}

fn reset_subscription(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    if call.arg_opt(0).is_none() {
        reset_kind(s, Kind::Subscription)?;
        return void();
    }
    let subscription = call.arg_oid(0)?;
    if !subscription.is_valid() {
        let message = format!("invalid subscription OID {subscription}");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    }
    let object = u64::from(subscription.0);
    reset(s, Key { kind: Kind::Subscription, database: Oid::INVALID, object })?;
    void()
}

fn have(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let kind = kind_of(call.arg_str(0)?)?;
    let (database, object) = (call.arg_oid(1)?, call.arg_i64(2)?.cast_unsigned());
    let key = Key { kind, database, object };
    gather_scans(s);
    let found = kind.is_fixed() || of(s).pending.has(&key) || fetch(s, key)?.is_some();
    Ok(Some(Datum::Bool(found)))
}
