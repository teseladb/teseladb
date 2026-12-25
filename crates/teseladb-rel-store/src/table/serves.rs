//! Whether an index has all that a snapshot sees of its table: what `indcheckxmin` is for in catalog/index.c and
//! optimizer/util/plancat.c of the reference (see NOTICE).
//!
//! The entries an index is filled with are seen from when the transaction that made it commits, and not from when their
//! rows were. That transaction leaves the storage of the index in `pg_class`, or says that it is valid in `pg_index`, so a
//! snapshot that sees those two rows as they are now sees all the entries too.
//!
//! The rows of a table are written again when it gets a primary key, in its order (D-252). A snapshot from before that goes
//! on reading them as they were, which nobody frees while there is one.

use std::rc::Rc;

use teseladb_keys::Hlc;
use teseladb_rel_core::ids::pg_type::OIDOID;
use teseladb_rel_core::ids::{pg_class, pg_index};
use teseladb_rel_core::services::{Direction, Isolation, ScanKey, ScanSpec};
use teseladb_rel_core::{
    Datum, HashMap, Oid, Relation, Row, Session, SqlError, SqlResult, functions as f, states,
};

use super::{Layout, Table, is_system, storage_in, storage_of};
use crate::heap::Reader;
use crate::kv::ReadAt;
use crate::made::is_new_table;
use crate::scan::{self, condition::BTREE_EQUAL};
use crate::store::RelStore;

/// How much later than a mark that sees something another one has to be to see it for sure, in milliseconds. A mark can go
/// on to a later moment while the clocks of the nodes are in doubt, and they are never this far from each other.
const SETTLED_MS: u64 = 10_000;

/// Where the entries of an index and the rows of its table are.
type Place = (Oid, u32);

/// The indexes that a mark was found to see whole, and the tables whose rows it sees where they are now, which have no
/// storage here.
#[derive(Default)]
struct Served(HashMap<Oid, (Place, Hlc)>);

impl Served {
    fn has(&self, oid: Oid, place: Place, mark: Hlc) -> bool {
        let later = |known: Hlc| mark.physical > known.physical.saturating_add(SETTLED_MS);
        self.0
            .get(&oid)
            .is_some_and(|(at, known)| *at == place && (*known == mark || later(*known)))
    }

    /// The first mark that sees it is the one that stays: those after it settle, however many statements come.
    fn keep(&mut self, oid: Oid, place: Place, mark: Hlc) {
        let known = self.0.entry(oid).or_insert((place, mark));
        if known.0 != place || mark < known.1 {
            *known = (place, mark);
        }
    }
}

/// A table as some snapshots still see it.
struct Older {
    now: Rc<Table>,
    mark: Hlc,
    order: u32,
    then: Rc<Table>,
}

/// The tables that were read as they were.
#[derive(Default)]
struct Olders(HashMap<Oid, Older>);

/// The table of a reader with its rows where the snapshot sees them, when that is not where they are now. It has no indexes:
/// they were all filled again with the new places.
pub(crate) fn older(s: &mut Session, reader: &Reader) -> SqlResult<Option<Rc<Table>>> {
    let (now, at) = (&reader.table, reader.at);
    let part = now.layout.part;
    if part == Layout::default().part {
        return Ok(None);
    }
    let (oid, place) = (now.rel.oid, (Oid::INVALID, part));
    if s.slot::<Served>().has(oid, place, at.mark) {
        return Ok(None);
    }
    if let Some(known) = s.slot::<Olders>().0.get(&oid)
        && Rc::ptr_eq(&known.now, now)
        && (known.mark, known.order) == (at.mark, at.order)
    {
        return Ok(Some(known.then.clone()));
    }
    if Layout::at(s, now.space, &reader.kv, ReadAt { order: 0, ..at })?.part == part {
        s.slot::<Served>().keep(oid, place, at.mark);
        return Ok(None);
    }
    let layout = Layout::at(s, now.space, &reader.kv, at)?;
    if layout.part == part {
        return Ok(None);
    }
    let then = Rc::new(Table::assemble(s, now.rel.clone(), now.space, layout, Vec::new())?);
    let known = Older { now: now.clone(), mark: at.mark, order: at.order, then: then.clone() };
    s.slot::<Olders>().0.insert(oid, known);
    Ok(Some(then))
}

/// The error of what cannot be done from a snapshot to which the rows are in another place.
#[cold]
pub(crate) fn moved() -> SqlError {
    let text = "could not serialize access due to concurrent update";
    SqlError::new(states::T_R_SERIALIZATION_FAILURE, text)
}

/// Whether an index has all that the active snapshot sees.
pub(crate) fn serves(store: &RelStore, s: &mut Session, index: &Relation) -> SqlResult<bool> {
    let table = s.relation(index.table)?;
    if index.kind != pg_class::RELKIND_INDEX || is_system(&table) {
        return Ok(true);
    }
    let reader = store.reader(s, &table, None)?;
    if older(s, &reader)?.is_some() {
        return Ok(false);
    }
    // Its entries are the rows.
    if reader.table.layout.owner == index.oid {
        return Ok(true);
    }
    let (at, place) = (reader.at, (storage_of(index)?, reader.table.layout.part));
    if s.slot::<Served>().has(index.oid, place, at.mark) {
        return Ok(true);
    }
    // First without what the transaction itself has done.
    if sees(store, s, index, ReadAt { order: 0, ..at })? {
        s.slot::<Served>().keep(index.oid, place, at.mark);
        return Ok(true);
    }
    if !sees(store, s, index, at)? {
        return Ok(false);
    }
    // The transaction made it with the rows there were then. Its next statements see those same rows, unless they look at an
    // earlier moment, when some that others have changed since were still there.
    let still = matches!(s.txn().isolation(s), Isolation::RepeatableRead | Isolation::Serializable);
    Ok(!still || is_new_table(s, &table)?)
}

/// Whether the index is seen from a moment with the entries it has now.
fn sees(store: &RelStore, s: &mut Session, index: &Relation, at: ReadAt) -> SqlResult<bool> {
    let class = (pg_class::RELATION_RELATION_ID, pg_class::CLASS_OID_INDEX_ID, pg_class::OID);
    let Some(row) = catalog_row(store, s, class, index.oid, at)? else { return Ok(false) };
    if storage_in(&row, index.oid)? != storage_of(index)? {
        return Ok(false);
    }
    let known = (pg_index::INDEX_RELATION_ID, pg_index::INDEX_RELID_INDEX_ID, pg_index::INDEXRELID);
    let Some(row) = catalog_row(store, s, known, index.oid, at)? else { return Ok(false) };
    row.need(pg_index::INDISVALID)?.as_bool()
}

/// The row of a catalog with an identifier, at a moment.
fn catalog_row(
    store: &RelStore,
    s: &mut Session,
    (catalog, index, column): (Oid, Oid, i16),
    oid: Oid,
    at: ReadAt,
) -> SqlResult<Option<Row>> {
    let catalog = s.relation(catalog)?;
    let reader = Reader { at, ..store.reader(s, &catalog, None)? };
    let key = ScanKey {
        column: 1,
        strategy: BTREE_EQUAL,
        subtype: OIDOID,
        collation: Oid::INVALID,
        function: f::F_OIDEQ,
        argument: Some(Datum::from(oid)),
        any_of: false,
    };
    let spec = ScanSpec { index: Some(index), keys: vec![key], ..ScanSpec::default() };
    let found = scan::open(s, reader, spec)?.next(s, Direction::Forward)?;
    debug_assert!(found.as_ref().is_none_or(|r| r.row.oid(column).is_ok_and(|o| o == oid)));
    Ok(found.map(|found| found.row))
}
