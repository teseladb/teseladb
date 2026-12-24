//! `SET CONSTRAINTS`. Translated from `AfterTriggerSetState` of commands/trigger.c of the reference (see NOTICE).

use teseladb_rel_catalog::namespace::{fetch_search_path, lookup_explicit_namespace};
use teseladb_rel_core::ids::{pg_constraint, pg_database, pg_trigger};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ConstraintsSetStmt, Node, RangeVar};

use super::queue::{self, Constraints};

/// Says when some constraints are checked, and checks now those that waited for the end of the transaction and do not any
/// more.
pub fn set_constraints(s: &mut Session, stmt: &ConstraintsSetStmt) -> SqlResult<()> {
    let deferred = stmt.deferred;
    if stmt.constraints.is_empty() {
        queue::set(s, |now| *now = Constraints { all: Some(deferred), each: Vec::new() })?;
    } else {
        let triggers = triggers_of(s, stmt)?;
        queue::set(s, |now| {
            for trigger in triggers {
                match now.each.iter_mut().find(|(oid, _)| *oid == trigger) {
                    Some((_, state)) => *state = deferred,
                    None => now.each.push((trigger, deferred)),
                }
            }
        })?;
    }
    if deferred { Ok(()) } else { queue::fire_deferred(s, true) }
}

fn triggers_of(s: &mut Session, stmt: &ConstraintsSetStmt) -> SqlResult<Vec<Oid>> {
    let mut constraints = Vec::new();
    for name in &stmt.constraints {
        let Node::RangeVar(name) = name else {
            return Err(SqlError::internal("the name of a constraint is of another kind"));
        };
        constraints.extend(constraints_named(s, name, stmt.deferred)?);
    }
    // Those of the partitions follow the ones above them.
    let mut at = 0;
    while let Some(parent) = constraints.get(at).copied() {
        let filter = [(pg_constraint::CONPARENTID, parent.into())];
        let rows = s.catalog().scan(s, pg_constraint::CONSTRAINT_RELATION_ID, &filter)?;
        for row in rows {
            constraints.push(row.oid(pg_constraint::OID)?);
        }
        at += 1;
    }
    let mut triggers = Vec::new();
    for constraint in constraints {
        let filter = [(pg_trigger::TGCONSTRAINT, constraint.into())];
        let rows = s.catalog().scan(s, pg_trigger::TRIGGER_RELATION_ID, &filter)?;
        for row in rows {
            if row.bool(pg_trigger::TGDEFERRABLE)? {
                triggers.push(row.oid(pg_trigger::OID)?);
            }
        }
    }
    Ok(triggers)
}

/// The constraints with a name in the first schema of the path that has any.
fn constraints_named(s: &mut Session, name: &RangeVar, deferred: bool) -> SqlResult<Vec<Oid>> {
    let relname = name.relname.as_deref().unwrap_or_default();
    if let Some(database) = &name.catalogname {
        let here = s.need(CacheId::Databaseoid, &[s.database.into()])?;
        if here.str(pg_database::DATNAME)? != database {
            let schema = name.schemaname.as_deref().unwrap_or_default();
            return Err(SqlError::unsupported(format!(
                "cross-database references are not implemented: \"{database}.{schema}.{relname}\""
            )));
        }
    }
    let schemas = match &name.schemaname {
        Some(schema) => vec![lookup_explicit_namespace(s, schema, false)?],
        None => fetch_search_path(s, true)?,
    };
    let mut found = Vec::new();
    for schema in schemas {
        let filter = [
            (pg_constraint::CONNAME, relname.into()),
            (pg_constraint::CONNAMESPACE, schema.into()),
        ];
        let rows = s.catalog().scan(s, pg_constraint::CONSTRAINT_RELATION_ID, &filter)?;
        let any = !rows.is_empty();
        for row in rows {
            if row.bool(pg_constraint::CONDEFERRABLE)? {
                found.push(row.oid(pg_constraint::OID)?);
            } else if deferred {
                let message = format!("constraint \"{relname}\" is not deferrable");
                return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message));
            }
        }
        if any {
            return Ok(found);
        }
    }
    let message = format!("constraint \"{relname}\" does not exist");
    Err(SqlError::new(states::UNDEFINED_OBJECT, message))
}
