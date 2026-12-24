//! The condition of a trigger.

use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::{Definition, DefinitionPlace, DefinitionScope, Definitions};
use teseladb_rel_nodes::{Node, Var};
use teseladb_rel_plan::util::var::{PullFlags, pull_var_clause};

use super::{Kind, NEW, OLD};

/// Resolves the condition of a trigger and looks at which rows it reads.
pub(super) fn analyze(
    s: &mut Session,
    on: &Relation,
    kind: Kind,
    condition: &Node,
    text: &str,
) -> SqlResult<Definition> {
    let scope = DefinitionScope {
        place: DefinitionPlace::TriggerWhen,
        text: Some(text),
        relations: &[(on.oid, Some("old")), (on.oid, Some("new"))],
        condition: Some("WHEN"),
    };
    let define = s.slot::<Definitions>().0;
    let definition = define(s, condition, &scope)?;
    for node in pull_var_clause(&definition.expr, PullFlags::default())? {
        let Node::Var(var) = node else { continue };
        check(on, kind, &var).map_err(|e| e.at(text, var.location))?;
    }
    Ok(definition)
}

fn check(on: &Relation, kind: Kind, var: &Var) -> SqlResult<()> {
    let wrong = |message| Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, message));
    if var.varno != OLD && var.varno != NEW {
        let message = "trigger WHEN condition cannot contain references to other relations";
        return Err(SqlError::internal(message));
    }
    if !kind.row() {
        return wrong("statement trigger's WHEN condition cannot reference column values");
    }
    if var.varno == OLD {
        return if kind.insert() {
            wrong("INSERT trigger's WHEN condition cannot reference OLD values")
        } else {
            Ok(())
        };
    }
    if kind.delete() {
        return wrong("DELETE trigger's WHEN condition cannot reference NEW values");
    }
    if !kind.before() {
        return Ok(());
    }
    if var.varattno < 0 {
        return Err(SqlError::unsupported(
            "BEFORE trigger's WHEN condition cannot reference NEW system columns",
        ));
    }
    let detail = if var.varattno == 0 {
        let some = on.desc.attributes.iter().any(|a| !a.dropped && a.generated != 0);
        some.then(|| {
            "A whole-row reference is used and the table contains generated columns.".to_owned()
        })
    } else {
        let column = on.desc.attribute(var.varattno).filter(|a| a.generated != 0);
        column.map(|a| format!("Column \"{}\" is a generated column.", a.name))
    };
    let Some(detail) = detail else { return Ok(()) };
    let message = "BEFORE trigger's WHEN condition cannot reference NEW generated columns";
    Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, message).detail(detail))
}
