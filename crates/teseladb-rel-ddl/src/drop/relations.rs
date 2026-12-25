//! Translated from RemoveRelations of commands/tablecmds.c of the reference (see NOTICE).

use teseladb_rel_catalog::acl::{AclResult, denied, owner_check, relation_kind};
use teseladb_rel_catalog::dependency::{Deletion, drop_objects};
use teseladb_rel_catalog::forms::{Form, PgClass, PgNamespace};
use teseladb_rel_catalog::inherit::{all_inheritors, partition_parent};
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::namespace::{
    Lookup, lookup_namespace_no_error, range_var, range_var_relid,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_class::*;
use teseladb_rel_core::ids::pg_index;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, SqlState, states};
use teseladb_rel_nodes::{DropBehavior, DropStmt, Node, ObjectType, RangeVar};

use super::behavior;
use crate::table::not_a_system_catalog;

/// What the messages call a kind of relation: with its article, without it, and the command that drops it.
struct Noun {
    article: &'static str,
    name: &'static str,
    command: &'static str,
    missing: SqlState,
}

fn noun(kind: u8) -> Option<Noun> {
    use states::{UNDEFINED_OBJECT as OBJECT, UNDEFINED_TABLE as TABLE};
    let (article, name, command, missing) = match kind {
        RELKIND_RELATION | RELKIND_PARTITIONED_TABLE => ("a", "table", "TABLE", TABLE),
        RELKIND_SEQUENCE => ("a", "sequence", "SEQUENCE", TABLE),
        RELKIND_VIEW => ("a", "view", "VIEW", TABLE),
        RELKIND_MATVIEW => ("a", "materialized view", "MATERIALIZED VIEW", TABLE),
        RELKIND_INDEX | RELKIND_PARTITIONED_INDEX => ("an", "index", "INDEX", OBJECT),
        RELKIND_COMPOSITE_TYPE => ("a", "type", "TYPE", OBJECT),
        RELKIND_FOREIGN_TABLE => ("a", "foreign table", "FOREIGN TABLE", OBJECT),
        _ => return None,
    };
    Some(Noun { article, name, command, missing })
}

/// What is known of the relation a name stands for, while its lock is waited for.
#[derive(Default)]
struct Seen {
    kind: u8,
    persistence: u8,
    table: Oid,
    parent: Oid,
}

pub(super) fn drop_relations(s: &mut Session, stmt: &DropStmt) -> SqlResult<()> {
    if stmt.concurrent {
        let refused = |what: &str| {
            Err(SqlError::unsupported(format!("DROP INDEX CONCURRENTLY does not support {what}")))
        };
        if stmt.objects.len() != 1 {
            return refused("dropping multiple objects");
        }
        if stmt.behavior == DropBehavior::DropCascade {
            return refused("CASCADE");
        }
    }
    let kind = match stmt.remove_type {
        ObjectType::ObjectTable => RELKIND_RELATION,
        ObjectType::ObjectIndex => RELKIND_INDEX,
        ObjectType::ObjectSequence => RELKIND_SEQUENCE,
        ObjectType::ObjectView => RELKIND_VIEW,
        ObjectType::ObjectMatview => RELKIND_MATVIEW,
        ObjectType::ObjectForeignTable => RELKIND_FOREIGN_TABLE,
        other => {
            let text = format!("unrecognized drop object type: {}", other as i32);
            return Err(SqlError::internal(text));
        }
    };
    let mode = if stmt.concurrent { lock::SHARE_UPDATE_EXCLUSIVE } else { lock::ACCESS_EXCLUSIVE };
    let mut how = behavior(stmt.behavior);
    let mut objects = Vec::new();
    for names in &stmt.objects {
        let Node::List(names) = names else {
            return Err(SqlError::internal("the name of a relation is not a list"));
        };
        let var = range_var(names)?;
        let mut seen = Seen::default();
        let lookup = Lookup { lock: mode, missing_ok: true, wait: WaitPolicy::Block };
        let mut check = |s: &mut Session, var: &RangeVar, found: Oid, old: Oid| {
            look(s, var, (found, old), (kind, mode), &mut seen)
        };
        let oid = range_var_relid(s, &var, lookup, Some(&mut check))?;
        if !oid.is_valid() {
            not_there(s, &var, kind, stmt.missing_ok)?;
            continue;
        }
        // An index nobody else sees goes at once.
        if stmt.concurrent && seen.persistence != RELPERSISTENCE_TEMP {
            how = Deletion { concurrently: true, ..how };
        }
        if seen.kind == RELKIND_PARTITIONED_INDEX {
            if how.concurrently {
                let name = var.relname.unwrap_or_default();
                let text = format!("cannot drop partitioned index \"{name}\" concurrently");
                return Err(SqlError::unsupported(text));
            }
            // The tables are locked before their indexes.
            all_inheritors(s, seen.table, mode)?;
        }
        objects.push(ObjectAddress::new(PgClass::CATALOG, oid));
    }
    drop_objects(s, &objects, how)
}

fn not_there(s: &mut Session, var: &RangeVar, kind: u8, missing_ok: bool) -> SqlResult<()> {
    if let Some(schema) = &var.schemaname
        && !lookup_namespace_no_error(s, schema)?.is_valid()
    {
        let text = format!("schema \"{schema}\" does not exist");
        if !missing_ok {
            return Err(SqlError::new(states::UNDEFINED_SCHEMA, text));
        }
        s.notice(SqlError::notice(format!("{text}, skipping")));
        return Ok(());
    }
    let name = var.relname.as_deref().unwrap_or_default();
    let noun = noun(kind).ok_or_else(|| SqlError::internal("a kind of relation has no name"))?;
    let text = format!("{} \"{name}\" does not exist", noun.name);
    if !missing_ok {
        return Err(SqlError::new(noun.missing, text));
    }
    s.notice(SqlError::notice(format!("{text}, skipping")));
    Ok(())
}

fn wrong_kind(name: &str, wrong: u8, right: u8) -> SqlError {
    let Some(right) = noun(right) else {
        return SqlError::internal("a kind of relation has no name");
    };
    let text = format!("\"{name}\" is not {} {}", right.article, right.name);
    let error = SqlError::new(states::WRONG_OBJECT_TYPE, text);
    match noun(wrong) {
        Some(Noun { article, name, command, .. }) => {
            error.hint(format!("Use DROP {command} to remove {article} {name}."))
        }
        None => error,
    }
}

/// Looks at the relation a name stands for before its lock is waited for.
fn look(
    s: &mut Session,
    var: &RangeVar,
    (found, old): (Oid, Oid),
    (kind, mode): (u8, i32),
    seen: &mut Seen,
) -> SqlResult<()> {
    let txn = s.txn();
    if found != old && seen.table.is_valid() {
        txn.unlock_table(s, seen.table, mode);
        seen.table = Oid::INVALID;
    }
    if found != old && seen.parent.is_valid() {
        txn.unlock_table(s, seen.parent, lock::ACCESS_EXCLUSIVE);
        seen.parent = Oid::INVALID;
    }
    if !found.is_valid() {
        return Ok(());
    }
    let Some(row) = s.lookup(CacheId::Reloid, &[found.into()])? else { return Ok(()) };
    let form = PgClass::of(&row)?;
    (seen.kind, seen.persistence) = (form.relkind, form.relpersistence);
    let expected = match form.relkind {
        RELKIND_PARTITIONED_TABLE => RELKIND_RELATION,
        RELKIND_PARTITIONED_INDEX => RELKIND_INDEX,
        other => other,
    };
    let name = var.relname.as_deref().unwrap_or_default();
    if kind != expected {
        return Err(wrong_kind(name, form.relkind, kind));
    }
    let user = s.user;
    if !owner_check(s, PgClass::CATALOG, found, user)?
        && !owner_check(s, PgNamespace::CATALOG, form.relnamespace, user)?
    {
        return Err(denied(AclResult::NotOwner, relation_kind(form.relkind), name));
    }
    // An index of large values that a failed `REINDEX CONCURRENTLY` left can go.
    let invalid = form.relkind == RELKIND_INDEX && {
        let index = s.lookup(CacheId::Indexrelid, &[found.into()])?;
        index.map(|r| r.bool(pg_index::INDISVALID)).transpose()? == Some(false)
    };
    if !invalid {
        not_a_system_catalog(s, &form, name)?;
    }
    if found == old {
        return Ok(());
    }
    if expected == RELKIND_INDEX {
        let index = s.lookup(CacheId::Indexrelid, &[found.into()])?;
        seen.table = index.map(|r| r.oid(pg_index::INDRELID)).transpose()?.unwrap_or_default();
        if seen.table.is_valid() {
            txn.lock_table(s, seen.table, mode, WaitPolicy::Block)?;
        }
    }
    if form.relispartition {
        seen.parent = partition_parent(s, found, true)?;
        if seen.parent.is_valid() {
            txn.lock_table(s, seen.parent, lock::ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
        }
    }
    Ok(())
}
