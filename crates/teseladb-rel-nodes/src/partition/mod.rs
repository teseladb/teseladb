//! The partitions of a table: its key, the bounds of its partitions, the one a row goes to, the ones a condition can match
//! and the constraint of each. Translated from utils/cache/partcache.c, partitioning/partdesc.c and catalog/partition.c of
//! the reference (see NOTICE). The definitions are trees, so it is here and not with the rest of what the catalogs say.

mod attributes;
mod bounds;
mod prune;
mod qual;

use std::cell::Cell;
use std::rc::Rc;

use teseladb_rel_core::ids::pg_type::OIDOID;
use teseladb_rel_core::ids::{pg_class, pg_inherits, pg_opclass, pg_partitioned_table as part};
use teseladb_rel_core::services::{Direction, ScanKey, ScanSpec};
use teseladb_rel_core::session::oid_vector;
use teseladb_rel_core::{CacheId, Datum, HashMap, Oid, Row, Session, SqlError, SqlResult, states};

pub use attributes::{AttributeMap, map_by_name, map_by_name_if_needed, map_variables};
pub use bounds::{
    BoundDatum, PartitionBounds, RangeBound, Support, combine, compare_range_bounds,
    compare_to_values, hash_values,
};
pub use prune::{StepValue, matching_partitions};
pub use qual::{bound_qual, partition_qual};

use crate::typing::{Typed, describe, type_name};
use crate::{Node, PartitionBoundSpec, PartitionStrategy, Var, from_text};

/// The strategy of `=` in the families of ordered trees.
const EQUAL: u16 = 3;

/// `partstrat` of a table partitioned by lists of values, by ranges and by hash.
pub const PARTITION_STRATEGY_LIST: u8 = PartitionStrategy::PartitionStrategyList as u8;
#[allow(missing_docs)]
pub const PARTITION_STRATEGY_RANGE: u8 = PartitionStrategy::PartitionStrategyRange as u8;
#[allow(missing_docs)]
pub const PARTITION_STRATEGY_HASH: u8 = PartitionStrategy::PartitionStrategyHash as u8;

/// How many times in a row a partition is found before it is tried first.
const CACHED_FIND_THRESHOLD: u32 = 16;

/// A column of a partition key.
#[derive(Clone, Debug)]
pub struct KeyColumn {
    /// Its attribute, 0 for an expression.
    pub attribute: i16,
    /// The expression, over the table as relation 1.
    pub expr: Option<Node>,
    /// The class of operators, its family and the type it was declared for.
    pub class: Oid,
    #[allow(missing_docs)]
    pub family: Oid,
    #[allow(missing_docs)]
    pub input_type: Oid,
    /// The collation the values are compared with.
    pub collation: Oid,
    /// The type, the modifier and the collation of the column itself.
    pub typed: Typed,
}

impl KeyColumn {
    /// The expression that gives it from a row of the table, as relation 1.
    pub fn node(&self) -> Node {
        if let Some(expr) = &self.expr {
            return expr.clone();
        }
        Node::Var(Box::new(Var {
            varno: 1,
            varattno: self.attribute,
            vartype: self.typed.oid,
            vartypmod: self.typed.modifier,
            varcollid: self.typed.collation,
            varnosyn: 1,
            varattnosyn: self.attribute,
            location: -1,
            ..Var::default()
        }))
    }
}

/// How a table is partitioned.
#[derive(Clone, Debug)]
pub struct PartitionKey {
    /// The table.
    pub relation: Oid,
    /// `l`, `r` or `h`.
    pub strategy: u8,
    /// The columns of the key.
    pub columns: Vec<KeyColumn>,
    /// The function that compares each one, or that hashes it in a hash partitioned table.
    pub support: Vec<Support>,
}

/// The partitions of a table, in the order of their bounds.
#[derive(Debug)]
pub struct PartitionDesc {
    /// Their relations.
    pub oids: Vec<Oid>,
    /// Whether each one has rows and not partitions.
    pub is_leaf: Vec<bool>,
    /// Their bounds; `None` when there are no partitions.
    pub bounds: Option<PartitionBounds>,
    /// The bound the last row was found with, and how many times in a row.
    last: Cell<(isize, u32)>,
}

/// What the session remembers of the partitioned tables, for one version of the catalogs.
#[derive(Default)]
struct Known {
    version: u64,
    keys: HashMap<Oid, Option<Rc<PartitionKey>>>,
    descs: HashMap<(Oid, bool), Rc<PartitionDesc>>,
    quals: HashMap<Oid, Rc<Vec<Node>>>,
}

fn known(s: &mut Session) -> &mut Known {
    let version = s.catalog().version(s);
    let known = s.slot::<Known>();
    if known.version != version {
        *known = Known { version, ..Known::default() };
    }
    known
}

fn class_row(s: &mut Session, relation: Oid) -> SqlResult<Rc<Row>> {
    s.lookup(CacheId::Reloid, &[relation.into()])?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for relation {relation}")))
}

/// The key of a table; `None` when it is not partitioned.
pub fn partition_key(s: &mut Session, relation: Oid) -> SqlResult<Option<Rc<PartitionKey>>> {
    if let Some(key) = known(s).keys.get(&relation) {
        return Ok(key.clone());
    }
    let key = if class_row(s, relation)?.char(pg_class::RELKIND)?
        == pg_class::RELKIND_PARTITIONED_TABLE
    {
        Some(Rc::new(read_key(s, relation)?))
    } else {
        None
    };
    known(s).keys.insert(relation, key.clone());
    Ok(key)
}

/// The key of a table that has to be partitioned.
pub fn need_partition_key(s: &mut Session, relation: Oid) -> SqlResult<Rc<PartitionKey>> {
    partition_key(s, relation)?.ok_or_else(|| no_key(relation))
}

fn no_key(relation: Oid) -> SqlError {
    SqlError::internal(format!("cache lookup failed for partition key of relation {relation}"))
}

fn read_key(s: &mut Session, relation: Oid) -> SqlResult<PartitionKey> {
    let row = s.lookup(CacheId::Partrelid, &[relation.into()])?.ok_or_else(|| no_key(relation))?;
    let strategy = row.char(part::PARTSTRAT)?;
    let method_name = match strategy {
        PARTITION_STRATEGY_HASH => "hash",
        PARTITION_STRATEGY_LIST | PARTITION_STRATEGY_RANGE => "btree",
        other => {
            let text = format!("invalid partition strategy \"{}\"", char::from(other));
            return Err(SqlError::internal(text));
        }
    };
    // The function that compares is the first one of a B-tree, and the one that hashes with a seed the second of a hash.
    let number: i16 = if strategy == PARTITION_STRATEGY_HASH { 2 } else { 1 };
    let attributes = attribute_numbers(&row, part::PARTATTRS)?;
    let classes = oid_vector(row.need(part::PARTCLASS)?.as_bytes()?)?;
    let collations = oid_vector(row.need(part::PARTCOLLATION)?.as_bytes()?)?;
    let mut exprs = match row.get(part::PARTEXPRS) {
        Some(text) => tree::<Vec<Node>>(text)?,
        None => Vec::new(),
    }
    .into_iter();
    let table = s.relation(relation)?;
    let (mut columns, mut support) = (Vec::new(), Vec::new());
    for ((attribute, class), collation) in attributes.into_iter().zip(classes).zip(collations) {
        let operators = s.lookup(CacheId::Claoid, &[class.into()])?.ok_or_else(|| {
            SqlError::internal(format!("cache lookup failed for opclass {class}"))
        })?;
        let family = operators.oid(pg_opclass::OPCFAMILY)?;
        let input_type = operators.oid(pg_opclass::OPCINTYPE)?;
        let keys = [family.into(), input_type.into(), input_type.into(), number.into()];
        let Some(function) = s.lookup(CacheId::Amprocnum, &keys)? else {
            let class = operators.str(pg_opclass::OPCNAME)?.to_owned();
            let of = type_name(s, input_type);
            return Err(SqlError::new(
                states::INVALID_OBJECT_DEFINITION,
                format!(
                    "operator class \"{class}\" of access method {method_name} is missing support function {number} for type {of}"
                ),
            ));
        };
        let function = s.function(function.oid(teseladb_rel_core::ids::pg_amproc::AMPROC)?)?;
        let (expr, typed) = if attribute != 0 {
            let column = table.desc.attribute(attribute).ok_or_else(|| {
                SqlError::internal(format!(
                    "cache lookup failed for attribute {attribute} of relation {relation}"
                ))
            })?;
            let typed = Typed {
                oid: column.type_oid,
                modifier: column.type_mod,
                collation: column.collation,
            };
            (None, typed)
        } else {
            let expr = exprs.next().ok_or_else(wrong_expressions)?;
            let typed = describe(s, &expr)?;
            (Some(expr), typed)
        };
        columns.push(KeyColumn { attribute, expr, class, family, input_type, collation, typed });
        support.push(Support { function, collation });
    }
    Ok(PartitionKey { relation, strategy, columns, support })
}

fn wrong_expressions() -> SqlError {
    SqlError::internal("wrong number of partition key expressions")
}

/// The numbers of an `int2vector`.
fn attribute_numbers(row: &Row, column: i16) -> SqlResult<Vec<i16>> {
    use teseladb_rel_core::array::Array;
    use teseladb_rel_core::relation::ElementLayout;
    let layout = ElementLayout::builtin(teseladb_rel_core::ids::pg_type::INT2OID)
        .ok_or_else(|| SqlError::internal("the layout of int2 is missing"))?;
    let array = Array::from_datum(row.need(column)?, layout)?;
    array.values.into_iter().flatten().map(|v| v.as_i16()).collect()
}

fn tree<T: crate::Text>(text: &Datum) -> SqlResult<T> {
    from_text(text.as_str()?).map_err(|e| SqlError::internal(e.to_string()))
}

/// The definition of the bounds of a partition, `None` for a relation that has none.
pub fn partition_bound(
    s: &mut Session,
    relation: Oid,
) -> SqlResult<Option<Rc<PartitionBoundSpec>>> {
    let row = class_row(s, relation)?;
    let Some(text) = row.get(pg_class::RELPARTBOUND) else { return Ok(None) };
    match tree::<Node>(text)? {
        Node::PartitionBoundSpec(spec) => Ok(Some(Rc::new(*spec))),
        _ => Err(SqlError::internal(format!("invalid relpartbound for relation {relation}"))),
    }
}

/// Whether the snapshot in use sees that a partition is being taken out by a concurrent `DETACH`. One that does not goes on
/// reading the partition; without a snapshot nothing is seen.
pub fn detach_is_seen(s: &mut Session, partition: Oid) -> SqlResult<bool> {
    if s.txn().active_snapshot(s).is_err() {
        return Ok(false);
    }
    let relation = s.relation(pg_inherits::INHERITS_RELATION_ID)?;
    let key = ScanKey {
        column: 1,
        strategy: EQUAL,
        subtype: OIDOID,
        collation: Oid::INVALID,
        function: Oid::INVALID,
        argument: Some(partition.into()),
        any_of: false,
    };
    let index = Some(pg_inherits::INHERITS_RELID_SEQNO_INDEX_ID);
    let spec = ScanSpec { index, keys: vec![key], ..ScanSpec::default() };
    let mut scan = s.store().scan(s, &relation, spec)?;
    while let Some(found) = scan.next(s, Direction::Forward)? {
        if found.row.bool(pg_inherits::INHDETACHPENDING)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The partitions of a table. Those a concurrent `DETACH` is taking out are left out with `omit_detached` once the snapshot
/// in use sees it.
pub fn partition_desc(
    s: &mut Session,
    relation: Oid,
    omit_detached: bool,
) -> SqlResult<Rc<PartitionDesc>> {
    if let Some(desc) = known(s).descs.get(&(relation, omit_detached)) {
        return Ok(desc.clone());
    }
    let mut lasts = true;
    let desc = Rc::new(read_desc(s, relation, omit_detached, &mut lasts)?);
    if lasts {
        known(s).descs.insert((relation, omit_detached), desc.clone());
    }
    Ok(desc)
}

/// `lasts` is left false when the answer is only that of the snapshot in use.
fn read_desc(
    s: &mut Session,
    relation: Oid,
    omit_detached: bool,
    lasts: &mut bool,
) -> SqlResult<PartitionDesc> {
    let key = need_partition_key(s, relation)?;
    let filter = [(pg_inherits::INHPARENT, relation.into())];
    let children = s.catalog().scan(s, pg_inherits::INHERITS_RELATION_ID, &filter)?;
    let mut oids = Vec::with_capacity(children.len());
    for child in children {
        let oid = child.oid(pg_inherits::INHRELID)?;
        if omit_detached && child.bool(pg_inherits::INHDETACHPENDING)? {
            *lasts = false;
            if detach_is_seen(s, oid)? {
                continue;
            }
        }
        oids.push(oid);
    }
    oids.sort_unstable();
    if oids.is_empty() {
        let last = Cell::default();
        return Ok(PartitionDesc { oids, is_leaf: Vec::new(), bounds: None, last });
    }
    let mut specs = Vec::with_capacity(oids.len());
    for oid in &oids {
        let spec = partition_bound(s, *oid)?.ok_or_else(|| {
            SqlError::internal(format!("missing relpartbound for relation {oid}"))
        })?;
        if spec.is_default {
            let default = default_partition(s, relation)?;
            if default != *oid {
                let text = format!("expected partdefid {oid}, but got {default}");
                return Err(SqlError::internal(text));
            }
        }
        specs.push(spec);
    }
    let (bounds, places) = PartitionBounds::new(s, &key, &specs)?;
    let mut ordered = vec![Oid::INVALID; oids.len()];
    let mut is_leaf = vec![false; oids.len()];
    for (oid, place) in oids.iter().zip(places) {
        ordered[place] = *oid;
        let kind = class_row(s, *oid)?.char(pg_class::RELKIND)?;
        is_leaf[place] = kind != pg_class::RELKIND_PARTITIONED_TABLE;
    }
    Ok(PartitionDesc { oids: ordered, is_leaf, bounds: Some(bounds), last: Cell::default() })
}

/// The default partition of a table, 0 without one.
pub fn default_partition(s: &mut Session, relation: Oid) -> SqlResult<Oid> {
    let row = s.lookup(CacheId::Partrelid, &[relation.into()])?;
    row.map_or(Ok(Oid::INVALID), |row| row.oid(part::PARTDEFID))
}

/// The parent of a partition and whether it is being detached; `None` without a parent.
fn parent_row(s: &mut Session, relation: Oid) -> SqlResult<Option<(Oid, bool)>> {
    let filter = [(pg_inherits::INHRELID, relation.into()), (pg_inherits::INHSEQNO, 1i32.into())];
    let rows = s.catalog().scan(s, pg_inherits::INHERITS_RELATION_ID, &filter)?;
    let Some(row) = rows.first() else { return Ok(None) };
    Ok(Some((row.oid(pg_inherits::INHPARENT)?, row.bool(pg_inherits::INHDETACHPENDING)?)))
}

/// The parent of a partition.
pub fn partition_parent(s: &mut Session, relation: Oid, even_if_detached: bool) -> SqlResult<Oid> {
    match parent_row(s, relation)? {
        Some((_, true)) if !even_if_detached => Err(SqlError::internal(format!(
            "relation {relation} has no parent because it's being detached"
        ))),
        Some((parent, _)) => Ok(parent),
        None => Err(SqlError::internal(format!(
            "could not find tuple for parent of relation {relation}"
        ))),
    }
}

/// The parent of a partition, the parent of that one and so on, up to the table that is not a partition.
pub fn partition_ancestors(s: &mut Session, relation: Oid) -> SqlResult<Vec<Oid>> {
    let mut found = Vec::new();
    let mut at = relation;
    while let Some((parent, false)) = parent_row(s, at)? {
        found.push(parent);
        at = parent;
    }
    Ok(found)
}

impl PartitionDesc {
    /// The partition for a row whose key is this, by its place; `None` when no partition takes it.
    pub fn find(
        &self,
        s: &mut Session,
        key: &PartitionKey,
        values: &[Option<Datum>],
    ) -> SqlResult<Option<usize>> {
        let Some(bounds) = &self.bounds else { return Ok(None) };
        let by = &key.support;
        let (at, found) = match key.strategy {
            PARTITION_STRATEGY_HASH => {
                let hash = hash_values(s, by, values)?;
                return Ok(bounds.indexes[(hash % bounds.indexes.len() as u64) as usize]);
            }
            PARTITION_STRATEGY_LIST => {
                let Some(value) = &values[0] else {
                    return Ok(bounds.null_index.or(bounds.default_index));
                };
                if let Some(at) = self.repeated()
                    && compare_to_values(s, by, &bounds.datums[at], std::slice::from_ref(value))?
                        == 0
                {
                    return Ok(bounds.indexes[at]);
                }
                let (at, equal) = bounds.search_list(s, &by[0], value)?;
                (at, if equal { bounds.indexes[at as usize] } else { None })
            }
            _ => {
                // No range takes a null.
                let Some(values) = values.iter().cloned().collect::<Option<Vec<_>>>() else {
                    return Ok(bounds.default_index);
                };
                if let Some(at) = self.repeated() {
                    let lower = compare_to_values(s, by, &bounds.datums[at], &values)?;
                    if lower == 0
                        || lower < 0
                            && at + 1 < bounds.datums.len()
                            && compare_to_values(s, by, &bounds.datums[at + 1], &values)? > 0
                    {
                        return Ok(bounds.indexes[at + 1]);
                    }
                }
                let (at, _) = bounds.search_range(s, by, &values)?;
                (at, bounds.indexes[(at + 1) as usize])
            }
        };
        if found.is_none() {
            return Ok(bounds.default_index);
        }
        let (last, times) = self.last.get();
        let times = if last == at { times.saturating_add(1) } else { 1 };
        self.last.set((at, times));
        Ok(found)
    }

    /// The bound that found the last rows, when it has done so many times in a row.
    fn repeated(&self) -> Option<usize> {
        let (at, times) = self.last.get();
        (times >= CACHED_FIND_THRESHOLD).then_some(at as usize)
    }
}
