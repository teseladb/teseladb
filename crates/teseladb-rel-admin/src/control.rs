//! Translated from utils/misc/pg_controldata.c of the reference (see NOTICE): what a node knows of itself.

use teseladb_names::rel::TABLESPACE_VERSION_DIRECTORY;
use teseladb_rel_core::{Datum, FnCall, Oid, PgFn, Session};

use crate::log::file_name;
use crate::node::{Log, Lsn, lsn, node};
use crate::{Value, record};

/// The version of the file that the reference keeps this in.
const VERSION: i32 = 1905;

pub(crate) const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_control_system", system),
    ("pg_control_checkpoint", checkpoint),
    ("pg_control_recovery", recovery),
    ("pg_control_init", init),
];

/// What a node knows of itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Control {
    /// The number of the cluster, that no other has.
    pub system: i64,
    /// When this was last written.
    pub modified: i64,
    /// From where it would start again.
    pub checkpoint: Checkpoint,
    /// Up to where it has to read before it answers, when it follows another or comes from a backup.
    pub end_of_recovery: Lsn,
    /// Its history.
    pub end_of_recovery_timeline: u32,
    /// Where the backup it comes from began, 0 for none.
    pub backup_start: Lsn,
    /// Where it ended, 0 for unknown.
    pub backup_end: Lsn,
    /// Whether it has to read up to its end.
    pub backup_end_required: bool,
}

/// From where a node would start again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Checkpoint {
    /// Where it is said.
    pub at: Lsn,
    /// From where the log is read.
    pub redo: Lsn,
    /// Its history.
    pub timeline: u32,
    /// The history before it.
    pub previous_timeline: u32,
    /// Whether the log has whole pages.
    pub full_page_writes: bool,
    /// Whether the log has what a logical slot needs.
    pub logical_decoding: bool,
    /// The next transaction, with its epoch in the high half.
    pub next_xid: u64,
    /// The next number of an object.
    pub next_oid: Oid,
    /// The next group of transactions that hold a row.
    pub next_multi: u32,
    /// The next place of their members.
    pub next_multi_offset: i64,
    /// The oldest transaction there can be in a row.
    pub oldest_xid: u32,
    /// The database with it.
    pub oldest_xid_database: Oid,
    /// The oldest one that ran.
    pub oldest_active_xid: u32,
    /// The oldest group there can be in a row.
    pub oldest_multi: u32,
    /// The database with it.
    pub oldest_multi_database: Oid,
    /// The oldest transaction whose time is known, 0 for none.
    pub oldest_commit_time_xid: u32,
    /// The newest one.
    pub newest_commit_time_xid: u32,
    /// When it was.
    pub time: i64,
}

fn system(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let of = node(s)?.control(s)?;
    let catalogs = TABLESPACE_VERSION_DIRECTORY.rsplit('_').next();
    let catalogs = catalogs.and_then(|v| v.parse().ok()).map(Datum::Int4);
    let values = vec![
        Some(Datum::Int4(VERSION)),
        catalogs,
        Some(Datum::Int8(of.system)),
        Some(Datum::Int8(of.modified)),
    ];
    record(s, call, values)
}

fn checkpoint(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let node = node(s)?;
    let of = node.control(s)?.checkpoint;
    let file = file_name(&Log { timeline: of.timeline, ..node.log() }, of.redo);
    let xid = |of: u32| Some(Datum::Oid(Oid(of)));
    let values = vec![
        Some(lsn(of.at)),
        Some(lsn(of.redo)),
        Some(file.into()),
        Some(Datum::Int4(of.timeline as i32)),
        Some(Datum::Int4(of.previous_timeline as i32)),
        Some(of.full_page_writes.into()),
        Some(of.logical_decoding.into()),
        Some(format!("{}:{}", of.next_xid >> 32, of.next_xid as u32).into()),
        Some(of.next_oid.into()),
        xid(of.next_multi),
        Some(Datum::Int8(of.next_multi_offset)),
        xid(of.oldest_xid),
        Some(of.oldest_xid_database.into()),
        xid(of.oldest_active_xid),
        xid(of.oldest_multi),
        Some(of.oldest_multi_database.into()),
        xid(of.oldest_commit_time_xid),
        xid(of.newest_commit_time_xid),
        Some(Datum::Int8(of.time)),
    ];
    record(s, call, values)
}

fn recovery(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let of = node(s)?.control(s)?;
    let values = vec![
        Some(lsn(of.end_of_recovery)),
        Some(Datum::Int4(of.end_of_recovery_timeline as i32)),
        Some(lsn(of.backup_start)),
        Some(lsn(of.backup_end)),
        Some(of.backup_end_required.into()),
    ];
    record(s, call, values)
}

/// The sizes the reference is built with. Only the one of the files of the log is of the node.
fn init(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    const ALIGNMENT: i32 = 8;
    const BLOCK: i32 = 8192;
    const BLOCKS_BY_FILE: i32 = 131_072;
    const NAME: i32 = 64;
    const INDEX_COLUMNS: i32 = 32;
    const TOAST_CHUNK: i32 = 1996;
    const LARGE_OBJECT_CHUNK: i32 = 2048;
    const CHECKSUMS: i32 = 1;
    let segment = node(s)?.log().segment as i32;
    let number = |of: i32| Some(Datum::Int4(of));
    let values = vec![
        number(ALIGNMENT),
        number(BLOCK),
        number(BLOCKS_BY_FILE),
        number(BLOCK),
        number(segment),
        number(NAME),
        number(INDEX_COLUMNS),
        number(TOAST_CHUNK),
        number(LARGE_OBJECT_CHUNK),
        Some(true.into()),
        number(CHECKSUMS),
        Some(true.into()),
    ];
    record(s, call, values)
}

#[cfg(test)]
mod tests;
