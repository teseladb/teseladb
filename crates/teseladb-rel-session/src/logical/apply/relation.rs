//! Translated from replication/logical/relation.c of the reference (see NOTICE): which table here takes the changes of each
//! table of the publisher, and how its columns match.

use std::cell::{Cell, OnceCell};
use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgIndex};
use teseladb_rel_catalog::lsyscache::{get_opclass_family, index_am_translate_compare_type};
use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_catalog::relcache::key_indexes;
use teseladb_rel_catalog::typcache;
use teseladb_rel_core::ids::pg_am;
use teseladb_rel_core::ids::pg_class::{
    RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, REPLICA_IDENTITY_FULL,
};
use teseladb_rel_core::relation::IndexInfo;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{HashMap, Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_exec::check_subscription_target;
use teseladb_rel_nodes::{CompareType, Node, RangeVar};

use crate::logical::proto::RemoteTable;
use crate::logical::{Lsn, not_now, subscription};

/// The state of a table that the subscription does not have.
const UNKNOWN: u8 = 0;

/// The column of the publisher that each column here takes.
type Columns = Vec<Option<usize>>;

/// A table here with the one of the publisher whose changes it takes: `LogicalRepRelMapEntry`.
#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub remote: Rc<RemoteTable>,
    pub local: Rc<Relation>,
    /// The column of the publisher that each column here takes; none for those it does not have.
    pub columns: Rc<Columns>,
    /// Whether what comes tells which row is changed.
    pub updatable: bool,
    /// The index the rows are looked for with.
    pub index: Option<Oid>,
    /// Whether that index is the one that tells the rows apart.
    pub is_identity: bool,
    /// The state of the table in the subscription, and up to where it is copied.
    pub state: Cell<(u8, Lsn)>,
    /// The defaults of the columns that the publisher does not have, by place, once a row needs them.
    pub defaults: OnceCell<Vec<(usize, Node)>>,
    /// The version of the catalogs it was made with.
    version: u64,
}

/// The tables of the publisher: `LogicalRepRelMap` and `LogicalRepPartMap`.
#[derive(Default)]
pub(super) struct Tables {
    remote: HashMap<Oid, (Rc<RemoteTable>, Option<Rc<Entry>>)>,
    partitions: HashMap<Oid, Rc<Entry>>,
}

/// Some columns of a table, as an error writes them.
fn listed(remote: &RemoteTable, columns: &[usize]) -> String {
    let names = columns.iter().map(|at| format!("\"{}\"", remote.columns[*at].0));
    names.collect::<Vec<_>>().join(", ")
}

fn plural(columns: &[usize]) -> &'static str {
    if columns.len() == 1 { "column" } else { "columns" }
}

/// Matches the columns by their names, and fails if some is not here or is worked out here.
fn match_columns(remote: &RemoteTable, local: &Relation) -> SqlResult<Columns> {
    let mut missing: Vec<usize> = (0..remote.columns.len()).collect();
    let (mut columns, mut generated) = (Columns::new(), Vec::new());
    for attribute in &local.desc.attributes {
        let mut found = None;
        if !attribute.dropped {
            found = remote.columns.iter().position(|(name, ..)| *name == *attribute.name);
        }
        if let Some(at) = found {
            missing.retain(|m| *m != at);
            if attribute.generated != 0 {
                generated.push(at);
            }
        }
        columns.push(found);
    }
    let table =
        format!("logical replication target relation \"{}.{}\"", remote.schema, remote.name);
    if !missing.is_empty() {
        let (what, names) = (plural(&missing), listed(remote, &missing));
        return Err(not_now(format!("{table} is missing replicated {what}: {names}")));
    }
    if !generated.is_empty() {
        generated.sort_unstable();
        let (what, names) = (plural(&generated), listed(remote, &generated));
        return Err(not_now(format!("{table} has incompatible generated {what}: {names}")));
    }
    Ok(columns)
}

fn info(s: &mut Session, index: Oid) -> SqlResult<Rc<IndexInfo>> {
    let missing = || SqlError::internal(format!("relation {index} is not an index"));
    s.relation(index)?.index.clone().ok_or_else(missing)
}

/// Whether what comes of the publisher tells which row is changed: `logicalrep_rel_mark_updatable`.
fn is_updatable(
    s: &mut Session,
    remote: &RemoteTable,
    columns: &Columns,
    (primary, identity): (Oid, Oid),
) -> SqlResult<bool> {
    let key = if identity.is_valid() { identity } else { primary };
    if !key.is_valid() {
        // Then the whole row has to come.
        return Ok(remote.identity == REPLICA_IDENTITY_FULL);
    }
    let info = info(s, key)?;
    for column in &info.columns[..info.key_columns] {
        let Some(at) = usize::try_from(*column).ok().and_then(|c| c.checked_sub(1)) else {
            return Err(not_now(format!(
                "logical replication target relation \"{}.{}\" uses system columns in REPLICA IDENTITY index",
                remote.schema, remote.name
            )));
        };
        let there = columns.get(at).copied().flatten();
        if !there.is_some_and(|there| remote.columns[there].2) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether the rows can be looked for with an index when all their columns come: `IsIndexUsableForReplicaIdentityFull`.
fn serves_whole_rows(s: &mut Session, index: Oid, columns: &Columns) -> SqlResult<bool> {
    let relation = s.relation(index)?;
    let info = info(s, index)?;
    let form = PgIndex::of(&info.row)?;
    if !form.indisvalid || form.indpred.is_some() {
        return Ok(false);
    }
    for class in &info.classes {
        let family = get_opclass_family(s, *class)?;
        let equal = CompareType::CompareEq;
        if index_am_translate_compare_type(s, equal, info.method, family)? == 0 {
            return Ok(false);
        }
    }
    for attribute in &relation.desc.attributes {
        if !typcache::lookup(s, attribute.type_oid)?.eq_opr.is_valid() {
            return Ok(false);
        }
    }
    let first = info.columns.first().and_then(|c| usize::try_from(*c).ok()?.checked_sub(1));
    let comes = first.is_some_and(|at| columns.get(at).copied().flatten().is_some());
    // The other methods do not give one row at a time.
    let methods =
        [pg_am::BTREE_AM_OID, pg_am::HASH_AM_OID, pg_am::GIST_AM_OID, pg_am::SPGIST_AM_OID];
    Ok(comes && methods.contains(&info.method))
}

/// The index that tells the rows of a table apart, if it has one: `GetRelationIdentityOrPK`.
pub(super) fn identity_or_primary(
    s: &mut Session,
    (primary, identity): (Oid, Oid),
) -> SqlResult<Option<Oid>> {
    if identity.is_valid() {
        return Ok(Some(identity));
    }
    if primary.is_valid() && PgIndex::of(&info(s, primary)?.row)?.indimmediate {
        return Ok(Some(primary));
    }
    Ok(None)
}

/// The index with which the rows of a table are looked for, and whether it tells them apart: `FindLogicalRepLocalIndex`.
fn index_for(
    s: &mut Session,
    remote: &RemoteTable,
    local: &Relation,
    columns: &Columns,
    keys: (Oid, Oid),
) -> SqlResult<(Option<Oid>, bool)> {
    if local.kind == RELKIND_PARTITIONED_TABLE {
        return Ok((None, false));
    }
    if let Some(index) = identity_or_primary(s, keys)? {
        return Ok((Some(index), true));
    }
    if remote.identity == REPLICA_IDENTITY_FULL {
        for index in &local.indexes {
            if serves_whole_rows(s, *index, columns)? {
                return Ok((Some(*index), false));
            }
        }
    }
    Ok((None, false))
}

fn entry(
    s: &mut Session,
    remote: &Rc<RemoteTable>,
    local: Rc<Relation>,
    columns: Rc<Columns>,
    version: u64,
) -> SqlResult<Entry> {
    let keys = key_indexes(s, &local)?;
    let updatable = is_updatable(s, remote, &columns, keys)?;
    let (index, is_identity) = index_for(s, remote, &local, &columns, keys)?;
    let state = Cell::new((UNKNOWN, 0));
    Ok(Entry {
        remote: remote.clone(),
        local,
        columns,
        updatable,
        index,
        is_identity,
        state,
        defaults: OnceCell::new(),
        version,
    })
}

impl Tables {
    /// Notes what the publisher says of a table: `logicalrep_relmap_update`.
    pub fn tell(&mut self, mut remote: RemoteTable) {
        if remote.kind == 0 {
            remote.kind = RELKIND_RELATION;
        }
        let id = remote.oid;
        self.partitions.retain(|_, entry| entry.remote.oid != id);
        self.remote.insert(id, (Rc::new(remote), None));
    }

    /// The table here of one of the publisher, locked: `logicalrep_rel_open`.
    pub fn open(
        &mut self,
        s: &mut Session,
        subscription: Oid,
        remote: Oid,
        lock: i32,
    ) -> SqlResult<Rc<Entry>> {
        let Some((remote, known)) = self.remote.get_mut(&remote) else {
            let text = format!("no relation map entry for remote relation ID {remote}");
            return Err(SqlError::internal(text));
        };
        if let Some(entry) = known.as_ref() {
            let txn = s.txn();
            txn.lock_table(s, entry.local.oid, lock, WaitPolicy::Block)?;
        }
        let version = s.catalog().version(s);
        let valid = known.as_ref().filter(|entry| entry.version == version).cloned();
        let entry = match valid {
            Some(entry) => entry,
            None => {
                let before = known.as_ref().map_or((UNKNOWN, 0), |entry| entry.state.get());
                let made = open_by_name(s, remote, lock)?;
                made.state.set(before);
                known.insert(Rc::new(made)).clone()
            }
        };
        if entry.state.get().0 != subscription::READY {
            entry.state.set(subscription::place_of(s, subscription, entry.local.oid)?);
        }
        Ok(entry)
    }

    /// The same of a partition of a table: `logicalrep_partition_open`.
    pub fn partition(
        &mut self,
        s: &mut Session,
        root: &Entry,
        leaf: &Rc<Relation>,
    ) -> SqlResult<Rc<Entry>> {
        let version = s.catalog().version(s);
        if let Some(entry) = self.partitions.get(&leaf.oid).filter(|e| e.version == version) {
            return Ok(entry.clone());
        }
        let by_name = |attribute: &teseladb_rel_core::Attribute| {
            let mut all = root.local.desc.attributes.iter();
            let at = all.position(|a| !a.dropped && a.name == attribute.name)?;
            root.columns[at]
        };
        let of = |a: &teseladb_rel_core::Attribute| if a.dropped { None } else { by_name(a) };
        let columns = Rc::new(leaf.desc.attributes.iter().map(of).collect());
        let entry = Rc::new(entry(s, &root.remote, leaf.clone(), columns, version)?);
        self.partitions.insert(leaf.oid, entry.clone());
        Ok(entry)
    }
}

fn open_by_name(s: &mut Session, remote: &Rc<RemoteTable>, lock: i32) -> SqlResult<Entry> {
    let (schema, name) = (remote.schema.as_str(), remote.name.as_str());
    let var = RangeVar {
        schemaname: Some(schema.to_owned()),
        relname: Some(name.to_owned()),
        ..RangeVar::default()
    };
    let how = Lookup { lock, missing_ok: true, wait: WaitPolicy::Block };
    let local = range_var_relid(s, &var, how, None)?;
    if !local.is_valid() {
        return Err(not_now(format!(
            "logical replication target relation \"{schema}.{name}\" does not exist"
        )));
    }
    check_subscription_target(s, local, remote.kind, (schema, name))?;
    let version = s.catalog().version(s);
    let local = s.relation(local)?;
    let columns = Rc::new(match_columns(remote, &local)?);
    entry(s, remote, local, columns, version)
}
