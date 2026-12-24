//! Translated from `transformRuleStmt` of parser/parse_utilcmd.c of the reference (see NOTICE): `CREATE RULE`.

use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_core::ids::pg_class::RELKIND_MATVIEW;
use teseladb_rel_core::{Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::definitions::RuleBody;
use teseladb_rel_nodes::{Alias, CmdType, FromExpr, Node, Query, RangeTblRef, RuleStmt};

use crate::analyze::clause::transform_condition;
use crate::analyze::collate::assign_expr_collations;
use crate::analyze::kind::ExprKind;
use crate::analyze::relation::{ACCESS_SHARE, add_item, add_relation};
use crate::analyze::state::{NsItem, ParseState};
use crate::analyze::statement;
use crate::rewrite::{
    ACCESS_EXCLUSIVE, NEW_VARNO, OLD_VARNO, entry_mut, entry_used, entry_used_in_query, open,
    select_of_insert,
};

fn invalid(message: &str) -> SqlError {
    SqlError::new(states::INVALID_OBJECT_DEFINITION, message)
}

fn unsupported(message: &str) -> SqlError {
    SqlError::new(states::FEATURE_NOT_SUPPORTED, message)
}

/// The state of the analysis of a part of a rule, with the old and the new row as its first two entries.
fn state<'a>(text: &'a str, relation: &Relation) -> SqlResult<(ParseState<'a>, NsItem, NsItem)> {
    let mut p = ParseState { text: Some(text), ..ParseState::default() };
    let mut add = |name: &str| {
        let alias = Alias { aliasname: Some(name.to_owned()), colnames: Vec::new() };
        add_relation(&mut p, relation, ACCESS_SHARE, Some(alias), false, false)
    };
    let (old, new) = (add("old")?, add("new")?);
    Ok((p, old, new))
}

fn wrong_event(event: CmdType) -> SqlError {
    SqlError::internal(format!("unrecognized event type: {}", event as i32))
}

/// The actions and the condition of a rule, for `Definitions::rule`.
pub(super) fn rule(s: &mut Session, stmt: &RuleStmt, text: &str) -> SqlResult<RuleBody> {
    let table = stmt.relation.as_deref();
    let table = table.ok_or_else(|| SqlError::internal("a rule has no relation"))?;
    let lookup = Lookup { lock: ACCESS_EXCLUSIVE, ..Lookup::default() };
    let oid = range_var_relid(s, table, lookup, None)?;
    let relation = open(s, oid, ACCESS_EXCLUSIVE)?;
    if relation.kind == RELKIND_MATVIEW {
        return Err(unsupported("rules on materialized views are not supported"));
    }
    let (mut p, old, new) = state(text, &relation)?;
    match stmt.event {
        CmdType::CmdSelect | CmdType::CmdDelete => add_item(&mut p, &old, false, true, true),
        CmdType::CmdInsert => add_item(&mut p, &new, false, true, true),
        CmdType::CmdUpdate => {
            add_item(&mut p, &old, false, true, true);
            add_item(&mut p, &new, false, true, true);
        }
        other => return Err(wrong_event(other)),
    }
    let written = stmt.where_clause.clone();
    let mut condition = transform_condition(s, &mut p, written, ExprKind::Where, "WHERE")?;
    if let Some(condition) = &mut condition {
        assign_expr_collations(s, &p, condition)?;
    }
    if p.top.rtable.len() != 2 {
        return Err(invalid("rule WHERE condition cannot contain references to other relations"));
    }
    if stmt.actions.is_empty() {
        let nothing = Query {
            command_type: CmdType::CmdNothing,
            rtable: p.top.rtable.into_iter().map(Node::from).collect(),
            rteperminfos: p.top.permissions.into_iter().map(Node::from).collect(),
            jointree: Some(Box::new(FromExpr::default())),
            ..Query::default()
        };
        return Ok((vec![nothing], condition));
    }
    let mut actions = Vec::with_capacity(stmt.actions.len());
    for node in &stmt.actions {
        let (mut p, old, new) = state(text, &relation)?;
        add_item(&mut p, &old, false, true, false);
        add_item(&mut p, &new, false, true, false);
        let mut action = statement::transform(s, &mut p, node.clone())?;
        check_action(&mut action, stmt.event, condition.as_ref())?;
        actions.push(action);
    }
    Ok((actions, condition))
}

/// Fails if an action uses a row its rule does not have, and puts the old and the new row in its list of tables when they
/// are used.
fn check_action(top: &mut Query, event: CmdType, condition: Option<&Node>) -> SqlResult<()> {
    if top.command_type == CmdType::CmdUtility && condition.is_some() {
        return Err(invalid(
            "rules with WHERE conditions can only have SELECT, INSERT, UPDATE, or DELETE actions",
        ));
    }
    let of_top = [OLD_VARNO, NEW_VARNO].map(|rti| entry_used(&top.cte_list, rti));
    let query = match select_of_insert(top)? {
        Some(rti) => entry_mut(top, rti)?.subquery.as_deref_mut(),
        None => Some(top),
    };
    let query = query.ok_or_else(|| SqlError::internal("expected to find SELECT subquery"))?;
    let no_set_operations = "conditional UNION/INTERSECT/EXCEPT statements are not implemented";
    if query.set_operations.is_some() && condition.is_some() {
        return Err(unsupported(no_set_operations));
    }
    let [has_old, has_new] = [OLD_VARNO, NEW_VARNO].map(|rti| {
        entry_used_in_query(query, rti) || condition.is_some_and(|c| entry_used(c, rti))
    });
    match event {
        CmdType::CmdSelect if has_old => {
            return Err(invalid("ON SELECT rule cannot use OLD"));
        }
        CmdType::CmdSelect if has_new => {
            return Err(invalid("ON SELECT rule cannot use NEW"));
        }
        CmdType::CmdInsert if has_old => {
            return Err(invalid("ON INSERT rule cannot use OLD"));
        }
        CmdType::CmdDelete if has_new => {
            return Err(invalid("ON DELETE rule cannot use NEW"));
        }
        _ => {}
    }
    let in_with = |n: usize, rti| of_top[n] || entry_used(&query.cte_list, rti);
    if in_with(0, OLD_VARNO) {
        return Err(unsupported("cannot refer to OLD within WITH query"));
    }
    if in_with(1, NEW_VARNO) {
        return Err(unsupported("cannot refer to NEW within WITH query"));
    }
    if has_old || (has_new && event == CmdType::CmdUpdate) {
        if query.set_operations.is_some() {
            return Err(unsupported(no_set_operations));
        }
        let from = query.jointree.get_or_insert_default();
        from.fromlist.push(RangeTblRef { rtindex: OLD_VARNO }.into());
    }
    Ok(())
}
