//! A table as the store sees it: where its rows are, what their keys are made of and which indexes go with them.
//!
//! How the rows are laid out is in a record of the table and not in the catalogs, so that adding or dropping a primary
//! key does not change what the rows already written mean (D-252).

mod index;
mod layout;
pub(crate) mod serves;
pub mod version;

use std::rc::Rc;

use teseladb_keys::rel::TableSpace;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{HashMap, Oid, Relation, Row, Session, SqlResult};

use crate::key::builtin;
use crate::kv::{KvHandle, ReadAt};
use crate::row::{Column, RowFormat};
use crate::temp::own;

pub use index::{
    Entry, Index, Method, ROW_IN_KEY, entry_row, is_entry, nodes, payload_row, prepared,
};
pub use layout::{KeyPart, Layout, MOVED};

/// The schema of the catalogs.
const CATALOG_NAMESPACE: Oid = Oid(11);

/// A table with all a read or a write of it needs.
#[derive(Debug)]
pub struct Table {
    /// Its description.
    pub rel: Rc<Relation>,
    /// Its keys.
    pub space: TableSpace,
    /// How its rows are laid out.
    pub layout: Layout,
    /// The bytes of its rows.
    pub format: RowFormat,
    /// Its indexes, but the one that orders the rows.
    pub indexes: Vec<Rc<Index>>,
    /// The columns that identify a row for others: a change that leaves them lets others hold the row.
    pub identity: Vec<i16>,
}

/// The tables a session has open.
#[derive(Default)]
struct Open {
    /// Whose they are.
    database: Oid,
    version: u64,
    settings: u64,
    tables: HashMap<Oid, Rc<Table>>,
    /// How the rows of some tables are laid out, those that are not open yet too.
    layouts: HashMap<Oid, (TableSpace, Layout)>,
    /// The catalogs, which never change.
    system: HashMap<Oid, Rc<Table>>,
}

/// Whether a relation is a catalog. Nothing about it can be asked to the catalogs, which may be reading it.
pub fn is_system(rel: &Relation) -> bool {
    rel.oid < Oid::FIRST_NORMAL && rel.namespace == CATALOG_NAMESPACE
}

/// Where the keys of a table are. Those of a temporary one are from here on of the session.
pub fn space_of(s: &mut Session, rel: &Relation) -> SqlResult<TableSpace> {
    let space = space_in(s, &rel.row, rel.oid)?;
    if rel.persistence == pg_class::RELPERSISTENCE_TEMP {
        own(s, space)?;
    }
    Ok(space)
}

/// The same, from the row of a relation that is not temporary.
pub(crate) fn space_in(s: &Session, row: &Row, oid: Oid) -> SqlResult<TableSpace> {
    let shared = matches!(row.get(pg_class::RELISSHARED), Some(v) if v.as_bool()?);
    let database = if shared { 0 } else { s.database.0 };
    Ok(TableSpace { database, table: storage_in(row, oid)?.0 })
}

/// The number of the storage of a relation: `relfilenode`, or its identifier when it has none.
pub fn storage_of(rel: &Relation) -> SqlResult<Oid> {
    storage_in(&rel.row, rel.oid)
}

/// The same, from the row of the relation.
fn storage_in(row: &Row, oid: Oid) -> SqlResult<Oid> {
    let node = row.get(pg_class::RELFILENODE).map(|v| v.as_oid()).transpose()?;
    Ok(node.filter(|n| n.is_valid()).unwrap_or(oid))
}

/// Forgets the tables open, after changing how one is laid out.
pub fn forget(s: &mut Session) {
    let open = s.slot::<Open>();
    open.tables.clear();
    open.layouts.clear();
}

/// The tables a session has open in the database it is in now. Its catalogs are others than those of another one.
fn open_here(s: &mut Session) -> &mut Open {
    let database = s.database;
    let open = s.slot::<Open>();
    if open.database != database {
        *open = Open { database, ..Open::default() };
    }
    open
}

/// The same at the version of the schema it works at now, which is given too.
fn open_now(s: &mut Session) -> (u64, &mut Open) {
    let (version, settings) = (s.catalog().version(s), s.guc.version());
    let open = open_here(s);
    if (open.version, open.settings) != (version, settings) {
        open.tables.clear();
        open.layouts.clear();
        (open.version, open.settings) = (version, settings);
    }
    (version, open)
}

/// How a table that is not a catalog is laid out now, read once for each version of the schema.
pub fn layout(
    s: &mut Session,
    (rel, space): (&Relation, TableSpace),
    kv: &KvHandle,
    at: ReadAt,
) -> SqlResult<Layout> {
    if is_system(rel) {
        return Layout::read(s, space, kv, at);
    }
    let (version, open) = open_now(s);
    if let Some((_, layout)) = open.layouts.get(&rel.oid).filter(|(of, _)| *of == space) {
        return Ok(layout.clone());
    }
    let layout = Layout::read(s, space, kv, at)?;
    let open = s.slot::<Open>();
    if open.version == version {
        open.layouts.insert(rel.oid, (space, layout.clone()));
    }
    Ok(layout)
}

impl Table {
    /// Opens a table, or gives the one that is open.
    pub fn open(
        s: &mut Session,
        rel: &Rc<Relation>,
        kv: &KvHandle,
        at: ReadAt,
    ) -> SqlResult<Rc<Table>> {
        if is_system(rel) {
            if let Some(table) = open_here(s).system.get(&rel.oid) {
                return Ok(table.clone());
            }
            let table = Rc::new(Table::system(s, rel)?);
            s.slot::<Open>().system.insert(rel.oid, table.clone());
            return Ok(table);
        }
        let (version, open) = open_now(s);
        if let Some(table) = open.tables.get(&rel.oid) {
            return Ok(table.clone());
        }
        // The description of the caller can be older than a change of this same transaction.
        let rel = s.catalog().relation(s, rel.oid)?.unwrap_or_else(|| rel.clone());
        let space = space_of(s, &rel)?;
        let layout = layout(s, (&rel, space), kv, at)?;
        let mut indexes = Vec::new();
        for oid in rel.indexes.iter().filter(|i| **i != layout.owner) {
            let index = s.relation(*oid)?;
            if let Some(index) = Index::open(s, &rel, &index, space, (kv, at))? {
                indexes.push(Rc::new(index));
            }
        }
        let table = Rc::new(Table::assemble(s, rel, space, layout, indexes)?);
        let open = s.slot::<Open>();
        if open.version == version {
            open.tables.insert(table.rel.oid, table.clone());
        }
        Ok(table)
    }

    /// A table with this layout and these indexes.
    pub fn assemble(
        s: &mut Session,
        rel: Rc<Relation>,
        space: TableSpace,
        mut layout: Layout,
        indexes: Vec<Rc<Index>>,
    ) -> SqlResult<Table> {
        layout.exact = rel.indexes.contains(&layout.owner);
        let format = RowFormat::of(s, &rel, &layout.in_key())?;
        let mut identity: Vec<i16> = layout.key.iter().map(|k| k.attnum).collect();
        // Those a foreign key can refer to, also when what looks after them is not the key of their entries.
        let is_key =
            |i: &&Rc<Index>| i.info.unique && i.expressions.is_empty() && i.predicate.is_empty();
        let full = indexes.iter().filter(is_key);
        identity.extend(full.flat_map(|i| i.info.columns[..i.info.key_columns].iter().copied()));
        Ok(Table { rel, space, layout, format, indexes, identity })
    }

    fn system(s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Table> {
        let space = space_of(s, rel)?;
        let type_of = |c: i16| rel.desc.attribute(c).map_or(Oid::INVALID, |a| a.type_oid);
        let key: Vec<KeyPart> = rel
            .primary_key
            .iter()
            .map(|c| KeyPart { attnum: *c, column: builtin::column(type_of(*c)) })
            .collect();
        let mut layout = Layout { key, ..Layout::default() };
        let mut indexes = Vec::new();
        for oid in &rel.indexes {
            let index = s.relation(*oid)?;
            let Some(info) = &index.index else { continue };
            if !layout.owner.is_valid() && info.columns == rel.primary_key {
                (layout.owner, layout.exact) = (*oid, true);
            } else {
                indexes.push(Rc::new(Index::system(rel, &index, info)));
            }
        }
        let in_key = layout.in_key();
        let columns = rel.desc.attributes.iter().zip(1i16..).map(|(a, n)| {
            let mut column = Column::of(builtin::layout(a.type_oid));
            if in_key.contains(&n) {
                column.kind = teseladb_keys::rel::row::Kind::InKey;
            }
            column
        });
        let format = RowFormat::new(columns.collect());
        let identity = rel.primary_key.clone();
        Ok(Table { rel: rel.clone(), space, layout, format, indexes, identity })
    }

    /// Whether a change of a row leaves the columns others know it by.
    pub fn keeps_identity(&self, old: &Row, new: &Row) -> bool {
        self.identity.iter().all(|c| old.get(*c) == new.get(*c))
    }

    /// Fails when the keys of its rows are in another order than that of this build.
    pub fn check_order(&self) -> SqlResult<()> {
        if self.layout.stale() { Err(version::changed(&self.rel.name)) } else { Ok(()) }
    }

    /// The key of a row.
    pub fn row_key(&self, suffix: &[u8]) -> Vec<u8> {
        let mut key = self.space.part(self.layout.part);
        key.extend_from_slice(suffix);
        key
    }
}
