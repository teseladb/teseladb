//! Translated from fireRIRrules, ApplyRetrieveRule and markQueryForLocking of rewrite/rewriteHandler.c of the reference
//! (see NOTICE): the views of a query changed for their own queries, and the policies of its tables.

use teseladb_rel_core::ids::pg_class::{
    RELKIND_MATVIEW, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, RELROWSECURITY,
};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::Policies;
use teseladb_rel_nodes::{
    ACL_SELECT_FOR_UPDATE, CmdType, Node, Query, RTEKind, RowMarkClause, TargetEntry,
};

use super::locks::{acquire_rewrite_locks, acquire_sublink_locks};
use super::manip::{
    change_vars, each_sublink, each_sublink_of_query, entry, entry_mut, entry_used_in_query,
    inner_query, permission, row_mark,
};
use super::rules::{Rule, check_restricted, is_security_view, rules_of};
use super::search_cycle::expand_search_and_cycle;
use crate::analyze::relation::{shown_columns, whole_row};
use crate::analyze::statement::apply_locking;

fn recursion(what: &str, relation: &Relation) -> SqlError {
    let message =
        format!("infinite recursion detected in {what} for relation \"{}\"", relation.name);
    SqlError::new(states::INVALID_OBJECT_DEFINITION, message)
}

/// Puts the queries of the views in the place of their names, in all the parts of a query, and the conditions of the
/// policies in the tables. `active` has the views being expanded.
pub(super) fn retrieve_rules(
    s: &mut Session,
    query: &mut Query,
    active: &mut Vec<Oid>,
) -> SqlResult<()> {
    s.check_stack()?;
    let result = query.result_relation;
    for cte in &mut query.cte_list {
        if let Node::CommonTableExpr(cte) = cte
            && (cte.search_clause.is_some() || cte.cycle_clause.is_some())
        {
            expand_search_and_cycle(s, cte)?;
        }
    }
    // A view that is written puts one more entry at the end.
    let mut rti = 0;
    while (rti as usize) < query.rtable.len() {
        rti += 1;
        let of = entry_mut(query, rti)?;
        if of.rtekind == RTEKind::RteSubquery {
            if let Some(inner) = &mut of.subquery {
                retrieve_rules(s, inner, active)?;
                let depends = inner.has_row_security;
                query.has_row_security |= depends;
            }
            continue;
        }
        // The rows of a materialized view are its own.
        if of.rtekind != RTEKind::RteRelation || of.relkind == RELKIND_MATVIEW {
            continue;
        }
        let relid = of.relid;
        // It is only the row that could not be inserted.
        if query.on_conflict.as_ref().is_some_and(|c| c.excl_rel_index == rti) {
            continue;
        }
        if rti == query.result_relation && rti != result {
            continue;
        }
        let relation = s.relation(relid)?;
        let rules = rules_of(s, &relation)?;
        let mut rules = rules.iter().filter(|r| r.event == CmdType::CmdSelect).peekable();
        if rules.peek().is_none()
            || (rti != query.result_relation && !entry_used_in_query(query, rti))
        {
            continue;
        }
        if active.contains(&relid) {
            return Err(recursion("rules", &relation));
        }
        active.push(relid);
        for rule in rules {
            apply_retrieve_rule(s, query, rule, rti, &relation, active)?;
        }
        active.pop();
    }
    for cte in &mut query.cte_list {
        if let Node::CommonTableExpr(cte) = cte {
            let inner = inner_query(&mut cte.ctequery)?;
            retrieve_rules(s, inner, active)?;
            query.has_row_security |= inner.has_row_security;
        }
    }
    if query.has_sub_links {
        let mut depends = false;
        each_sublink_of_query(query, &mut |inner| {
            retrieve_rules(s, inner, active)?;
            depends |= inner.has_row_security;
            Ok(())
        })?;
        query.has_row_security |= depends;
    }
    for rti in 1..=query.rtable.len() as i32 {
        apply_policies(s, query, rti, active)?;
    }
    Ok(())
}

/// Puts the policies of a table in its entry.
fn apply_policies(
    s: &mut Session,
    query: &mut Query,
    rti: i32,
    active: &mut Vec<Oid>,
) -> SqlResult<()> {
    let of = entry(query, rti)?;
    let is_table = matches!(of.relkind, RELKIND_RELATION | RELKIND_PARTITIONED_TABLE);
    if of.rtekind != RTEKind::RteRelation || !is_table {
        return Ok(());
    }
    let relation = s.relation(of.relid)?;
    if !relation.row.bool(RELROWSECURITY)? {
        return Ok(());
    }
    let Policies(ask) = *s.slot::<Policies>();
    let mut found = ask(s, query, rti)?;
    if found.sublinks && !(found.quals.is_empty() && found.checks.is_empty()) {
        if active.contains(&relation.oid) {
            return Err(recursion("policy", &relation));
        }
        active.push(relation.oid);
        acquire_sublink_locks(s, &mut found.quals)?;
        acquire_sublink_locks(s, &mut found.checks)?;
        each_sublink(&mut found.quals, &mut |inner| retrieve_rules(s, inner, active))?;
        each_sublink(&mut found.checks, &mut |inner| retrieve_rules(s, inner, active))?;
        active.pop();
    }
    entry_mut(query, rti)?.security_quals.splice(0..0, found.quals);
    query.with_check_options.splice(0..0, found.checks);
    query.has_row_security |= found.depends;
    query.has_sub_links |= found.sublinks;
    Ok(())
}

fn apply_retrieve_rule(
    s: &mut Session,
    query: &mut Query,
    rule: &Rule,
    rti: i32,
    view: &Relation,
    active: &mut Vec<Oid>,
) -> SqlResult<()> {
    let [action] = &rule.actions[..] else {
        return Err(SqlError::internal("expected just one rule action"));
    };
    if rule.qual.is_some() {
        return Err(SqlError::internal("cannot handle qualified ON SELECT rule"));
    }
    check_restricted(s, view)?;
    if rti == query.result_relation {
        match query.command_type {
            // The rows of a view are not read to insert.
            CmdType::CmdInsert => return Ok(()),
            CmdType::CmdUpdate | CmdType::CmdDelete | CmdType::CmdMerge => {
                // A trigger writes the view: the entry that is read becomes its query and another one stays to be written,
                // with the whole old row for the trigger.
                let written = entry(query, rti)?.clone();
                let row = whole_row(s, &written, rti, 0, false)?;
                query.rtable.push(written.into());
                query.result_relation = query.rtable.len() as i32;
                change_vars(&mut query.returning_list, rti, query.result_relation);
                let resno = i16::try_from(query.target_list.len() + 1).unwrap_or(i16::MAX);
                let column = TargetEntry {
                    expr: Some(row.into()),
                    resno,
                    resname: Some("wholerow".to_owned()),
                    resjunk: true,
                    ..TargetEntry::default()
                };
                query.target_list.push(column.into());
            }
            other => {
                let message = format!("unrecognized commandType: {}", other as i32);
                return Err(SqlError::internal(message));
            }
        }
    }
    let mark = row_mark(query, rti).cloned();
    let mut action = action.clone();
    acquire_rewrite_locks(s, &mut action, true, mark.is_some())?;
    if let Some(mark) = &mark {
        mark_for_locking(&mut action, mark)?;
    }
    retrieve_rules(s, &mut action, active)?;
    query.has_row_security |= action.has_row_security;
    let columns = shown_columns(&action.target_list).count();
    let of = entry_mut(query, rti)?;
    of.rtekind = RTEKind::RteSubquery;
    of.subquery = Some(Box::new(action));
    of.security_barrier = is_security_view(view)?;
    of.tablesample = None;
    of.inh = false;
    // A view can have got columns after the query was kept.
    if let Some(names) = &mut of.eref {
        while names.colnames.len() < columns {
            names.colnames.push(Node::string("?column?"));
        }
    }
    Ok(())
}

/// The entries of a list of `FROM`, in their order.
fn entries_of(node: &Node, found: &mut Vec<i32>) -> SqlResult<()> {
    match node {
        Node::RangeTblRef(reference) => found.push(reference.rtindex),
        Node::FromExpr(from) => from.fromlist.iter().try_for_each(|n| entries_of(n, found))?,
        Node::JoinExpr(join) => {
            [&join.larg, &join.rarg]
                .into_iter()
                .flatten()
                .try_for_each(|n| entries_of(n, found))?;
        }
        _ => {
            let message = format!("unrecognized node type: {}", node.tag());
            return Err(SqlError::internal(message));
        }
    }
    Ok(())
}

/// Locks the rows of the tables of a view as those of the view are.
fn mark_for_locking(query: &mut Query, mark: &RowMarkClause) -> SqlResult<()> {
    let mut entries = Vec::new();
    for node in query.jointree.iter().flat_map(|from| &from.fromlist) {
        entries_of(node, &mut entries)?;
    }
    for rti in entries {
        let kind = entry(query, rti)?.rtekind;
        if !matches!(kind, RTEKind::RteRelation | RTEKind::RteSubquery) {
            continue;
        }
        apply_locking(query, rti as u32, mark.strength, mark.wait_policy, true);
        if kind == RTEKind::RteRelation {
            permission(query, rti)?.required_perms |= ACL_SELECT_FOR_UPDATE;
        } else if let Some(inner) = &mut entry_mut(query, rti)?.subquery {
            mark_for_locking(inner, mark)?;
        }
    }
    Ok(())
}
