//! What `CREATE TRIGGER` refuses before it looks at the function or at the condition.

use teseladb_rel_catalog::inherit::has_superclass;
use teseladb_rel_catalog::object::address::relkind_not_supported;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::ids::pg_trigger::{TRIGGER_TYPE_AFTER, TRIGGER_TYPE_BEFORE};
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{CreateTrigStmt, Node, TriggerTransition};

use super::Kind;
use crate::tables::WITH_TRIGGERS;

fn is_a(relation: &Relation, what: &str, detail: &str) -> SqlError {
    let message = format!("\"{}\" is a {what}", relation.name);
    SqlError::new(states::WRONG_OBJECT_TYPE, message).detail(detail)
}

/// The error of a relation that has no triggers.
pub(super) fn without_triggers(name: &str, kind: u8) -> SqlError {
    let message = format!("relation \"{name}\" cannot have triggers");
    SqlError::new(states::WRONG_OBJECT_TYPE, message).detail(relkind_not_supported(kind))
}

/// Whether the relation can have a trigger like this one.
pub(super) fn relation(on: &Relation, stmt: &CreateTrigStmt) -> SqlResult<()> {
    if !WITH_TRIGGERS.contains(&on.kind) {
        return Err(without_triggers(&on.name, on.kind));
    }
    let kind = Kind(i32::from(stmt.events));
    let timing = i32::from(stmt.timing);
    let instead = timing != TRIGGER_TYPE_BEFORE && timing != TRIGGER_TYPE_AFTER;
    match on.kind {
        pg_class::RELKIND_VIEW => {
            if !instead && stmt.row {
                let detail = "Views cannot have row-level BEFORE or AFTER triggers.";
                return Err(is_a(on, "view", detail));
            }
            if kind.truncate() {
                return Err(is_a(on, "view", "Views cannot have TRUNCATE triggers."));
            }
        }
        pg_class::RELKIND_FOREIGN_TABLE => {
            if instead {
                let detail = "Foreign tables cannot have INSTEAD OF triggers.";
                return Err(is_a(on, "foreign table", detail));
            }
            if stmt.isconstraint {
                let detail = "Foreign tables cannot have constraint triggers.";
                return Err(is_a(on, "foreign table", detail));
            }
        }
        _ if instead => {
            return Err(is_a(on, "table", "Tables cannot have INSTEAD OF triggers."));
        }
        pg_class::RELKIND_PARTITIONED_TABLE if stmt.row && !stmt.transition_rels.is_empty() => {
            let message = format!("\"{}\" is a partitioned table", on.name);
            return Err(SqlError::unsupported(message).detail(
                "ROW triggers with transition tables are not supported on partitioned tables.",
            ));
        }
        _ => {}
    }
    Ok(())
}

/// Whether what the trigger says of itself goes together.
pub(super) fn kind(kind: Kind, stmt: &CreateTrigStmt) -> SqlResult<()> {
    let message = if kind.row() && kind.truncate() {
        "TRUNCATE FOR EACH ROW triggers are not supported"
    } else if !kind.instead() {
        return Ok(());
    } else if !kind.row() {
        "INSTEAD OF triggers must be FOR EACH ROW"
    } else if stmt.when_clause.is_some() {
        "INSTEAD OF triggers cannot have WHEN conditions"
    } else if !stmt.columns.is_empty() {
        "INSTEAD OF triggers cannot have column lists"
    } else {
        return Ok(());
    };
    Err(SqlError::unsupported(message))
}

/// The names a trigger gives to the rows its statement took away and to those it left.
#[derive(Default)]
pub(super) struct Transitions {
    pub old: Option<String>,
    pub new: Option<String>,
}

fn invalid(message: &str) -> SqlError {
    SqlError::new(states::INVALID_OBJECT_DEFINITION, message)
}

/// The names of the transition tables, if the trigger can have them.
pub(super) fn transitions(
    s: &mut Session,
    on: &Relation,
    kind: Kind,
    stmt: &CreateTrigStmt,
) -> SqlResult<Transitions> {
    let mut found = Transitions::default();
    for node in &stmt.transition_rels {
        let Node::TriggerTransition(named) = node else {
            return Err(SqlError::internal(format!("a transition is a {}", node.tag())));
        };
        can_have(s, on, kind, stmt, named)?;
        let (own, verb, allowed, on_what) = if named.is_new {
            let allowed = kind.insert() || kind.update();
            (&mut found.new, "NEW", allowed, "an INSERT or UPDATE trigger")
        } else {
            let allowed = kind.delete() || kind.update();
            (&mut found.old, "OLD", allowed, "a DELETE or UPDATE trigger")
        };
        if !allowed {
            return Err(invalid(&format!("{verb} TABLE can only be specified for {on_what}")));
        }
        if own.is_some() {
            return Err(invalid(&format!("{verb} TABLE cannot be specified multiple times")));
        }
        *own = Some(named.name.clone().unwrap_or_default());
    }
    if found.old.is_some() && found.old == found.new {
        return Err(invalid("OLD TABLE name and NEW TABLE name cannot be the same"));
    }
    Ok(found)
}

fn can_have(
    s: &mut Session,
    on: &Relation,
    kind: Kind,
    stmt: &CreateTrigStmt,
    named: &TriggerTransition,
) -> SqlResult<()> {
    if !named.is_table {
        let message = "ROW variable naming in the REFERENCING clause is not supported";
        let hint = "Use OLD TABLE or NEW TABLE for naming transition tables.";
        return Err(SqlError::unsupported(message).hint(hint));
    }
    if on.kind == pg_class::RELKIND_FOREIGN_TABLE {
        let detail = "Triggers on foreign tables cannot have transition tables.";
        return Err(is_a(on, "foreign table", detail));
    }
    if on.kind == pg_class::RELKIND_VIEW {
        return Err(is_a(on, "view", "Triggers on views cannot have transition tables."));
    }
    if kind.row() && has_superclass(s, on.oid)? {
        let of = if on.row.bool(pg_class::RELISPARTITION)? {
            "partitions"
        } else {
            "inheritance children"
        };
        let message = format!("ROW triggers with transition tables are not supported on {of}");
        return Err(SqlError::unsupported(message));
    }
    if i32::from(stmt.timing) != TRIGGER_TYPE_AFTER {
        return Err(invalid("transition table name can only be specified for an AFTER trigger"));
    }
    let events = [kind.insert(), kind.update(), kind.delete()];
    let message = if kind.truncate() {
        "TRUNCATE triggers with transition tables are not supported"
    } else if events.iter().filter(|e| **e).count() != 1 {
        "transition tables cannot be specified for triggers with more than one event"
    } else if !stmt.columns.is_empty() {
        "transition tables cannot be specified for triggers with column lists"
    } else {
        return Ok(());
    };
    Err(SqlError::unsupported(message))
}
