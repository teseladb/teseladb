//! Translated from transformLockingClause of parser/analyze.c of the reference (see NOTICE): `FOR UPDATE` and the like.

use teseladb_rel_core::{SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    ACL_SELECT_FOR_UPDATE, LockClauseStrength, LockWaitPolicy, LockingClause, Node, Query, RTEKind,
    RangeTblEntry, RangeVar, RowMarkClause,
};

use super::nodes;
use crate::analyze::state::ParseState;

/// How the messages call a lock of rows.
pub fn lock_name(strength: LockClauseStrength) -> &'static str {
    match strength {
        LockClauseStrength::LcsNone => "FOR some",
        LockClauseStrength::LcsForkeyshare => "FOR KEY SHARE",
        LockClauseStrength::LcsForshare => "FOR SHARE",
        LockClauseStrength::LcsFornokeyupdate => "FOR NO KEY UPDATE",
        LockClauseStrength::LcsForupdate => "FOR UPDATE",
    }
}

/// Fails for a query whose rows are not those of its tables.
pub fn check_select_locking(query: &Query, strength: LockClauseStrength) -> SqlResult<()> {
    let has_groups = !query.group_clause.is_empty() || !query.grouping_sets.is_empty();
    let refused = [
        (query.set_operations.is_some(), "UNION/INTERSECT/EXCEPT"),
        (!query.distinct_clause.is_empty(), "DISTINCT clause"),
        (has_groups, "GROUP BY clause"),
        (query.having_qual.is_some(), "HAVING clause"),
        (query.has_aggs, "aggregate functions"),
        (query.has_window_funcs, "window functions"),
        (query.has_target_sr_fs, "set-returning functions in the target list"),
    ];
    let Some((_, what)) = refused.into_iter().find(|(given, _)| *given) else { return Ok(()) };
    let message = format!("{} is not allowed with {what}", lock_name(strength));
    Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message))
}

/// The entries of a query are still in the state while its rows are locked.
pub(super) fn lock_rows(p: &mut ParseState<'_>, query: &mut Query) -> SqlResult<()> {
    let clauses = std::mem::take(&mut p.top.locking);
    if clauses.is_empty() {
        return Ok(());
    }
    query.rtable = nodes(std::mem::take(&mut p.top.rtable));
    query.rteperminfos = nodes(std::mem::take(&mut p.top.permissions));
    for clause in &clauses {
        lock(p, query, clause, false)?;
    }
    for node in std::mem::take(&mut query.rtable) {
        if let Node::RangeTblEntry(entry) = node {
            p.top.rtable.push(*entry);
        }
    }
    for node in std::mem::take(&mut query.rteperminfos) {
        if let Node::RTEPermissionInfo(permission) = node {
            p.top.permissions.push(*permission);
        }
    }
    Ok(())
}

/// The name a clause can lock an entry by; `None` when it has none.
fn name_of(entry: &RangeTblEntry) -> Option<&str> {
    if entry.alias.is_none() {
        match entry.rtekind {
            RTEKind::RteJoin => return entry.join_using_alias.as_deref()?.aliasname.as_deref(),
            RTEKind::RteSubquery | RTEKind::RteValues => return None,
            _ => {}
        }
    }
    entry.eref.as_deref()?.aliasname.as_deref()
}

fn lock(
    p: &ParseState<'_>,
    query: &mut Query,
    clause: &LockingClause,
    pushed_down: bool,
) -> SqlResult<()> {
    check_select_locking(query, clause.strength)?;
    if clause.locked_rels.is_empty() {
        for place in 0..query.rtable.len() {
            lock_entry(p, query, place, clause, pushed_down)?;
        }
        return Ok(());
    }
    let name = lock_name(clause.strength);
    for rel in &clause.locked_rels {
        let Node::RangeVar(rel) = rel else { continue };
        if rel.catalogname.is_some() || rel.schemaname.is_some() {
            let message = format!("{name} must specify unqualified relation names");
            return Err(p.error(states::SYNTAX_ERROR, message, rel.location));
        }
        let is = |node: &Node| match node {
            Node::RangeTblEntry(e) => e.in_from_cl && name_of(e) == rel.relname.as_deref(),
            _ => false,
        };
        let Some(place) = query.rtable.iter().position(is) else {
            let table = rel.relname.as_deref().unwrap_or_default();
            let message = format!("relation \"{table}\" in {name} clause not found in FROM clause");
            return Err(p.error(states::UNDEFINED_TABLE, message, rel.location));
        };
        check_lockable(p, &query.rtable[place], rel, name)?;
        lock_entry(p, query, place, clause, pushed_down)?;
    }
    Ok(())
}

fn check_lockable(p: &ParseState<'_>, node: &Node, rel: &RangeVar, name: &str) -> SqlResult<()> {
    let Node::RangeTblEntry(entry) = node else { return Ok(()) };
    let what = match entry.rtekind {
        RTEKind::RteRelation | RTEKind::RteSubquery => return Ok(()),
        RTEKind::RteJoin => "a join",
        RTEKind::RteFunction => "a function",
        RTEKind::RteTablefunc => "a table function",
        RTEKind::RteValues => "VALUES",
        RTEKind::RteCte => "a WITH query",
        RTEKind::RteNamedtuplestore => "a named tuplestore",
        _ => return Err(SqlError::internal("unrecognized RTE type")),
    };
    let message = format!("{name} cannot be applied to {what}");
    Err(p.error(states::FEATURE_NOT_SUPPORTED, message, rel.location))
}

/// Locks the rows of an entry; those of a query are the ones of all its tables.
fn lock_entry(
    p: &ParseState<'_>,
    query: &mut Query,
    place: usize,
    clause: &LockingClause,
    pushed_down: bool,
) -> SqlResult<()> {
    let Node::RangeTblEntry(entry) = &mut query.rtable[place] else { return Ok(()) };
    if !entry.in_from_cl {
        return Ok(());
    }
    let index = entry.perminfoindex as usize;
    let rti = place as u32 + 1;
    match entry.rtekind {
        RTEKind::RteRelation => {
            apply_locking(query, rti, clause.strength, clause.wait_policy, pushed_down);
            let permission = index.checked_sub(1).and_then(|n| query.rteperminfos.get_mut(n));
            if let Some(Node::RTEPermissionInfo(permission)) = permission {
                permission.required_perms |= ACL_SELECT_FOR_UPDATE;
            }
        }
        RTEKind::RteSubquery => {
            if let Some(inner) = &mut entry.subquery {
                let all = LockingClause { locked_rels: Vec::new(), ..clause.clone() };
                lock(p, inner, &all, true)?;
            }
            apply_locking(query, rti, clause.strength, clause.wait_policy, pushed_down);
        }
        _ => {}
    }
    Ok(())
}

/// Remembers that the rows of an entry are locked. Of two locks the strongest counts, and the one that waits less.
pub fn apply_locking(
    query: &mut Query,
    rti: u32,
    strength: LockClauseStrength,
    wait_policy: LockWaitPolicy,
    pushed_down: bool,
) {
    if !pushed_down {
        query.has_for_update = true;
    }
    for mark in &mut query.row_marks {
        if let Node::RowMarkClause(mark) = mark
            && mark.rti == rti
        {
            if mark.strength as i32 <= strength as i32 {
                mark.strength = strength;
            }
            if mark.wait_policy as i32 <= wait_policy as i32 {
                mark.wait_policy = wait_policy;
            }
            mark.pushed_down &= pushed_down;
            return;
        }
    }
    query.row_marks.push(RowMarkClause { rti, strength, wait_policy, pushed_down }.into());
}
