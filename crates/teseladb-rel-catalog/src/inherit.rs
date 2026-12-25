//! Translated from catalog/pg_inherits.c and catalog/partition.c of the reference (see NOTICE): the tables made from others
//! and the partitions.

use teseladb_rel_core::ids::{pg_class, pg_inherits as inh, pg_partitioned_table as part};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Datum, HashMap, HashSet, Oid, Session, SqlError, SqlResult};
use teseladb_rel_core::{result_type, states};
use teseladb_rel_nodes::partition::detach_is_seen;

use crate::forms::{Form, PgInherits, PgPartitionedTable};
use crate::lsyscache::{get_class, get_rel_relispartition, get_typ_typrelid};

/// No lock at all, for those who have it already.
pub const NO_LOCK: i32 = 0;

fn rows(s: &mut Session, column: i16, value: Oid) -> SqlResult<Vec<PgInherits>> {
    let catalog = s.catalog();
    let found = catalog.scan(s, PgInherits::CATALOG, &[(column, value.into())])?;
    found.iter().map(|r| PgInherits::of(r)).collect()
}

/// Whether a relation has or had others made from it.
pub fn has_subclass(s: &mut Session, relation: Oid) -> SqlResult<bool> {
    match get_class(s, relation)? {
        Some(class) => Ok(class.relhassubclass),
        None => Err(SqlError::internal(format!("cache lookup failed for relation {relation}"))),
    }
}

/// Whether a relation is made from another.
pub fn has_superclass(s: &mut Session, relation: Oid) -> SqlResult<bool> {
    Ok(!rows(s, inh::INHRELID, relation)?.is_empty())
}

/// The parents of a relation, in their order.
pub fn parents(s: &mut Session, relation: Oid) -> SqlResult<Vec<PgInherits>> {
    let mut found = rows(s, inh::INHRELID, relation)?;
    found.sort_by_key(|r| r.inhseqno);
    Ok(found)
}

/// The relations made from another, by identifier, each locked in `mode`. A partition that is being detached is left out
/// if `omit_detached` and the snapshot in use sees it.
pub fn children(
    s: &mut Session,
    parent: Oid,
    omit_detached: bool,
    mode: i32,
) -> SqlResult<Vec<Oid>> {
    if !has_subclass(s, parent)? {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for row in rows(s, inh::INHPARENT, parent)? {
        if !(omit_detached && row.inhdetachpending && detach_is_seen(s, row.inhrelid)?) {
            found.push(row.inhrelid);
        }
    }
    found.sort_unstable();
    if mode == NO_LOCK {
        return Ok(found);
    }
    let txn = s.txn();
    let mut out = Vec::with_capacity(found.len());
    for child in found {
        txn.lock_table(s, child, mode, WaitPolicy::Block)?;
        // It may have been dropped while its lock was waited for.
        if get_class(s, child)?.is_some() {
            out.push(child);
        } else {
            txn.unlock_table(s, child, mode);
        }
    }
    Ok(out)
}

/// A relation and all those made from it at any depth, each once, with how many parents each has in this tree.
pub fn all_inheritors(s: &mut Session, root: Oid, mode: i32) -> SqlResult<Vec<(Oid, i32)>> {
    let mut out = vec![(root, 0)];
    let mut places: HashMap<Oid, usize> = HashMap::default();
    let mut next = 0;
    while let Some(&(current, _)) = out.get(next) {
        next += 1;
        s.check()?;
        for child in children(s, current, true, mode)? {
            let place = *places.entry(child).or_insert(out.len());
            match out.get_mut(place) {
                Some(known) => known.1 += 1,
                None => out.push((child, 1)),
            }
        }
    }
    Ok(out)
}

/// Whether the rows of a type are of a table made from that of another type, at any depth.
pub fn type_inherits_from(s: &mut Session, sub: Oid, base: Oid) -> SqlResult<bool> {
    let sub = result_type::base_type(s, sub)?;
    let (sub, base) = (get_typ_typrelid(s, sub)?, get_typ_typrelid(s, base)?);
    if !sub.is_valid() || !base.is_valid() || !has_subclass(s, base)? {
        return Ok(false);
    }
    let mut queue = vec![sub];
    let mut seen: HashSet<Oid> = HashSet::default();
    let mut next = 0;
    while let Some(&current) = queue.get(next) {
        next += 1;
        if !seen.insert(current) {
            continue;
        }
        for row in rows(s, inh::INHRELID, current)? {
            if row.inhparent == base {
                return Ok(true);
            }
            queue.push(row.inhparent);
        }
    }
    Ok(false)
}

/// Notes that a relation is made from another.
pub fn store(s: &mut Session, relation: Oid, parent: Oid, number: i32) -> SqlResult<()> {
    let row = PgInherits {
        inhrelid: relation,
        inhparent: parent,
        inhseqno: number,
        inhdetachpending: false,
    };
    s.catalog().insert(s, PgInherits::CATALOG, row.row())
}

/// Forgets that a relation is made from another, or from all of them, and says whether it was. `name` is for the errors
/// of a partition whose detachment is or is not halfway.
pub fn forget(
    s: &mut Session,
    relation: Oid,
    parent: Option<Oid>,
    expect_pending: bool,
    name: Option<&str>,
) -> SqlResult<bool> {
    let name = name.unwrap_or("unknown relation");
    let catalog = s.catalog();
    let mut found = false;
    for row in rows(s, inh::INHRELID, relation)? {
        if parent.is_some_and(|p| p != row.inhparent) {
            continue;
        }
        if row.inhdetachpending && !expect_pending {
            let text = format!("cannot detach partition \"{name}\"");
            return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text)
                .detail("The partition is being detached concurrently or has an unfinished detach.")
                .hint("Use ALTER TABLE ... DETACH PARTITION ... FINALIZE to complete the pending detach operation."));
        }
        if !row.inhdetachpending && expect_pending {
            let text = format!("cannot complete detaching partition \"{name}\"");
            return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text)
                .detail("There's no pending concurrent detach."));
        }
        catalog.delete(s, PgInherits::CATALOG, &row.row())?;
        found = true;
    }
    Ok(found)
}

/// Whether the detachment of a partition is halfway.
pub fn has_pending_detach(s: &mut Session, partition: Oid) -> SqlResult<bool> {
    match rows(s, inh::INHRELID, partition)?.first() {
        Some(row) => Ok(row.inhdetachpending),
        None => Err(SqlError::internal(format!("relation {partition} is not a partition"))),
    }
}

fn first_parent(s: &mut Session, relation: Oid) -> SqlResult<Option<PgInherits>> {
    Ok(rows(s, inh::INHRELID, relation)?.into_iter().find(|r| r.inhseqno == 1))
}

/// The partitioned table a partition is of.
pub fn partition_parent(s: &mut Session, relation: Oid, even_detached: bool) -> SqlResult<Oid> {
    match first_parent(s, relation)? {
        None => Err(SqlError::internal(format!(
            "could not find tuple for parent of relation {relation}"
        ))),
        Some(row) if row.inhdetachpending && !even_detached => Err(SqlError::internal(format!(
            "relation {relation} has no parent because it's being detached"
        ))),
        Some(row) => Ok(row.inhparent),
    }
}

/// The partitioned tables above a partition, from the nearest to the root. None for what is not a partition.
pub fn partition_ancestors(s: &mut Session, relation: Oid) -> SqlResult<Vec<Oid>> {
    let mut out = Vec::new();
    if !get_rel_relispartition(s, relation)? {
        return Ok(out);
    }
    let mut current = relation;
    while let Some(row) = first_parent(s, current)?.filter(|r| !r.inhdetachpending) {
        current = row.inhparent;
        out.push(current);
    }
    Ok(out)
}

/// The index of a partition that is a piece of an index of its partitioned table, or 0.
pub fn index_partition(s: &mut Session, partition: Oid, index: Oid) -> SqlResult<Oid> {
    for own in &s.relation(partition)?.indexes {
        if get_rel_relispartition(s, *own)? && partition_parent(s, *own, false)? == index {
            return Ok(*own);
        }
    }
    Ok(Oid::INVALID)
}

/// The default partition of a partitioned table, or 0.
pub fn default_partition(s: &mut Session, parent: Oid) -> SqlResult<Oid> {
    let row = s.lookup(CacheId::Partrelid, &[parent.into()])?;
    Ok(row.map(|r| r.oid(part::PARTDEFID)).transpose()?.unwrap_or_default())
}

/// Sets the default partition of a partitioned table.
pub fn set_default_partition(s: &mut Session, parent: Oid, partition: Oid) -> SqlResult<()> {
    let row = s.need(CacheId::Partrelid, &[parent.into()])?;
    let row = PgPartitionedTable { partdefid: partition, ..PgPartitionedTable::of(&row)? };
    s.catalog().update(s, PgPartitionedTable::CATALOG, row.row())
}

/// Notes in `pg_class` whether a relation has others made from it.
pub fn set_has_subclass(s: &mut Session, relation: Oid, has: bool) -> SqlResult<()> {
    let row = s.need(CacheId::Reloid, &[relation.into()])?;
    if row.bool(pg_class::RELHASSUBCLASS)? == has {
        return Ok(());
    }
    let mut row = (*row).clone();
    row.0[pg_class::RELHASSUBCLASS as usize - 1] = Some(Datum::Bool(has));
    s.catalog().update(s, pg_class::RELATION_RELATION_ID, row)
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::ids::pg_type::INT4OID;

    use super::*;
    use crate::testing::{kit, table};
    use crate::{increment, lock};

    fn family(s: &mut Session) -> [Oid; 4] {
        let made = ["p", "c1", "c2", "g"].map(|name| table(s, name, &[("x", INT4OID)]));
        let [p, c1, c2, g] = made;
        for (child, parent, number) in [(c2, p, 1), (c1, p, 1), (g, c1, 1), (g, c2, 2)] {
            store(s, child, parent, number).unwrap();
        }
        for parent in [p, c1, c2] {
            set_has_subclass(s, parent, true).unwrap();
        }
        increment(s).unwrap();
        made
    }

    #[test]
    fn each_relation_of_a_tree_is_there_once_with_its_parents_counted() {
        let mut kit = kit();
        let s = &mut kit.session;
        let [p, c1, c2, g] = family(s);
        assert_eq!(children(s, p, true, NO_LOCK).unwrap(), [c1, c2]);
        let all = all_inheritors(s, p, lock::ACCESS_SHARE).unwrap();
        assert_eq!(all, [(p, 0), (c1, 1), (c2, 1), (g, 2)]);
        assert!(has_superclass(s, g).unwrap() && !has_superclass(s, p).unwrap());
        let numbers: Vec<_> = parents(s, g).unwrap().iter().map(|r| r.inhparent).collect();
        assert_eq!(numbers, [c1, c2]);
    }

    #[test]
    fn a_relation_leaves_one_of_its_parents_or_all() {
        let mut kit = kit();
        let s = &mut kit.session;
        let [p, c1, _, g] = family(s);
        assert!(!forget(s, g, Some(p), false, None).unwrap());
        assert!(forget(s, g, Some(c1), false, None).unwrap());
        increment(s).unwrap();
        assert_eq!(parents(s, g).unwrap().len(), 1);
        let error = forget(s, g, None, true, Some("g")).unwrap_err();
        assert_eq!(error.message, "cannot complete detaching partition \"g\"");
        assert_eq!(error.fields.detail.as_deref(), Some("There's no pending concurrent detach."));
        assert!(!has_pending_detach(s, g).unwrap());
        assert!(partition_ancestors(s, g).unwrap().is_empty());
        let error = partition_parent(s, p, false).unwrap_err();
        assert_eq!(error.message, format!("could not find tuple for parent of relation {p}"));
    }
}
