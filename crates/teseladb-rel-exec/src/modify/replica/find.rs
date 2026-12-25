//! The rows of a table that a change of another server is about, and those in its way. Translated from
//! `RelationFindReplTupleByIndex`, `RelationFindReplTupleSeq` and `CheckAndReportConflict` of executor/execReplication.c of
//! the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::lsyscache::{
    get_opclass_family, get_opclass_input_type, get_opcode, get_opfamily_member,
    index_am_translate_compare_type,
};
use teseladb_rel_catalog::relcache::{exclusion_info, index_predicate};
use teseladb_rel_core::ids::{pg_am, pg_index, pg_type};
use teseladb_rel_core::relation::IndexInfo;
use teseladb_rel_core::services::{
    Direction, RowId, RowLock, ScanKey, ScanSpec, StoredRow, WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::{
    Datum, Oid, Relation, Row, Session, Severity, SqlError, SqlResult, states,
};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{CompareType, Node};

use crate::lookup::{Site, type_ops};
use crate::modify::target::index_expressions;
use crate::typing::type_name;

/// A row of the table with the key of a new one in an index.
#[derive(Clone, Debug)]
pub struct Conflicting {
    /// The index.
    pub index: Oid,
    /// The row, locked. Its `xmin` says which transaction wrote it.
    pub row: StoredRow,
}

fn index_info(index: &Relation) -> SqlResult<Rc<IndexInfo>> {
    let missing = || SqlError::internal(format!("relation \"{}\" is not an index", index.name));
    index.index.clone().ok_or_else(missing)
}

/// How a column of an index is compared.
#[derive(Clone, Copy)]
struct Comparing {
    strategy: i16,
    function: Oid,
    /// The type it takes.
    of: Oid,
}

fn equality(s: &mut Session, info: &IndexInfo, at: usize) -> SqlResult<Comparing> {
    let class = info.classes[at];
    let (of, family) = (get_opclass_input_type(s, class)?, get_opclass_family(s, class)?);
    let strategy = index_am_translate_compare_type(s, CompareType::CompareEq, info.method, family)?;
    let operator = get_opfamily_member(s, family, of, of, strategy)?;
    if !operator.is_valid() {
        let message = format!("missing operator {strategy}({of},{of}) in opfamily {family}");
        return Err(SqlError::internal(message));
    }
    Ok(Comparing { strategy, function: get_opcode(s, operator)?, of })
}

fn condition(info: &IndexInfo, at: usize, by: Comparing, value: Option<Datum>) -> ScanKey {
    ScanKey {
        column: at as i16 + 1,
        strategy: if value.is_some() { by.strategy as u16 } else { 0 },
        subtype: by.of,
        collation: info.collations[at],
        function: by.function,
        argument: value,
        any_of: false,
    }
}

/// Whether an index gives only the rows that meet its conditions.
fn is_exact(info: &IndexInfo) -> bool {
    info.method == pg_am::BTREE_AM_OID
}

/// Runs with a snapshot of what is committed at this moment.
fn latest<T>(s: &mut Session, f: impl FnOnce(&mut Session) -> SqlResult<T>) -> SqlResult<T> {
    let txn = s.txn();
    let snapshot = txn.catalog_snapshot(s)?;
    txn.push_snapshot(s, snapshot);
    let done = f(s);
    txn.pop_snapshot(s);
    done
}

/// Locks a row that was just read. `false` when another transaction changed it in between and it has to be looked for again
/// (`should_refetch_tuple`).
fn is_locked(s: &mut Session, rel: &Rc<Relation>, id: &RowId, lock: RowLock) -> SqlResult<bool> {
    let outcome = latest(s, |s| s.store().lock(s, rel, id, lock, WaitPolicy::Block))?;
    let unexpected = |status: i32| {
        Err(SqlError::internal(format!("unexpected table_tuple_lock status: {status}")))
    };
    let what = match outcome {
        WriteOutcome::Done(_) => return Ok(true),
        WriteOutcome::Updated(_) => "concurrent update",
        WriteOutcome::Deleted => "concurrent delete",
        WriteOutcome::MovedAway => {
            "tuple to be locked was already moved to another partition due to concurrent update"
        }
        WriteOutcome::SelfModified => return unexpected(2),
        WriteOutcome::WouldBlock => return unexpected(6),
        WriteOutcome::Duplicate { .. } => {
            return Err(SqlError::internal("a lock found a repeated key"));
        }
    };
    let message = format!("{what}, retrying");
    let mut notice = SqlError::new(states::T_R_SERIALIZATION_FAILURE, message);
    notice.severity = Severity::Log;
    s.notice(notice);
    Ok(false)
}

/// The first row of a scan that is the one looked for, locked.
fn find(
    s: &mut Session,
    rel: &Rc<Relation>,
    spec: &ScanSpec,
    lock: RowLock,
    mut is_it: impl FnMut(&mut Session, &StoredRow) -> SqlResult<bool>,
) -> SqlResult<Option<StoredRow>> {
    loop {
        s.check()?;
        let found = latest(s, |s| {
            let mut scan = s.store().scan(s, rel, spec.clone())?;
            while let Some(row) = scan.next(s, Direction::Forward)? {
                if is_it(s, &row)? {
                    return Ok(Some(row));
                }
            }
            Ok(None)
        })?;
        let Some(row) = found else { return Ok(None) };
        if is_locked(s, rel, &row.id, lock)? {
            return Ok(Some(row));
        }
    }
}

/// Whether two values are equal, or none of them is there.
fn agree(s: &mut Session, site: &mut Site, a: Option<Datum>, b: Option<Datum>) -> SqlResult<bool> {
    match (&a, &b) {
        (None, None) => Ok(true),
        (Some(_), Some(_)) => site.test(s, &[a, b]),
        _ => Ok(false),
    }
}

/// Compares whole rows (`tuples_equal`).
struct Same {
    rel: Rc<Relation>,
    /// The equality of each column, once it is needed.
    equal: Vec<Option<Site>>,
}

impl Same {
    fn new(rel: &Rc<Relation>) -> Same {
        let equal = rel.desc.attributes.iter().map(|_| None).collect();
        Same { rel: rel.clone(), equal }
    }

    fn test(&mut self, s: &mut Session, a: &Row, b: &Row) -> SqlResult<bool> {
        for (at, column) in self.rel.desc.attributes.iter().enumerate() {
            // The other server does not send the generated columns.
            if column.dropped || column.generated != 0 {
                continue;
            }
            let (a, b) = (a.0[at].clone(), b.0[at].clone());
            if a.is_none() || b.is_none() {
                if a.is_some() || b.is_some() {
                    return Ok(false);
                }
                continue;
            }
            let site = match &mut self.equal[at] {
                Some(site) => site,
                none => none.insert(equal_values(s, column.type_oid, column.collation)?),
            };
            if !site.test(s, &[a, b])? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn equal_values(s: &mut Session, of: Oid, collation: Oid) -> SqlResult<Site> {
    let function = type_ops(s, of)?.equal;
    if !function.is_valid() {
        let name = type_name(s, of);
        let message = format!("could not identify an equality operator for type {name}");
        return Err(SqlError::new(states::UNDEFINED_FUNCTION, message));
    }
    Ok(Site::new(s, function, collation)?.typed(vec![of, of], pg_type::BOOLOID, false))
}

/// Looks for a row by the columns of an index and locks it. `only_one` says that the index is the identity of the rows, and
/// then the rest of the columns are not compared.
pub fn find_by_index(
    s: &mut Session,
    rel: &Rc<Relation>,
    index: Oid,
    only_one: bool,
    lock: RowLock,
    wanted: &Row,
) -> SqlResult<Option<StoredRow>> {
    let info = index_info(&*s.relation(index)?)?;
    let (mut keys, mut parts) = (Vec::new(), Vec::new());
    for (at, column) in info.columns[..info.key_columns].iter().enumerate() {
        // A column that is an expression is left for the comparison of the whole row.
        if *column == 0 {
            continue;
        }
        let by = equality(s, &info, at)?;
        keys.push(condition(&info, at, by, wanted.get(*column).cloned()));
        if !is_exact(&info) {
            parts.push((*column, Site::new(s, by.function, info.collations[at])?));
        }
    }
    let spec = ScanSpec { index: Some(index), keys, ..ScanSpec::default() };
    let mut same = Same::new(rel);
    find(s, rel, &spec, lock, |s, found| {
        if !only_one {
            return same.test(s, &found.row, wanted);
        }
        for (column, site) in &mut parts {
            let (there, here) = (found.row.get(*column).cloned(), wanted.get(*column).cloned());
            if !agree(s, site, there, here)? {
                return Ok(false);
            }
        }
        Ok(true)
    })
}

/// Looks for the first row with the same values and locks it.
pub fn find_by_scan(
    s: &mut Session,
    rel: &Rc<Relation>,
    lock: RowLock,
    wanted: &Row,
) -> SqlResult<Option<StoredRow>> {
    let mut same = Same::new(rel);
    find(s, rel, &ScanSpec::default(), lock, |s, found| same.test(s, &found.row, wanted))
}

/// The key of a row in an index.
fn key_of(s: &mut Session, info: &IndexInfo, row: &Row) -> SqlResult<Vec<Option<Datum>>> {
    let mut expressions = index_expressions(s, info)?.into_iter();
    let mut values = Vec::with_capacity(info.key_columns);
    for column in &info.columns[..info.key_columns] {
        values.push(if *column == 0 {
            let missing = || SqlError::internal("too few entries in indexprs list");
            let expression = expressions.next().ok_or_else(missing)?;
            crate::evaluate(s, &expression, row)?
        } else {
            row.get(*column).cloned()
        });
    }
    Ok(values)
}

/// Whether the repeated keys of an index are told as conflicts (`InitConflictIndexes`).
pub(super) fn is_arbiter(s: &mut Session, index: Oid) -> SqlResult<bool> {
    let info = index_info(&*s.relation(index)?)?;
    Ok(info.unique && info.row.bool(pg_index::INDIMMEDIATE)?)
}

/// The rows with the key of a new one, one of each index that does not take two, locked. `own` is the row that changes.
pub(super) fn conflicts(
    s: &mut Session,
    rel: &Rc<Relation>,
    row: &Row,
    own: Option<&RowId>,
) -> SqlResult<Vec<Conflicting>> {
    let mut found = Vec::new();
    for index in &rel.indexes {
        if is_arbiter(s, *index)?
            && let Some(row) = conflict(s, rel, *index, row, own)?
        {
            found.push(Conflicting { index: *index, row });
        }
    }
    Ok(found)
}

/// The row with the key of a new one in an index (`FindConflictTuple`).
fn conflict(
    s: &mut Session,
    rel: &Rc<Relation>,
    index: Oid,
    row: &Row,
    own: Option<&RowId>,
) -> SqlResult<Option<StoredRow>> {
    let relation = s.relation(index)?;
    let info = index_info(&relation)?;
    if !takes(s, &index_predicate(&info)?, row)? {
        return Ok(None);
    }
    let key = key_of(s, &info, row)?;
    if key.contains(&None) && !info.row.bool(pg_index::INDNULLSNOTDISTINCT)? {
        return Ok(None);
    }
    let (mut keys, mut sites) = (Vec::new(), Vec::new());
    for (at, by) in comparing(s, &relation, &info)?.into_iter().enumerate() {
        keys.push(condition(&info, at, by, key[at].clone()));
        sites.push(Site::new(s, by.function, info.collations[at])?);
    }
    let spec = ScanSpec { index: Some(index), keys, ..ScanSpec::default() };
    find(s, rel, &spec, RowLock::Share, |s, found| {
        if own == Some(&found.id) {
            return Ok(false);
        }
        if is_exact(&info) {
            return Ok(true);
        }
        let there = key_of(s, &info, &found.row)?;
        for ((there, here), site) in there.into_iter().zip(&key).zip(&mut sites) {
            if !agree(s, site, there, here.clone())? {
                return Ok(false);
            }
        }
        Ok(true)
    })
}

/// How the columns of an index tell that two rows cannot be there at once.
fn comparing(s: &mut Session, index: &Relation, info: &IndexInfo) -> SqlResult<Vec<Comparing>> {
    if !info.row.bool(pg_index::INDISEXCLUSION)? {
        return (0..info.key_columns).map(|at| equality(s, info, at)).collect();
    }
    let excluded = exclusion_info(s, index)?;
    let columns = excluded.iter().zip(&info.classes).map(|(column, class)| {
        let (strategy, function) = (column.strategy, column.function);
        Ok(Comparing { strategy, function, of: get_opclass_input_type(s, *class)? })
    });
    columns.collect()
}

/// Whether an index of a part of the table has a row.
fn takes(s: &mut Session, predicate: &[Node], row: &Row) -> SqlResult<bool> {
    let prepare = s.slot::<Pipeline>().prepare;
    for node in predicate {
        let node = &prepare(s, node.clone())?;
        if !crate::evaluate(s, node, row)?.map_or(Ok(false), |v| v.as_bool())? {
            return Ok(false);
        }
    }
    Ok(true)
}
