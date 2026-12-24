//! The foreign keys of a table that starts or stops being a partition. Translated from `CloneForeignKeyConstraints` and
//! `DetachPartitionFinalize` of commands/tablecmds.c of the reference (see NOTICE).

use teseladb_rel_catalog::dependency::{
    Deletion, DependencyType, delete_records_of_class, drop_object,
};
use teseladb_rel_catalog::forms::{Form, PgConstraint};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::inherit::all_inheritors;
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::relcache::foreign_keys;
use teseladb_rel_core::ids::pg_class::{RELKIND_FOREIGN_TABLE, RELKIND_PARTITIONED_TABLE};
use teseladb_rel_core::trigger::KeySide;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_lang::tables::open_oid;
use teseladb_rel_lang::trigger_ddl::set_parent;
use teseladb_rel_nodes::partition::map_by_name;

use super::write::{
    Side, attach_one_of, no_foreign_tables, referenced, referencing, to_partition, triggers_of,
    write,
};
use super::{KeyCheck, pointing_to};
use crate::rows::constraint;
use crate::table::set_parent_constraint;

/// What a partition that is being attached leaves to look for: the command takes it out of here when the partition is in. In
/// a slot of the session, because another crate is between the two.
#[derive(Debug, Default)]
pub(crate) struct Waiting(pub Vec<KeyCheck>);

/// Fills the piece of the partitions that clones the keys.
pub(crate) fn queue_clones(s: &mut Session, parent: Oid, partition: Oid) -> SqlResult<()> {
    let mut found = Vec::new();
    clone_keys(s, &mut found, parent, partition)?;
    s.slot::<Waiting>().0.extend(found);
    Ok(())
}

/// Gives to a partition the keys of its table and those that point to it: `CloneForeignKeyConstraints`.
pub(crate) fn clone_keys(
    s: &mut Session,
    waiting: &mut Vec<KeyCheck>,
    parent: Oid,
    partition: Oid,
) -> SqlResult<()> {
    let (parent, partition) = (s.relation(parent)?, s.relation(partition)?);
    clone_own(s, waiting, &parent, &partition)?;
    clone_pointing(s, &parent, &partition)
}

/// Leaves out the keys that are copies of another in the list, which come with it.
fn first_ones(keys: Vec<PgConstraint>) -> Vec<PgConstraint> {
    let all: Vec<Oid> = keys.iter().map(|k| k.oid).collect();
    keys.into_iter().filter(|k| !all.contains(&k.conparentid)).collect()
}

fn clone_pointing(s: &mut Session, parent: &Relation, partition: &Relation) -> SqlResult<()> {
    for key in first_ones(pointing_to(s, parent.oid)?) {
        open_oid(s, key.conrelid, lock::SHARE_ROW_EXCLUSIVE)?;
        let own = to_partition(s, &key, parent, partition)?;
        let mut triggers = [Oid::INVALID; 2];
        if key.conenforced {
            triggers = triggers_of(s, &key, KeySide::Referenced)?;
        }
        let copy = write(s, &own, Side::Referenced, key.oid)?;
        referenced(s, &own, copy.oid, triggers)?;
    }
    Ok(())
}

fn clone_own(
    s: &mut Session,
    waiting: &mut Vec<KeyCheck>,
    parent: &Relation,
    partition: &Relation,
) -> SqlResult<()> {
    let keys = foreign_keys(s, parent.oid)?;
    if let Some(key) = keys.iter().find(|k| k.confrelid == partition.oid) {
        return Err(SqlError::unsupported(format!(
            "cannot attach table \"{}\" as a partition because it is referenced by foreign key \"{}\"",
            partition.name, key.conname
        )));
    }
    if keys.is_empty() {
        return Ok(());
    }
    if partition.kind == RELKIND_FOREIGN_TABLE {
        return Err(no_foreign_tables());
    }
    let map = map_by_name(s, &partition.desc, &parent.desc, false)?;
    for key in first_ones(keys) {
        let pk = open_oid(s, key.confrelid, lock::SHARE_ROW_EXCLUSIVE)?;
        if pk.kind == RELKIND_PARTITIONED_TABLE {
            all_inheritors(s, pk.oid, lock::SHARE_ROW_EXCLUSIVE)?;
        }
        let place = |c: &i16| map[*c as usize - 1];
        let conkey = key.conkey.as_ref().map(|k| k.iter().map(place).collect());
        let mut own = PgConstraint { conrelid: partition.oid, conkey, ..key.clone() };
        let mut triggers = [Oid::INVALID; 2];
        if key.conenforced {
            triggers = triggers_of(s, &key, KeySide::Referencing)?;
        }
        if attach_one_of(s, waiting, partition, key.oid, &own, triggers)? {
            continue;
        }
        let copy = write(s, &own, Side::Referencing, key.oid)?;
        // Those of the partitions of the partition take the name it got.
        own.conname = copy.conname;
        referencing(s, waiting, &own, copy.oid, true, lock::ACCESS_EXCLUSIVE, triggers)?;
    }
    Ok(())
}

/// Leaves a partition with keys of its own when it stops being one.
pub(crate) fn detach_keys(s: &mut Session, _parent: Oid, partition: Oid) -> SqlResult<()> {
    for key in first_ones(foreign_keys(s, partition)?) {
        if !key.conparentid.is_valid() {
            continue;
        }
        set_parent_constraint(s, key.oid, None, Oid::INVALID)?;
        if key.conenforced {
            for trigger in triggers_of(s, &key, KeySide::Referencing)? {
                set_parent(s, trigger, None)?;
            }
        }
        open_oid(s, key.confrelid, lock::SHARE_ROW_EXCLUSIVE)?;
        // The triggers of the table it points to were those of its parent.
        referenced(s, &key, key.oid, [Oid::INVALID; 2])?;
    }
    let catalog = PgConstraint::CATALOG;
    for key in pointing_to(s, partition)? {
        // One may have gone with another that was before it.
        if !key.conparentid.is_valid() || constraint(s, key.oid).is_err() {
            continue;
        }
        set_parent_constraint(s, key.oid, None, Oid::INVALID)?;
        delete_records_of_class(s, catalog, key.oid, catalog, DependencyType::Internal)?;
        increment(s)?;
        drop_object(s, ObjectAddress::new(catalog, key.oid), Deletion::default())?;
    }
    Ok(())
}
