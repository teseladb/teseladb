//! Translated from make_ruledef and make_viewdef of utils/adt/ruleutils.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgRewrite};
use teseladb_rel_catalog::syscache::object_row;
use teseladb_rel_core::ids::pg_rewrite;
use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{CmdType, Node, Query};

use super::objects::{plain_relation_name, qualified_relation_name};
use super::space::{Space, entry_of};
use super::writer::{INDENT_STD, PrettyFlags, Writer, internal};
use super::{prepared, prepared_query, query_text};
use crate::analyze::relation::ACCESS_SHARE;
use crate::analyze::utility::like::read_tree;
use crate::rewrite::{open, select_of_insert};

const SELECT: u8 = b'1';
const UPDATE: u8 = b'2';
const INSERT: u8 = b'3';
const DELETE: u8 = b'4';
/// The rule that makes a view.
const VIEW_RULE: &str = "_RETURN";

fn actions_of(rule: &PgRewrite) -> SqlResult<Vec<Query>> {
    let Node::List(actions) = read_tree(&rule.ev_action)? else {
        return internal("invalid empty ev_action list");
    };
    let query = |node| match node {
        Node::Query(query) => Ok(*query),
        _ => internal("the action of a rule is not a query"),
    };
    actions.into_iter().map(query).collect()
}

/// `pg_get_ruledef_worker`: the command that makes a rule, or nothing if there is no such rule.
pub(super) fn rule(s: &mut Session, oid: Oid, flags: PrettyFlags) -> SqlResult<Option<String>> {
    let Some(row) = object_row(s, pg_rewrite::REWRITE_RELATION_ID, oid)? else { return Ok(None) };
    let rule = PgRewrite::of(&row)?;
    let actions = actions_of(&rule)?;
    let Some(first) = actions.first() else { return internal("invalid empty ev_action list") };
    let table = open(s, rule.ev_class, ACCESS_SHARE)?;
    let event = match rule.ev_type {
        SELECT => "SELECT",
        UPDATE => "UPDATE",
        INSERT => "INSERT",
        DELETE => "DELETE",
        other => {
            let name = &rule.rulename;
            let message = format!("rule \"{name}\" has unsupported event type {other}");
            return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message));
        }
    };
    let relation = match flags.schema {
        true => plain_relation_name(s, rule.ev_class)?,
        false => qualified_relation_name(s, rule.ev_class)?,
    };
    let line = if flags.indent { "\n    ON " } else { " ON " };
    let name = quote_identifier(s, &rule.rulename);
    let mut out = format!("CREATE RULE {name} AS{line}{event} TO {relation}");
    let condition = read_tree(&rule.ev_qual)?;
    if !matches!(condition, Node::Null) {
        out.push_str(if flags.indent { "\n   WHERE " } else { " WHERE " });
        out.push_str(&rule_condition(s, &condition, first, flags)?);
    }
    out.push_str(" DO ");
    out.push_str(if rule.is_instead { "INSTEAD " } else { "" });
    let result = (rule.ev_type == SELECT).then(|| table.desc.clone());
    let several = actions.len() > 1;
    out.push_str(if several { "(" } else { "" });
    for action in &actions {
        let text = query_text(s, action, result.clone(), flags, 0)?;
        // An action that starts a line leaves no spaces before it.
        if text.starts_with('\n') {
            out.truncate(out.trim_end_matches(' ').len());
        }
        out.push_str(&text);
        out.push_str(match (several, flags == PrettyFlags::default()) {
            (false, _) => ";",
            (true, false) => ";\n",
            (true, true) => "; ",
        });
    }
    out.push_str(if several { ");" } else { "" });
    Ok(Some(out))
}

/// The condition of a rule is over the tables of its first action.
fn rule_condition(
    s: &mut Session,
    condition: &Node,
    action: &Query,
    flags: PrettyFlags,
) -> SqlResult<String> {
    // The rows of an INSERT with a query come from the tables of that query.
    let query = match select_of_insert(action)? {
        Some(rti) => entry_of(&action.rtable, rti)?.subquery.as_deref().unwrap_or(action),
        None => action,
    };
    let query = prepared_query(s, query)?;
    let condition = prepared(s, condition)?;
    let space = Space::of_query(s, &query, &[])?;
    let mut writer = Writer::new(s, vec![Rc::new(space)]);
    writer.at.prefix = query.rtable.len() != 1;
    writer.at.flags = flags;
    writer.at.indent = INDENT_STD;
    writer.expr(&condition, false)?;
    Ok(writer.out)
}

/// `pg_get_viewdef_worker`: the query of a view, or nothing if it is not a view.
pub(super) fn view(
    s: &mut Session,
    oid: Oid,
    flags: PrettyFlags,
    wrap: i32,
) -> SqlResult<Option<String>> {
    let keys = [oid.into(), VIEW_RULE.into()];
    let Some(row) = s.lookup(CacheId::Rulerelname, &keys)? else { return Ok(None) };
    let rule = PgRewrite::of(&row)?;
    let actions = actions_of(&rule)?;
    let [query] = &actions[..] else { return Ok(None) };
    let is_view = rule.ev_type == SELECT
        && rule.is_instead
        && matches!(read_tree(&rule.ev_qual)?, Node::Null)
        && query.command_type == CmdType::CmdSelect;
    if !is_view {
        return Ok(None);
    }
    let view = open(s, rule.ev_class, ACCESS_SHARE)?;
    let text = query_text(s, query, Some(view.desc.clone()), flags, wrap)?;
    Ok(Some(text + ";"))
}
