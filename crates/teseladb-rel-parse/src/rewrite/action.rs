//! Translated from rewriteRuleAction, fireRules and CopyAndAddInvertedQual of rewrite/rewriteHandler.c of the reference
//! (see NOTICE): what the rules of a table make of a command.

use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    CmdType, FromExpr, Node, OnConflictAction, Query, QuerySource, RTEKind, RangeTblEntry,
};

use super::column::generated_columns;
use super::locks::{acquire_rewrite_locks, acquire_sublink_locks};
use super::manip::{
    NEW_VARNO, OLD_VARNO, add_inverted_qual, add_qual, append_entries, change_vars,
    change_vars_of_query, entry, entry_mut, entry_used, has_sublink, offset_vars,
    offset_vars_of_query, select_of_insert,
};
use super::replace::{Missing, Replacement, replace_vars, replace_vars_of_query};
use super::rules::Rule;
use crate::analyze::walk::contain_vars_of_level;

fn unsupported(message: impl Into<String>) -> SqlError {
    SqlError::new(states::FEATURE_NOT_SUPPORTED, message)
}

fn from_of(query: &Query) -> SqlResult<&FromExpr> {
    query.jointree.as_deref().ok_or_else(|| SqlError::internal("a query has no FROM"))
}

/// What the rules of a table make of a command.
#[derive(Default)]
pub(super) struct Fired {
    /// The commands of the rules.
    pub products: Vec<Query>,
    /// Whether some rule goes always in the place of the command.
    pub instead: bool,
    /// Whether some rule gives the rows of `RETURNING`.
    pub returning: bool,
    /// The command for the rows no conditional rule takes.
    pub rest: Option<Query>,
}

/// `fireRules`.
pub(super) fn fire(
    s: &mut Session,
    query: &Query,
    rti: i32,
    event: CmdType,
    rules: &[Rule],
) -> SqlResult<Fired> {
    let mut fired = Fired::default();
    for rule in rules {
        let source = match (rule.is_instead, &rule.qual) {
            (false, _) => QuerySource::QsrcNonInsteadRule,
            (true, None) => {
                fired.instead = true;
                QuerySource::QsrcInsteadRule
            }
            (true, Some(qual)) => {
                if !fired.instead {
                    let rest = fired.rest.get_or_insert_with(|| query.clone());
                    add_inverted_rule(s, rest, qual, rti, event)?;
                }
                QuerySource::QsrcQualInsteadRule
            }
        };
        for action in &rule.actions {
            if action.command_type == CmdType::CmdNothing {
                continue;
            }
            let qual = rule.qual.as_ref();
            let product = rule_action(s, query, action, qual, rti, event, &mut fired.returning)?;
            let product = Query { query_source: source, can_set_tag: false, ..product };
            fired.products.push(product);
        }
    }
    Ok(fired)
}

/// What a column of the new row becomes when the command does not give it.
fn missing(event: CmdType, varno: i32) -> Missing {
    if event == CmdType::CmdUpdate { Missing::Entry(varno) } else { Missing::Null }
}

/// The values of the new row: those of the generated columns, computed from the others, and those the command gives.
fn new_row(
    s: &mut Session,
    query: &Query,
    how: &Replacement<'_>,
    has_sub_links: &mut bool,
) -> SqlResult<Vec<Node>> {
    let relation = s.relation(how.entry.relid)?;
    let mut list = generated_columns(s, &relation, how.varno, true)?;
    let of_command = Replacement { list: &query.target_list, ..*how };
    replace_vars(s, &mut list, &of_command, has_sub_links)?;
    list.extend(query.target_list.iter().cloned());
    Ok(list)
}

/// `CopyAndAddInvertedQual`: leaves in a command the rows a conditional rule does not take.
fn add_inverted_rule(
    s: &mut Session,
    query: &mut Query,
    qual: &Node,
    rti: i32,
    event: CmdType,
) -> SqlResult<()> {
    let mut qual = qual.clone();
    acquire_sublink_locks(s, &mut qual)?;
    change_vars(&mut qual, OLD_VARNO, rti);
    if matches!(event, CmdType::CmdInsert | CmdType::CmdUpdate) {
        let of = entry(query, rti)?.clone();
        let how = Replacement {
            varno: NEW_VARNO,
            entry: &of,
            list: &[],
            result: query.result_relation,
            missing: missing(event, rti),
        };
        let mut has_sub_links = query.has_sub_links;
        let list = new_row(s, query, &how, &mut has_sub_links)?;
        replace_vars(s, &mut qual, &Replacement { list: &list, ..how }, &mut has_sub_links)?;
        query.has_sub_links = has_sub_links;
    }
    add_inverted_qual(query, qual)
}

/// Whether what an entry has in itself, and not the queries inside it, has a subquery.
fn entry_has_sublink(of: &RangeTblEntry) -> bool {
    let own = match of.rtekind {
        RTEKind::RteRelation => has_sublink(&of.tablesample),
        RTEKind::RteFunction => has_sublink(&of.functions),
        RTEKind::RteTablefunc => has_sublink(&of.tablefunc),
        RTEKind::RteValues => has_sublink(&of.values_lists),
        _ => false,
    };
    own || has_sublink(&of.security_quals)
}

/// `rewriteRuleAction`: an action of a rule for a command, with the old and the new rows of the command.
fn rule_action(
    s: &mut Session,
    query: &Query,
    action: &Query,
    qual: Option<&Node>,
    rti: i32,
    event: CmdType,
    returning: &mut bool,
) -> SqlResult<Query> {
    let (mut action, mut qual) = (action.clone(), qual.cloned());
    acquire_rewrite_locks(s, &mut action, true, false)?;
    acquire_sublink_locks(s, &mut qual)?;
    let length = query.rtable.len() as i32;
    let new_varno = NEW_VARNO + length;
    // The one whose entries are the old and the new row: that of the `SELECT` of an `INSERT … SELECT`.
    let select = select_of_insert(&action)?;
    let mut inner = match select {
        None => std::mem::take(&mut action),
        Some(place) => {
            entry_mut(&mut action, place)?.subquery.take().map(|q| *q).unwrap_or_default()
        }
    };
    offset_vars_of_query(&mut inner, length);
    offset_vars(&mut qual, length);
    change_vars_of_query(&mut inner, OLD_VARNO + length, rti);
    change_vars(&mut qual, OLD_VARNO + length, rti);
    for of in &mut inner.rtable {
        if let Node::RangeTblEntry(of) = of
            && of.rtekind == RTEKind::RteSubquery
            && !of.lateral
            && of.subquery.as_deref().is_some_and(names_outside)
        {
            of.lateral = true;
        }
    }
    let entries = std::mem::replace(&mut inner.rtable, query.rtable.clone());
    let permissions = std::mem::replace(&mut inner.rteperminfos, query.rteperminfos.clone());
    append_entries(&mut inner, entries, permissions);
    let of_entry = |of: &Node| matches!(of, Node::RangeTblEntry(of) if entry_has_sublink(of));
    if query.has_sub_links && !inner.has_sub_links {
        inner.has_sub_links = query.rtable.iter().any(of_entry);
    }
    inner.has_row_security |= query.has_row_security;
    let from = from_of(query)?;
    if inner.command_type != CmdType::CmdUtility {
        join_command(query, &mut inner, qual.as_ref(), rti)?;
        add_ctes(query, &mut inner, select.is_some())?;
    }
    add_qual(&mut inner, qual.as_ref())?;
    add_qual(&mut inner, from.quals.as_ref())?;
    let writes = matches!(event, CmdType::CmdInsert | CmdType::CmdUpdate);
    if writes && inner.command_type != CmdType::CmdUtility {
        let of = entry(&inner, new_varno)?.clone();
        let how = Replacement {
            varno: new_varno,
            entry: &of,
            list: &[],
            result: inner.result_relation,
            missing: missing(event, rti),
        };
        let mut has_sub_links = inner.has_sub_links;
        let list = new_row(s, query, &how, &mut has_sub_links)?;
        inner.has_sub_links = has_sub_links;
        replace_vars_of_query(s, &mut inner, &Replacement { list: &list, ..how })?;
    }
    match select {
        None => action = inner,
        Some(place) => entry_mut(&mut action, place)?.subquery = Some(Box::new(inner)),
    }
    set_returning_list(s, query, &mut action, returning)?;
    Ok(action)
}

/// Whether a query in the list of tables uses columns of the one it is in.
fn names_outside(query: &Query) -> bool {
    contain_vars_of_level(query, 0)
}

/// Puts what the command reads in an action, without the table it writes when nothing asks for its old row.
fn join_command(query: &Query, inner: &mut Query, qual: Option<&Node>, rti: i32) -> SqlResult<()> {
    let from = from_of(query)?;
    let is_used = |node: Option<&Node>| node.is_some_and(|node| entry_used(node, rti));
    let own = inner.jointree.as_deref_mut();
    let own = own.ok_or_else(|| SqlError::internal("a query has no FROM"))?;
    let in_action = entry_used(&own.fromlist, rti) || entry_used(&own.quals, rti);
    let keeps = !in_action && (is_used(qual) || is_used(from.quals.as_ref()));
    let mut list = from.fromlist.clone();
    if !keeps {
        let is_own = |n: &Node| matches!(n, Node::RangeTblRef(r) if r.rtindex == rti);
        if let Some(place) = list.iter().position(is_own) {
            list.remove(place);
        }
    }
    if list.is_empty() {
        return Ok(());
    }
    if inner.set_operations.is_some() {
        let message = "conditional UNION/INTERSECT/EXCEPT statements are not implemented";
        return Err(unsupported(message));
    }
    if query.has_sub_links && !inner.has_sub_links {
        inner.has_sub_links = has_sublink(&list);
    }
    own.fromlist.splice(0..0, list);
    Ok(())
}

/// Puts the queries of the `WITH` of the command in an action.
fn add_ctes(query: &Query, inner: &mut Query, is_select: bool) -> SqlResult<()> {
    let name = |node: &Node| match node {
        Node::CommonTableExpr(cte) => cte.ctename.clone(),
        _ => None,
    };
    if query.cte_list.is_empty() {
        return Ok(());
    }
    for of in query.cte_list.iter().filter_map(name) {
        if inner.cte_list.iter().filter_map(name).any(|own| own == of) {
            return Err(unsupported(format!(
                "WITH query name \"{of}\" appears in both a rule action and the query being rewritten"
            )));
        }
    }
    inner.cte_list.extend(query.cte_list.iter().cloned());
    inner.has_recursive |= query.has_recursive;
    inner.has_modifying_cte |= query.has_modifying_cte;
    if inner.has_modifying_cte && is_select {
        return Err(unsupported(
            "INSERT ... SELECT rule actions are not supported for queries having data-modifying statements in WITH",
        ));
    }
    Ok(())
}

/// Leaves in the action the `RETURNING` of the command over the rows that of the action gives.
fn set_returning_list(
    s: &mut Session,
    query: &Query,
    action: &mut Query,
    returning: &mut bool,
) -> SqlResult<()> {
    let has_both = !action.returning_list.is_empty() && !query.returning_list.is_empty();
    let selects = |c: &OnConflictAction| *c == OnConflictAction::OnconflictSelect;
    if !has_both && action.on_conflict.as_ref().is_some_and(|c| selects(&c.action)) {
        let message = "ON CONFLICT DO SELECT requires a RETURNING clause";
        return Err(SqlError::new(states::SYNTAX_ERROR, message).detail(
            "A rule action is INSERT ... ON CONFLICT DO SELECT, which requires a RETURNING clause.",
        ));
    }
    if !has_both {
        action.returning_list.clear();
        return Ok(());
    }
    if std::mem::replace(returning, true) {
        return Err(unsupported("cannot have RETURNING lists in multiple rules"));
    }
    let own = std::mem::replace(&mut action.returning_list, query.returning_list.clone());
    let how = Replacement {
        varno: query.result_relation,
        entry: entry(query, query.result_relation)?,
        list: &own,
        result: action.result_relation,
        missing: Missing::Error,
    };
    replace_vars(s, &mut action.returning_list, &how, &mut action.has_sub_links)?;
    action.returning_old_alias.clone_from(&query.returning_old_alias);
    action.returning_new_alias.clone_from(&query.returning_new_alias);
    if query.has_sub_links && !action.has_sub_links {
        action.has_sub_links = has_sublink(&action.returning_list);
    }
    Ok(())
}
