//! Whether a row cannot be with another: the exclusion constraints, the unique constraints checked later, and the unique
//! indexes whose order is a function of a user (FR-006). The unique indexes left need none of this: their keys are
//! enough.

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_amop, pg_constraint, pg_index, pg_opclass, pg_operator};
use teseladb_rel_core::services::{
    Direction, RowId, RowLock, RowScan, ScanKey, ScanSpec, StoredRow, WaitPolicy,
};
use teseladb_rel_core::session::oid_vector;
use teseladb_rel_core::without_overlaps::{check_not_empty, is_without_overlaps};
use teseladb_rel_core::{CacheId, Datum, HashMap, Oid, Row, Session, SqlError, SqlResult, states};

use super::order::compare_keys;
use crate::build::{describe, duplicated, of_constraint};
use crate::heap::{Reader, split_id};
use crate::kv::See;
use crate::scan;
use crate::scan::condition::BTREE_EQUAL;
use crate::table::{Index, Method, Table};

/// The operator that a column of two rows cannot both meet.
#[derive(Clone, Copy, Debug)]
struct Operator {
    function: Oid,
    strategy: u16,
    right: Oid,
}

/// The operators of the exclusion constraints, while the schema does not change.
#[derive(Default)]
struct Known {
    version: u64,
    operators: HashMap<Oid, Rc<[Operator]>>,
}

fn flag(index: &Index, column: i16) -> bool {
    index.info.row.get(column).is_some_and(|v| matches!(v, Datum::Bool(true)))
}

/// Whether an index is of an exclusion constraint.
pub fn excludes(index: &Index) -> bool {
    flag(index, pg_index::INDISEXCLUSION)
}

/// Whether a statement has to look for rows that cannot be with those it writes in an index.
pub fn looks_now(index: &Index) -> bool {
    index.writes
        && flag(index, pg_index::INDIMMEDIATE)
        && (excludes(index) || index.info.unique && !index.unique)
}

fn operators(s: &mut Session, index: &Index) -> SqlResult<Rc<[Operator]>> {
    let version = s.catalog().version(s);
    let known = s.slot::<Known>();
    if known.version != version {
        *known = Known { version, ..Known::default() };
    }
    if let Some(found) = known.operators.get(&index.oid) {
        return Ok(found.clone());
    }
    let name = &index.rel.name;
    let table = index.info.row.oid(pg_index::INDRELID)?;
    let filter = [(pg_constraint::CONRELID, table.into())];
    let rows = s.catalog().scan(s, pg_constraint::CONSTRAINT_RELATION_ID, &filter)?;
    let mine = |row: &&Rc<Row>| {
        row.oid(pg_constraint::CONINDID).is_ok_and(|i| i == index.oid)
            && row.get(pg_constraint::CONEXCLOP).is_some()
    };
    let row = rows.iter().find(mine).ok_or_else(|| {
        SqlError::internal(format!("exclusion constraint record missing for rel {name}"))
    })?;
    let list = oid_vector(row.need(pg_constraint::CONEXCLOP)?.as_bytes()?)?;
    if list.len() != index.info.key_columns {
        return Err(SqlError::internal("conexclop is not a 1-D Oid array"));
    }
    let mut out = Vec::with_capacity(list.len());
    for (operator, class) in list.into_iter().zip(&index.info.classes) {
        let family = s.need(CacheId::Claoid, &[(*class).into()])?.oid(pg_opclass::OPCFAMILY)?;
        let keys = [operator.into(), pg_amop::AMOP_SEARCH.into(), family.into()];
        let member = s.lookup(CacheId::Amopopid, &keys)?.ok_or_else(|| {
            SqlError::internal(format!(
                "could not find strategy for operator {operator} in family {family}"
            ))
        })?;
        out.push(Operator {
            function: s.need(CacheId::Operoid, &[operator.into()])?.oid(pg_operator::OPRCODE)?,
            strategy: member.need(pg_amop::AMOPSTRATEGY)?.as_i16()? as u16,
            right: member.oid(pg_amop::AMOPRIGHTTYPE)?,
        });
    }
    let out: Rc<[Operator]> = out.into();
    s.slot::<Known>().operators.insert(index.oid, out.clone());
    Ok(out)
}

/// The conditions another row would have to meet; `None` when the row cannot be against any.
fn conditions(s: &mut Session, index: &Index, row: &Row) -> SqlResult<Option<Vec<ScanKey>>> {
    if !index.takes(s, row)? {
        return Ok(None);
    }
    let values = index.values(s, row, index.info.key_columns)?;
    let excludes = excludes(index);
    if (excludes || !index.nulls_equal) && values.iter().any(Option::is_none) {
        return Ok(None);
    }
    let operators = if excludes { Some(operators(s, index)?) } else { None };
    let mut out = Vec::with_capacity(values.len());
    for (i, argument) in values.into_iter().enumerate() {
        let operator = match (&operators, &argument) {
            (Some(operators), _) => operators[i],
            // That the other value is a null too.
            (None, None) => Operator { function: Oid::INVALID, strategy: 0, right: Oid::INVALID },
            (None, Some(_)) => {
                Operator { function: Oid::INVALID, strategy: BTREE_EQUAL, right: Oid::INVALID }
            }
        };
        out.push(ScanKey {
            column: i as i16 + 1,
            strategy: operator.strategy,
            subtype: operator.right,
            collation: index.info.collations.get(i).copied().unwrap_or_default(),
            function: operator.function,
            argument,
            any_of: false,
        });
    }
    Ok(Some(out))
}

fn search(
    s: &mut Session,
    reader: &Reader,
    index: &Index,
    keys: &[ScanKey],
    see: See,
) -> SqlResult<Box<dyn RowScan>> {
    let spec = ScanSpec { index: Some(index.oid), keys: keys.to_vec(), ..ScanSpec::default() };
    scan::open(s, Reader { columns: None, ..reader.seeing(see) }, spec)
}

/// Another row that cannot be with `row`, which is at the key `own` if it is already written. It waits for the
/// transactions that are writing or removing one.
pub fn conflict(
    s: &mut Session,
    reader: &Reader,
    index: &Index,
    row: &Row,
    own: Option<&[u8]>,
) -> SqlResult<Option<StoredRow>> {
    let Some(keys) = conditions(s, index, row)? else { return Ok(None) };
    let (latest, dirty) = (reader.seeing(See::Latest), reader.seeing(See::Dirty));
    'again: loop {
        s.check()?;
        let mut found = search(s, reader, index, &keys, See::Latest)?;
        while let Some(other) = found.next(s, Direction::Forward)? {
            let (version, suffix) = split_id(&other.id)?;
            if own == Some(suffix) {
                continue;
            }
            // Who is changing it has to finish first.
            let key = reader.table.row_key(suffix);
            let (lock, wait) = (RowLock::Share, WaitPolicy::Block);
            reader.kv.borrow_mut().lock(&[key], latest.at, lock, wait)?;
            if latest.value(suffix)?.is_some_and(|v| v.version == version) {
                return Ok(Some(other));
            }
            continue 'again;
        }
        let mut found = search(s, reader, index, &keys, See::Dirty)?;
        while let Some(other) = found.next(s, Direction::Forward)? {
            let (_, suffix) = split_id(&other.id)?;
            if own == Some(suffix) {
                continue;
            }
            let pending = dirty.value(suffix)?.and_then(|v| v.pending);
            if let Some(txn) = pending {
                reader.kv.borrow_mut().wait_for(reader.at, txn, WaitPolicy::Block)?;
            }
            continue 'again;
        }
        return Ok(None);
    }
}

/// Another live row with the values of the row at `id` in an index whose constraint is checked later.
pub fn check_later(
    s: &mut Session,
    reader: &Reader,
    index: Oid,
    id: &RowId,
) -> SqlResult<Option<RowId>> {
    let (version, suffix) = split_id(id)?;
    let table = &reader.table;
    let Some(index) = table.indexes.iter().find(|i| i.oid == index).cloned() else {
        // The one that orders the rows cannot have two with the same values.
        return Ok(None);
    };
    let reader = Reader { columns: None, ..reader.seeing(See::Latest) };
    // A row that has changed since is checked by who changed it.
    let row = reader.row(s, suffix)?;
    let Some(row) = row.filter(|r| split_id(&r.id).is_ok_and(|(v, _)| v == version)) else {
        return Ok(None);
    };
    Ok(conflict(s, &reader, &index, &row.row, Some(suffix))?.map(|other| other.id))
}

/// Fails if two rows of a table cannot be together in an index that has just been filled.
pub fn verify(s: &mut Session, reader: &Reader, index: &Rc<Index>) -> SqlResult<()> {
    if excludes(index) {
        let rows = Reader { columns: None, ..reader.seeing(See::Latest) };
        let mut each = scan::open(s, rows, ScanSpec::default())?;
        let spans = is_without_overlaps(&index.info)?;
        while let Some(row) = each.next(s, Direction::Forward)? {
            if spans && index.takes(s, &row.row)? {
                // Before the nulls of the other columns are looked at: they do not make an empty value good.
                let values = index.values(s, &row.row, index.info.key_columns)?;
                let last = values.last().and_then(Option::as_ref);
                check_not_empty(s, &reader.table.rel, &index.info, last)?;
            }
            let own = split_id(&row.id)?.1;
            if let Some(other) = conflict(s, reader, index, &row.row, Some(own))? {
                return Err(excluded(s, &reader.table, index, &row.row, &other.row));
            }
        }
        return Ok(());
    }
    if !index.info.unique || index.unique || index.method != Method::Btree {
        return Ok(());
    }
    // Equal values are one after another.
    let mut each = search(s, reader, index, &[], See::Latest)?;
    let mut last: Option<(Vec<Option<Datum>>, Row)> = None;
    while let Some(row) = each.next(s, Direction::Forward)? {
        let values = index.values(s, &row.row, index.info.key_columns)?;
        let counts = index.nulls_equal || values.iter().all(Option::is_some);
        if counts
            && let Some((last, first)) = &last
            && compare_keys(s, &index.keys, last, &values)?.is_eq()
        {
            return Err(duplicated(s, &reader.table, index, first));
        }
        last = Some((values, row.row));
    }
    Ok(())
}

fn excluded(s: &mut Session, table: &Table, index: &Index, new: &Row, old: &Row) -> SqlError {
    let error = SqlError::new(
        states::EXCLUSION_VIOLATION,
        format!("could not create exclusion constraint \"{}\"", index.rel.name),
    );
    let error = of_constraint(s, table, &index.rel.name, error);
    match (describe(s, index, new), describe(s, index, old)) {
        (Ok(Some(new)), Ok(Some(old))) => {
            error.detail(format!("Key {new} conflicts with key {old}."))
        }
        (Err(error), _) | (_, Err(error)) => error,
        _ => error.detail("Key conflicts exist."),
    }
}
