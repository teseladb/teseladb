//! Translated from `ATExecColumnDefault` and `ATExecCookedColumnDefault` of commands/tablecmds.c of the reference (see
//! NOTICE).

use teseladb_rel_catalog::dependency::{Deletion, check_types_of_expression};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_attribute::ATTRIBUTE_GENERATED_STORED;
use teseladb_rel_core::{Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::Node;

use super::user_column;
use crate::table::{NewDefault, NewRules, add_rules, remove_default, store_default};

/// `ALTER COLUMN … SET` or `DROP DEFAULT`.
pub(super) fn change(
    s: &mut Session,
    of: &Relation,
    name: &str,
    new: Option<&Node>,
) -> SqlResult<ObjectAddress> {
    let column = user_column(s, of, name)?;
    let refused = |what: &str, instead: Option<&str>| {
        let text = format!("column \"{name}\" of relation \"{}\" is {what} column", of.name);
        let error = SqlError::new(states::SYNTAX_ERROR, text);
        Err(match instead {
            Some(instead) => {
                error.hint(format!("Use ALTER TABLE ... ALTER COLUMN ... {instead} instead."))
            }
            None => error,
        })
    };
    if column.attidentity != 0 {
        return refused("an identity", new.is_none().then_some("DROP IDENTITY"));
    }
    if column.attgenerated != 0 {
        let instead = match new {
            Some(_) => Some("SET EXPRESSION"),
            None if column.attgenerated == ATTRIBUTE_GENERATED_STORED => Some("DROP EXPRESSION"),
            None => None,
        };
        return refused("a generated", instead);
    }
    // Nothing depends on a default. It is an inner step only when another comes.
    let how = Deletion { internal: new.is_some(), ..Deletion::default() };
    remove_default(s, of.oid, column.attnum, how, false)?;
    if let Some(raw) = new {
        let default = NewDefault { column: column.attnum, raw: raw.clone(), generated: false };
        let rules = NewRules {
            defaults: &[default],
            constraints: &[],
            merge: false,
            local: true,
            internal: false,
            text: "",
        };
        add_rules(s, of.oid, rules)?;
    }
    Ok(ObjectAddress::column(of.oid, column.attnum))
}

/// The same with an expression that is ready.
pub(super) fn change_cooked(
    s: &mut Session,
    of: &Relation,
    number: i16,
    expr: &Node,
) -> SqlResult<ObjectAddress> {
    let user = s.user;
    check_types_of_expression(s, expr, of.oid, user)?;
    let how = Deletion { internal: true, ..Deletion::default() };
    remove_default(s, of.oid, number, how, false)?;
    store_default(s, of.oid, number, expr)?;
    Ok(ObjectAddress::column(of.oid, number))
}
