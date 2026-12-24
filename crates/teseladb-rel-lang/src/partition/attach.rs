//! Translated from `ATExecAttachPartition` of commands/tablecmds.c of the reference (see NOTICE): a table that becomes a
//! partition of another.

use teseladb_rel_catalog::forms::{Form, PgPublicationRel};
use teseladb_rel_catalog::inherit::{all_inheritors, default_partition, parents};
use teseladb_rel_catalog::lock::ACCESS_EXCLUSIVE;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::{pg_class, pg_inherits, pg_publication, pg_publication_rel};
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::partition::{bound_qual, partition_qual};
use teseladb_rel_nodes::{Node, PartitionBoundSpec, PartitionCmd, RangeVar};
use teseladb_rel_plan::util::const_fold::eval_const_expressions;
use teseladb_rel_plan::util::make::ands_explicit;

use super::contents::{Validation, default_constraint, map_to, validations};
use super::index::{attach_index, ensure_indexes};
use super::{check_new_bound, store_bound};
use crate::inheritance::{circular, create, incompatible_trigger};
use crate::links::Links;
use crate::tables::{TABLES, address, is_other_temp, open, permit};
use crate::trigger_ddl::clone_row_triggers;

fn wrong_kind(message: impl Into<String>) -> SqlError {
    SqlError::new(states::WRONG_OBJECT_TYPE, message)
}

/// `ATTACH PARTITION` for a partitioned table or index, with the bound as the analysis of the statement leaves it. Gives the new partition and the tables whose rows have to be read
/// to know that they are where they should.
pub fn attach(
    s: &mut Session,
    parent: Oid,
    command: &PartitionCmd,
    text: &str,
) -> SqlResult<(ObjectAddress, Vec<Validation>)> {
    let whole = s.relation(parent)?;
    let of = &whole.name;
    let refused = match (whole.kind, &command.bound) {
        (pg_class::RELKIND_PARTITIONED_TABLE | pg_class::RELKIND_PARTITIONED_INDEX, bound) => {
            let name = command.name.as_deref();
            let name = name.ok_or_else(|| SqlError::internal("a partition has no name"))?;
            match (whole.kind == pg_class::RELKIND_PARTITIONED_TABLE, bound) {
                (true, Some(spec)) => return attach_table(s, parent, name, spec, text),
                (true, None) => return Err(SqlError::internal("a partition has no bound")),
                (false, None) => return Ok((attach_index(s, parent, name)?, Vec::new())),
                (false, Some(_)) => format!("\"{of}\" is not a partitioned table"),
            }
        }
        (pg_class::RELKIND_RELATION, _) => format!("table \"{of}\" is not partitioned"),
        (pg_class::RELKIND_INDEX, _) => format!("index \"{of}\" is not partitioned"),
        _ => {
            let message = format!("\"{of}\" is not a partitioned table or index");
            return Err(SqlError::internal(message));
        }
    };
    Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, refused))
}

fn attach_table(
    s: &mut Session,
    parent: Oid,
    name: &RangeVar,
    spec: &PartitionBoundSpec,
    text: &str,
) -> SqlResult<(ObjectAddress, Vec<Validation>)> {
    let whole = s.relation(parent)?;
    let default = default_partition(s, parent)?;
    if default.is_valid() {
        s.txn().lock_table(s, default, ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
    }
    let table = open(s, name, ACCESS_EXCLUSIVE)?;
    check_table(s, &whole, &table)?;
    check_columns(s, &whole, &table)?;
    if let Some(trigger) = incompatible_trigger(s, table.oid)? {
        let message = format!(
            "trigger \"{trigger}\" prevents table \"{}\" from becoming a partition",
            table.name
        );
        let detail = "ROW triggers with transition tables are not supported on partitions.";
        return Err(SqlError::unsupported(message).detail(detail));
    }
    check_new_bound(s, &table.name, parent, spec, text)?;

    create(s, &table, &whole, true)?;
    store_bound(s, table.oid, parent, spec)?;
    ensure_indexes(s, parent, table.oid)?;
    clone_row_triggers(s, parent, table.oid)?;
    let clone = s.slot::<Links>().clone_foreign_keys;
    clone(s, parent, table.oid)?;

    let mut pending = Vec::new();
    let own = bound_qual(s, parent, spec)?;
    let mut all = own.clone();
    all.extend(partition_qual(s, parent)?.iter().cloned());
    if !all.is_empty() {
        let all = eval_const_expressions(s, None, None, Node::List(all))?;
        let Node::List(all) = all else {
            return Err(SqlError::internal("a list of conditions became something else"));
        };
        let all = map_to(s, vec![ands_explicit(all)], table.oid, parent)?;
        validations(s, table.oid, all, false, &mut pending)?;
    }
    if default.is_valid() {
        let others = default_constraint(s, own)?;
        let others = map_to(s, others, default, parent)?;
        validations(s, default, others, true, &mut pending)?;
    }
    Ok((address(table.oid), pending))
}

/// The publications that say they are not of a table.
fn refuse_excluded(s: &mut Session, table: &Relation) -> SqlResult<()> {
    let filter = [(pg_publication_rel::PRRELID, table.oid.into())];
    let mut found = Vec::new();
    for row in s.catalog().scan(s, PgPublicationRel::CATALOG, &filter)? {
        let row = PgPublicationRel::of(&row)?;
        if row.prexcept {
            found.push(row.prpubid);
        }
    }
    if found.is_empty() {
        return Ok(());
    }
    found.sort_unstable();
    let mut names = Vec::with_capacity(found.len());
    for oid in &found {
        let row = s.need(CacheId::Publicationoid, &[(*oid).into()])?;
        names.push(format!("\"{}\"", row.str(pg_publication::PUBNAME)?));
    }
    let noun = if names.len() == 1 { "publication" } else { "publications" };
    let message = format!(
        "cannot attach table \"{}\" as partition because it is referenced in {noun} {} EXCEPT clause",
        table.name,
        names.join(", ")
    );
    Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message)
        .detail("The publication EXCEPT clause cannot contain tables that are partitions.")
        .hint("Change the publication's EXCEPT clause using ALTER PUBLICATION ... SET ALL TABLES."))
}

fn check_table(s: &mut Session, whole: &Relation, table: &Relation) -> SqlResult<()> {
    permit(s, "ATTACH PARTITION", table, &TABLES)?;
    if table.row.bool(pg_class::RELISPARTITION)? {
        return Err(wrong_kind(format!("\"{}\" is already a partition", table.name)));
    }
    if table.row.oid(pg_class::RELOFTYPE)?.is_valid() {
        return Err(wrong_kind("cannot attach a typed table as partition"));
    }
    refuse_excluded(s, table)?;
    if !parents(s, table.oid)?.is_empty() {
        return Err(wrong_kind("cannot attach inheritance child as partition"));
    }
    let filter = [(pg_inherits::INHPARENT, table.oid.into())];
    let children = s.catalog().scan(s, pg_inherits::INHERITS_RELATION_ID, &filter)?;
    if !children.is_empty() && table.kind == pg_class::RELKIND_RELATION {
        return Err(wrong_kind("cannot attach inheritance parent as partition"));
    }
    if all_inheritors(s, table.oid, ACCESS_EXCLUSIVE)?.iter().any(|c| c.0 == whole.oid) {
        return Err(circular(&whole.name, &table.name));
    }
    let temp = pg_class::RELPERSISTENCE_TEMP;
    let (one, other) = match (table.persistence == temp, whole.persistence == temp) {
        (true, false) => ("temporary", "permanent"),
        (false, true) => ("permanent", "temporary"),
        _ => {
            if is_other_temp(s, whole)? {
                return Err(wrong_kind(
                    "cannot attach as partition of temporary relation of another session",
                ));
            }
            if is_other_temp(s, table)? {
                return Err(wrong_kind(
                    "cannot attach temporary relation of another session as partition",
                ));
            }
            return Ok(());
        }
    };
    Err(wrong_kind(format!(
        "cannot attach a {one} relation as partition of {other} relation \"{}\"",
        whole.name
    )))
}

/// A partition has no column that its table does not have.
fn check_columns(s: &mut Session, whole: &Relation, table: &Relation) -> SqlResult<()> {
    for column in table.desc.attributes.iter().filter(|c| !c.dropped) {
        let (name, of) = (&column.name, &table.name);
        if column.identity != 0 {
            let message =
                format!("table \"{of}\" being attached contains an identity column \"{name}\"");
            return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message)
                .detail("The new partition may not contain an identity column."));
        }
        if s.lookup(CacheId::Attname, &[whole.oid.into(), name.as_ref().into()])?.is_none() {
            let message = format!(
                "table \"{of}\" contains column \"{name}\" not found in parent \"{}\"",
                whole.name
            );
            return Err(SqlError::new(states::DATATYPE_MISMATCH, message)
                .detail("The new partition may contain only the columns present in parent."));
        }
    }
    Ok(())
}
