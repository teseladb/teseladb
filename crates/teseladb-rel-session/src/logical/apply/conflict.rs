//! Translated from replication/logical/conflict.c of the reference (see NOTICE): what is said of a change of the publisher that
//! meets something that was changed here.

use teseladb_rel_catalog::forms::{Form, PgReplicationOrigin};
use teseladb_rel_catalog::lsyscache::{get_namespace_name, get_rel_name};
use teseladb_rel_catalog::relcache::key_indexes;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::services::StoredRow;
use teseladb_rel_core::{
    CacheId, Datum, Oid, Relation, Row, Session, Severity, SqlError, SqlResult, SqlState, states,
};
use teseladb_rel_exec::{Conflicting, key_text, row_text};
use teseladb_rel_nodes::Bitmapset;

use super::relation::identity_or_primary;
use crate::logical::changes::timestamp;
use crate::stat;
use crate::txn::Beats;

/// What was found: `ConflictType`, in the order in which they are counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Conflict {
    InsertExists,
    UpdateOriginDiffers,
    UpdateExists,
    UpdateMissing,
    DeleteOriginDiffers,
    DeleteMissing,
    MultipleUnique,
}

use Conflict::{
    DeleteMissing, DeleteOriginDiffers, InsertExists, MultipleUnique, UpdateExists, UpdateMissing,
    UpdateOriginDiffers,
};

impl Conflict {
    fn name(self) -> &'static str {
        match self {
            InsertExists => "insert_exists",
            UpdateOriginDiffers => "update_origin_differs",
            UpdateExists => "update_exists",
            UpdateMissing => "update_missing",
            DeleteOriginDiffers => "delete_origin_differs",
            DeleteMissing => "delete_missing",
            MultipleUnique => "multiple_unique_conflicts",
        }
    }

    /// Its place among what is counted of a subscription.
    fn counter(self) -> usize {
        match self {
            InsertExists => 4,
            UpdateOriginDiffers => 5,
            UpdateExists => 6,
            UpdateMissing => 8,
            DeleteOriginDiffers => 9,
            DeleteMissing => 10,
            MultipleUnique => 11,
        }
    }

    fn code(self) -> SqlState {
        match self {
            InsertExists | UpdateExists | MultipleUnique => states::UNIQUE_VIOLATION,
            _ => states::T_R_SERIALIZATION_FAILURE,
        }
    }
}

/// When a row was written and by which origin, 0 for none: `GetTupleTransactionInfo`. It is only known while
/// `track_commit_timestamp` is on.
pub(super) fn stamp(s: &mut Session, row: &StoredRow) -> SqlResult<Option<(i64, u16)>> {
    if !s.guc.on("track_commit_timestamp", false) {
        return Ok(None);
    }
    let txns = s.slot::<Beats>().0.clone();
    let txns = txns.ok_or_else(|| SqlError::internal("the session has no transactions"))?;
    let found = txns.client(s)?.borrow_mut().stamp_of(row.xmin)?;
    Ok(found.map(|(at, origin)| (timestamp(at), origin)))
}

/// The rows that a change meets.
#[derive(Clone, Copy, Default)]
pub(super) struct Rows<'a> {
    /// What the row to change was looked for with.
    pub search: Option<&'a Row>,
    /// What comes.
    pub remote: Option<&'a Row>,
    /// The columns that it changes.
    pub changed: &'a [i16],
}

struct Texts {
    remote: Option<String>,
    search: Option<String>,
}

/// Some descriptions together. Those that the user may not read are left out.
fn together(all: &[Option<String>]) -> String {
    all.iter().flatten().map(String::as_str).collect::<Vec<_>>().join(", ")
}

/// The name of the origin with a number, if it is still there.
fn origin_name(s: &mut Session, origin: u16) -> SqlResult<Option<String>> {
    let row = s.lookup(CacheId::Replorigident, &[Oid(origin.into()).into()])?;
    Ok(row.map(|row| PgReplicationOrigin::of(&row)).transpose()?.map(|o| o.roname))
}

fn shown_time(s: &mut Session, at: i64) -> SqlResult<String> {
    let output = s.type_info(pg_type::TIMESTAMPTZOID)?.io[1];
    let text = s.call(output, Oid::INVALID, &[Some(Datum::Int8(at))])?;
    text.map_or_else(|| Ok(String::new()), |text| text.as_str().map(str::to_owned))
}

fn local_text(s: &mut Session, rel: &Relation, row: &Row) -> SqlResult<Option<String>> {
    Ok(row_text(s, rel, row, &Bitmapset::default())?.map(|text| format!("local row {text}")))
}

fn texts(s: &mut Session, rel: &Relation, rows: Rows<'_>) -> SqlResult<Texts> {
    let mut remote = None;
    if let Some(row) = rows.remote {
        /// The sets of columns count from the lowest system column.
        const FIRST_COLUMN: i16 = 7;
        let changed = rows.changed.iter().map(|c| (c + FIRST_COLUMN) as usize).collect();
        remote = row_text(s, rel, row, &changed)?.map(|text| format!("remote row {text}"));
    }
    let mut search = None;
    if let Some(row) = rows.search {
        let keys = key_indexes(s, rel)?;
        search = match identity_or_primary(s, keys)? {
            Some(index) => {
                let index = s.relation(index)?;
                key_text(s, rel, &index, row)?.map(|text| format!("replica identity {text}"))
            }
            None => row_text(s, rel, row, &Bitmapset::default())?
                .map(|text| format!("replica identity full {text}")),
        };
    }
    Ok(Texts { remote, search })
}

/// The end of a sentence: with something more or without.
fn ended(text: &str, rows: &str) -> String {
    if rows.is_empty() { format!("{text}.") } else { format!("{text}: {rows}.") }
}

/// Who wrote a row that is in the way.
fn writer(
    s: &mut Session,
    row: &StoredRow,
    different: &str,
) -> SqlResult<(Option<String>, String)> {
    let xid = row.xmin as u32;
    let Some((at, origin)) = stamp(s, row)? else {
        return Ok((None, format!("in transaction {xid}")));
    };
    let by = match origin {
        0 => "locally".to_owned(),
        _ => match origin_name(s, origin)? {
            Some(name) => format!("by {different}origin \"{name}\""),
            None => "by a non-existent origin".to_owned(),
        },
    };
    Ok((Some(by), format!("in transaction {xid} at {}", shown_time(s, at)?)))
}

/// The detail of some rows with a key that comes.
fn repeated(
    s: &mut Session,
    rel: &Relation,
    texts: Texts,
    found: &[Conflicting],
) -> SqlResult<String> {
    let mut out = ended("Could not apply remote change", &together(&[texts.remote, texts.search]));
    for Conflicting { index, row } in found {
        let relation = s.relation(*index)?;
        let key = key_text(s, rel, &relation, &row.row)?.map(|text| format!("key {text}"));
        let rows = together(&[key, local_text(s, rel, &row.row)?]);
        let name = get_rel_name(s, *index)?.unwrap_or_default();
        let (by, when) = writer(s, row, "")?;
        let modified = by.map_or(when.clone(), |by| format!("{by} {when}"));
        let text = format!("Key already exists in unique index \"{name}\", modified {modified}");
        out = format!("{out}\n{}", ended(&text, &rows));
    }
    Ok(out)
}

fn detail(
    s: &mut Session,
    of: Conflict,
    rel: &Relation,
    rows: Rows<'_>,
    found: &[Conflicting],
) -> SqlResult<String> {
    let texts = texts(s, rel, rows)?;
    let differs = |s: &mut Session, doing: &str, texts: Texts| {
        let Some(Conflicting { row, .. }) = found.first() else {
            return Err(SqlError::internal("a conflict without its row"));
        };
        let rows = together(&[local_text(s, rel, &row.row)?, texts.remote, texts.search]);
        let (by, when) = writer(s, row, "a different ")?;
        let by = by.unwrap_or_else(|| "locally".to_owned());
        Ok(ended(&format!("{doing} the row that was modified {by} {when}"), &rows))
    };
    match of {
        InsertExists | UpdateExists | MultipleUnique => repeated(s, rel, texts, found),
        UpdateOriginDiffers => differs(s, "Updating", texts),
        DeleteOriginDiffers => differs(s, "Deleting", texts),
        UpdateMissing => {
            let rows = together(&[texts.remote, texts.search]);
            Ok(ended("Could not find the row to be updated", &rows))
        }
        DeleteMissing => {
            Ok(ended("Could not find the row to be deleted", &together(&[texts.search])))
        }
    }
}

/// Counts a conflict of a subscription and gives what is said of it: `ReportApplyConflict`.
pub(super) fn report(
    s: &mut Session,
    subscription: Oid,
    (level, of): (Severity, Conflict),
    rel: &Relation,
    rows: Rows<'_>,
    found: &[Conflicting],
) -> SqlResult<SqlError> {
    let detail = detail(s, of, rel, rows, found)?;
    let key = crate::logical::subscription::counted(subscription);
    *stat::of(s).pending.other(key).at(of.counter()) += 1;
    let schema = get_namespace_name(s, rel.namespace)?.unwrap_or_default();
    let text =
        format!("conflict detected on relation \"{schema}.{}\": conflict={}", rel.name, of.name());
    Ok(SqlError::message(level, of.code(), text).detail(detail))
}
