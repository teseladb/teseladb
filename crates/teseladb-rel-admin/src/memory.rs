//! Translated from backup/walsummaryfuncs.c, storage/ipc/shmem.c, utils/adt/mcxtfuncs.c, access/transam/xlogprefetcher.c,
//! storage/aio/aio_funcs.c, storage/ipc/dsm_registry.c and jit/jit.c of the reference (see NOTICE). A node has no summaries
//! of its log, no memory shared between processes, no contexts of memory and no compiled expressions, so they answer as a
//! server of the reference where those are not in use.

use teseladb_names::rel::PRODUCT;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::{Datum, FnCall, PgFn, Row, Session, SqlError, states};

use crate::node::{Lsn, lsn, node};
use crate::{Value, record, rows};

pub(crate) const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_available_wal_summaries", nothing),
    ("pg_wal_summary_contents", summary),
    ("pg_get_wal_summarizer_state", |s, call| {
        record(s, call, vec![Some(Datum::Int8(0)), Some(lsn(0)), Some(lsn(0)), None])
    }),
    ("pg_get_shmem_allocations", nothing),
    ("pg_get_shmem_allocations_numa", |_, _| {
        let text = "libnuma initialization failed or NUMA is not supported on this platform";
        Err(SqlError::internal(text))
    }),
    ("pg_numa_available", |_, _| Ok(Some(false.into()))),
    ("pg_get_backend_memory_contexts", nothing),
    ("pg_log_backend_memory_contexts", log_memory),
    ("pg_stat_get_recovery_prefetch", prefetch),
    ("pg_get_aios", nothing),
    ("pg_get_dsm_registry_allocations", nothing),
    ("pg_jit_available", |_, _| Ok(Some(false.into()))),
];

fn nothing(_: &mut Session, call: &mut FnCall<'_>) -> Value {
    rows(call, Vec::new())
}

fn summary(_: &mut Session, call: &mut FnCall<'_>) -> Value {
    let timeline = call.arg_i64(0)?;
    if timeline < 1 || timeline > i64::from(i32::MAX) {
        let text = format!("invalid timeline {timeline}");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text));
    }
    let halves = |at: Lsn| format!("{:08X}{:08X}", at >> 32, at as u32);
    let (from, to) = (halves(call.arg_i64(1)? as Lsn), halves(call.arg_i64(2)? as Lsn));
    let file = format!("pg_wal/summaries/{timeline:08X}{from}{to}.summary");
    let text = format!("could not open file \"{file}\": No such file or directory");
    Err(SqlError::new(states::UNDEFINED_FILE, text))
}

fn log_memory(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let pid = call.arg_i32(0)?;
    let done = node(s)?.log_memory(s, pid)?;
    if !done {
        let text = format!("PID {pid} is not a {PRODUCT} server process");
        s.notice(SqlError::message(Severity::Warning, states::WARNING, text));
    }
    Ok(Some(done.into()))
}

/// A node does not read its log ahead.
fn prefetch(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    const COUNTS: usize = 6;
    const DISTANCES: usize = 3;
    let mut values = vec![Some(Datum::Int8(node(s)?.started()))];
    values.extend([const { Some(Datum::Int8(0)) }; COUNTS]);
    values.extend([const { Some(Datum::Int4(0)) }; DISTANCES]);
    rows(call, vec![Row(values)])
}

#[cfg(test)]
mod tests;
