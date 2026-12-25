//! Translated from `ExecuteTruncate` of commands/tablecmds.c and `heap_truncate` of catalog/heap.c of the reference (see
//! NOTICE): the tables that are left empty.

use std::rc::Rc;

use teseladb_rel_catalog::acl::{
    AclResult, class_check, denied, owner_check, relation_kind, require,
};
use teseladb_rel_catalog::dependency::owned_sequences;
use teseladb_rel_catalog::foreign::{self, handler_of_server, handler_of_table};
use teseladb_rel_catalog::forms::{Form, PgClass, PgConstraint, PgTrigger};
use teseladb_rel_catalog::inherit::all_inheritors;
use teseladb_rel_catalog::lsyscache::get_rel_name;
use teseladb_rel_catalog::namespace::{Lookup, is_other_temp_namespace, range_var_relid};
use teseladb_rel_catalog::{increment, is_system_class, lock};
use teseladb_rel_core::ids::pg_class::*;
use teseladb_rel_core::ids::pg_constraint::{CONFRELID, CONSTRAINT_FOREIGN, CONTYPE};
use teseladb_rel_core::ids::pg_trigger::{TGRELID, TRIGGER_TYPE_TRUNCATE};
use teseladb_rel_core::services::{Built, WaitPolicy};
use teseladb_rel_core::table_use::check_not_in_use;
use teseladb_rel_core::{HashSet, Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::foreign_import::TableTruncates;
use teseladb_rel_nodes::{ACL_TRUNCATE, DropBehavior, Node, ObjectType, RangeVar, TruncateStmt};

use crate::index::note_built;
use crate::links::Links;
use crate::rows::{class, constraint, forms, save};
use crate::sequence;

/// `TRUNCATE`.
pub fn truncate(s: &mut Session, stmt: &TruncateStmt) -> SqlResult<()> {
    let mut tables: Vec<Oid> = Vec::new();
    for node in &stmt.relations {
        let Node::RangeVar(name) = node else {
            return Err(SqlError::internal(format!("unrecognized node type: {}", node.tag())));
        };
        add_named(s, name, &mut tables)?;
    }
    truncate_tables(s, tables, stmt.behavior, stmt.restart_seqs)
}

fn add_named(s: &mut Session, name: &RangeVar, tables: &mut Vec<Oid>) -> SqlResult<()> {
    let mut check = |s: &mut Session, _: &RangeVar, found: Oid, _: Oid| {
        if !found.is_valid() {
            return Ok(());
        }
        let form = class(s, found)?;
        check_kind(s, &form)?;
        check_allowed(s, &form)
    };
    let how = Lookup { lock: lock::ACCESS_EXCLUSIVE, ..Lookup::default() };
    let table = range_var_relid(s, name, how, Some(&mut check))?;
    if tables.contains(&table) {
        return Ok(());
    }
    let form = class(s, table)?;
    check_activity(s, &form)?;
    tables.push(table);
    if !name.inh {
        if form.relkind == RELKIND_PARTITIONED_TABLE {
            let text = "cannot truncate only a partitioned table";
            return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text).hint(
                "Do not specify the ONLY keyword, or use TRUNCATE ONLY on the partitions directly.",
            ));
        }
        return Ok(());
    }
    for (child, _) in all_inheritors(s, table, lock::ACCESS_EXCLUSIVE)? {
        if tables.contains(&child) {
            continue;
        }
        let form = class(s, child)?;
        // Those of other sessions stay as they are. The user may have no right on the children: that on the parent is enough.
        if is_other_temp(s, &form)? {
            s.txn().unlock_table(s, child, lock::ACCESS_EXCLUSIVE);
            continue;
        }
        check_kind(s, &form)?;
        check_activity(s, &form)?;
        tables.push(child);
    }
    Ok(())
}

fn is_other_temp(s: &mut Session, form: &PgClass) -> SqlResult<bool> {
    Ok(form.relpersistence == RELPERSISTENCE_TEMP && is_other_temp_namespace(s, form.relnamespace)?)
}

fn check_kind(s: &mut Session, form: &PgClass) -> SqlResult<()> {
    let name = &form.relname;
    if form.relkind == RELKIND_FOREIGN_TABLE {
        let handler = handler_of_table(s, form.oid)?;
        if s.slot::<TableTruncates>().of(&handler).is_none() {
            let text = format!("cannot truncate foreign table \"{name}\"");
            return Err(SqlError::unsupported(text));
        }
    } else if form.relkind != RELKIND_RELATION && form.relkind != RELKIND_PARTITIONED_TABLE {
        let text = format!("\"{name}\" is not a table");
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    if is_system_class(form) && !s.guc.on("allow_system_table_mods", false) {
        let text = format!("permission denied: \"{name}\" is a system catalog");
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text));
    }
    Ok(())
}

fn check_allowed(s: &mut Session, form: &PgClass) -> SqlResult<()> {
    let user = s.user;
    let result = class_check(s, form.oid, user, ACL_TRUNCATE)?;
    require(result, relation_kind(form.relkind), &form.relname)
}

fn check_activity(s: &mut Session, form: &PgClass) -> SqlResult<()> {
    if is_other_temp(s, form)? {
        let text = "cannot truncate temporary tables of other sessions";
        return Err(SqlError::unsupported(text));
    }
    check_not_in_use(s, form.oid, &form.relname, "TRUNCATE")
}

/// Leaves some tables empty, and with `CASCADE` those that point to them too.
pub fn truncate_tables(
    s: &mut Session,
    mut tables: Vec<Oid>,
    behavior: DropBehavior,
    restart_sequences: bool,
) -> SqlResult<()> {
    if behavior == DropBehavior::DropCascade {
        loop {
            let more = referencing(s, &tables)?;
            if more.is_empty() {
                break;
            }
            for table in more {
                s.txn().lock_table(s, table, lock::ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
                let form = class(s, table)?;
                let text = format!("truncate cascades to table \"{}\"", form.relname);
                s.notice(SqlError::notice(text));
                check_kind(s, &form)?;
                check_allowed(s, &form)?;
                check_activity(s, &form)?;
                tables.push(table);
            }
        }
    } else {
        check_foreign_keys(s, &tables, false)?;
    }
    let sequences = if restart_sequences { sequences_of(s, &tables)? } else { Vec::new() };
    let with_triggers = with_triggers(s, &tables)?;
    let mut work = |s: &mut Session| {
        let mut foreign: Vec<(Oid, Vec<Rc<Relation>>)> = Vec::new();
        for table in &tables {
            let relation = s.relation(*table)?;
            if relation.kind != RELKIND_FOREIGN_TABLE {
                empty(s, *table)?;
                continue;
            }
            let server = foreign::table(s, *table)?.server;
            match foreign.iter_mut().find(|(of, _)| *of == server) {
                Some((_, tables)) => tables.push(relation),
                None => foreign.push((server, vec![relation])),
            }
        }
        // Each server empties all of its tables at once.
        for (server, tables) in &foreign {
            let handler = handler_of_server(s, *server)?;
            let truncate = s.slot::<TableTruncates>().of(&handler);
            let truncate = truncate
                .ok_or_else(|| SqlError::internal(format!("\"{handler}\" cannot truncate")))?;
            truncate(s, tables, behavior, restart_sequences)?;
        }
        for sequence in &sequences {
            sequence::reset(s, *sequence)?;
        }
        Ok(())
    };
    if with_triggers.is_empty() {
        return work(s);
    }
    let fire = s.slot::<Links>().truncate_triggers;
    fire(s, &with_triggers, &mut work)
}

fn sequences_of(s: &mut Session, tables: &[Oid]) -> SqlResult<Vec<Oid>> {
    let user = s.user;
    let mut out = Vec::new();
    for table in tables {
        for sequence in owned_sequences(s, *table, None, None)? {
            s.txn().lock_table(s, sequence, lock::ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
            if !owner_check(s, PgClass::CATALOG, sequence, user)? {
                let name = get_rel_name(s, sequence)?.unwrap_or_default();
                return Err(denied(AclResult::NotOwner, ObjectType::ObjectSequence, &name));
            }
            out.push(sequence);
        }
    }
    Ok(out)
}

/// The tables with some trigger for this command.
fn with_triggers(s: &mut Session, tables: &[Oid]) -> SqlResult<Vec<Rc<Relation>>> {
    let mut out = Vec::new();
    for table in tables {
        if !class(s, *table)?.relhastriggers {
            continue;
        }
        let found = forms::<PgTrigger>(s, &[(TGRELID, (*table).into())])?;
        if found.iter().any(|t| i32::from(t.tgtype) & TRIGGER_TYPE_TRUNCATE != 0) {
            out.push(s.relation(*table)?);
        }
    }
    Ok(out)
}

/// Takes the rows of a table and of its indexes away. It asks nothing. `None` for a table without rows of its own.
fn take_rows(s: &mut Session, table: Oid) -> SqlResult<Option<Rc<Relation>>> {
    s.txn().lock_table(s, table, lock::ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
    let relation = s.relation(table)?;
    if relation.kind == RELKIND_PARTITIONED_TABLE {
        return Ok(None);
    }
    s.store().truncate(s, &relation)?;
    increment(s)?;
    Ok(Some(relation))
}

/// `heap_truncate` for a table: what was known of its size stays, except that its indexes are counted again.
pub(super) fn empty_at_commit(s: &mut Session, table: Oid) -> SqlResult<()> {
    let Some(relation) = take_rows(s, table)? else { return Ok(()) };
    for index in &relation.indexes {
        note_built(s, (table, *index), Some(Built { table: 0, index: 0 }))?;
    }
    Ok(())
}

/// Leaves a table empty, with its indexes. It asks nothing.
fn empty(s: &mut Session, table: Oid) -> SqlResult<()> {
    let relation = s.relation(table)?;
    // One that goes with the transaction is emptied where it is, as at a commit.
    if relation.kind != RELKIND_PARTITIONED_TABLE && s.store().is_new(s, &relation)? {
        return empty_at_commit(s, table);
    }
    let Some(relation) = take_rows(s, table)? else { return Ok(()) };
    for emptied in std::iter::once(&table).chain(&relation.indexes) {
        forget_size(s, *emptied)?;
    }
    Ok(())
}

/// What was known of the size of a relation is no longer so: it has a new storage.
fn forget_size(s: &mut Session, relation: Oid) -> SqlResult<()> {
    let mut form = class(s, relation)?;
    if (form.relpages, form.reltuples, form.relallvisible) == (0, -1.0, 0) {
        return Ok(());
    }
    (form.relpages, form.reltuples, form.relallvisible) = (0, -1.0, 0);
    save(s, &form)
}

/// Fails if a table that is not one of these has a foreign key to one of them. `at_commit` is for the message.
pub(super) fn check_foreign_keys(
    s: &mut Session,
    tables: &[Oid],
    at_commit: bool,
) -> SqlResult<()> {
    let mut asked = Vec::new();
    for table in tables {
        let form = class(s, *table)?;
        if form.relhastriggers || form.relkind == RELKIND_PARTITIONED_TABLE {
            asked.push(*table);
        }
    }
    if asked.is_empty() || referencing(s, &asked)?.is_empty() {
        return Ok(());
    }
    // Once more, one by one, to say which is which.
    for table in &asked {
        let others = referencing(s, &[*table])?;
        let Some(other) = others.iter().find(|o| !asked.contains(o)) else { continue };
        let name = get_rel_name(s, *table)?.unwrap_or_default();
        let other = get_rel_name(s, *other)?.unwrap_or_default();
        if at_commit {
            let text = "unsupported ON COMMIT and foreign key combination";
            return Err(SqlError::unsupported(text).detail(format!(
                "Table \"{other}\" references \"{name}\", but they do not have the same ON COMMIT setting."
            )));
        }
        let text = "cannot truncate a table referenced in a foreign key constraint";
        return Err(SqlError::unsupported(text)
            .detail(format!("Table \"{other}\" references \"{name}\"."))
            .hint(format!(
                "Truncate table \"{other}\" at the same time, or use TRUNCATE ... CASCADE."
            )));
    }
    Ok(())
}

/// The tables, other than these, with a foreign key to one of them, in the order of their identifiers. One whose key comes
/// from that of a partitioned table points to all of the partitions of the table that key is to.
fn referencing(s: &mut Session, tables: &[Oid]) -> SqlResult<Vec<Oid>> {
    let mut pointed: Vec<Oid> = tables.to_vec();
    let mut out: Vec<Oid> = Vec::new();
    let mut parents: HashSet<Oid> = HashSet::default();
    let mut next = 0;
    while let Some(table) = pointed.get(next).copied() {
        next += 1;
        let filter = [(CONFRELID, table.into()), (CONTYPE, CONSTRAINT_FOREIGN.into())];
        for form in forms::<PgConstraint>(s, &filter)? {
            if !tables.contains(&form.conrelid) {
                out.push(form.conrelid);
            }
            let mut parent = form.conparentid;
            while parent.is_valid() && parents.insert(parent) {
                let above = constraint(s, parent)?;
                parent = above.conparentid;
                if !parent.is_valid() && !pointed.contains(&above.confrelid) {
                    pointed.push(above.confrelid);
                }
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}
