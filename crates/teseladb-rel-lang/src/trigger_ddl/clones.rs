//! Translated from `CloneRowTriggersToPartition` and `DropClonedTriggersFromPartition` of commands/tablecmds.c of the
//! reference (see NOTICE): the triggers of a partitioned table in a table that becomes its partition, or stops being it.

use teseladb_rel_catalog::dependency::{
    Deletion, DependencyType, delete_records_of_class, drop_objects,
};
use teseladb_rel_catalog::forms::{Form, PgTrigger};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::ids::pg_trigger::{
    TRIGGER_TYPE_BEFORE, TRIGGER_TYPE_DELETE, TRIGGER_TYPE_INSERT, TRIGGER_TYPE_INSTEAD,
    TRIGGER_TYPE_TRUNCATE, TRIGGER_TYPE_UPDATE,
};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{CreateTrigStmt, Node, from_text};

use super::create::map_condition;
use super::{Firing, Kind, create, triggers};

const TIMING: i32 = TRIGGER_TYPE_BEFORE | TRIGGER_TYPE_INSTEAD;
const EVENTS: i32 =
    TRIGGER_TYPE_INSERT | TRIGGER_TYPE_DELETE | TRIGGER_TYPE_UPDATE | TRIGGER_TYPE_TRUNCATE;

/// Makes in a partition the triggers for each row of its table.
pub fn clone_row_triggers(s: &mut Session, whole: Oid, partition: Oid) -> SqlResult<()> {
    let (whole, table) = (s.relation(whole)?, s.relation(partition)?);
    for trigger in triggers(s, whole.oid)? {
        let kind = Kind(i32::from(trigger.tgtype));
        if !kind.row() || trigger.tgisinternal {
            continue;
        }
        if kind.instead() {
            let message = format!("unexpected trigger \"{}\" found", trigger.tgname);
            return Err(SqlError::internal(message));
        }
        let mut condition = match &trigger.tgqual {
            Some(text) => {
                let node = from_text::<Node>(text);
                Some(node.map_err(|e| SqlError::internal(e.to_string()))?)
            }
            None => None,
        };
        if let Some(condition) = &mut condition {
            map_condition(s, condition, &table, &whole)?;
        }
        let columns = trigger.tgattr.0.iter().filter_map(|n| whole.desc.attribute(*n));
        let stmt = CreateTrigStmt {
            isconstraint: trigger.tgconstraint.is_valid(),
            trigname: Some(trigger.tgname.clone()),
            args: arguments(&trigger)?.into_iter().map(Node::string).collect(),
            row: true,
            timing: (kind.0 & TIMING) as i16,
            events: (kind.0 & EVENTS) as i16,
            columns: columns.map(|c| Node::string(c.name.to_string())).collect(),
            deferrable: trigger.tgdeferrable,
            initdeferred: trigger.tginitdeferred,
            ..CreateTrigStmt::default()
        };
        let with = Firing {
            relation: partition,
            other: trigger.tgconstrrelid,
            function: trigger.tgfoid,
            parent: trigger.oid,
            condition,
            in_partition: true,
            enabled: trigger.tgenabled,
            ..Firing::default()
        };
        create(s, &stmt, "", &with)?;
    }
    Ok(())
}

/// The arguments of a trigger, from its row.
fn arguments(trigger: &PgTrigger) -> SqlResult<Vec<String>> {
    let Some(value) = &trigger.tgargs else { return Ok(Vec::new()) };
    let bytes = value.as_bytes()?;
    let parts = bytes.split(|b| *b == 0).take(trigger.tgnargs.max(0) as usize);
    Ok(parts.map(|p| String::from_utf8_lossy(p).into_owned()).collect())
}

/// Takes from a table that was a partition the triggers it had from its table.
pub fn drop_cloned_triggers(s: &mut Session, partition: Oid) -> SqlResult<()> {
    let catalog = PgTrigger::CATALOG;
    let mut objects = Vec::new();
    for trigger in triggers(s, partition)? {
        // Those of the foreign keys go with them.
        if !trigger.tgparentid.is_valid() || trigger.tgconstrrelid.is_valid() {
            continue;
        }
        let how = DependencyType::PartitionPrimary;
        delete_records_of_class(s, catalog, trigger.oid, catalog, how)?;
        let how = DependencyType::PartitionSecondary;
        delete_records_of_class(s, catalog, trigger.oid, pg_class::RELATION_RELATION_ID, how)?;
        objects.push(ObjectAddress::new(catalog, trigger.oid));
    }
    increment(s)?;
    drop_objects(s, &objects, Deletion { internal: true, ..Deletion::default() })
}
