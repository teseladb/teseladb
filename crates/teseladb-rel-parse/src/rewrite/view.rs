//! Translated from view_query_is_auto_updatable, view_cols_are_auto_updatable, relation_is_updatable and
//! error_view_not_updatable of rewrite/rewriteHandler.c of the reference (see NOTICE): which views can be written as the
//! table they read.

use teseladb_rel_core::ids::pg_class::{
    RELKIND_FOREIGN_TABLE, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, RELKIND_VIEW,
};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Bitmapset, CmdType, Node, Query, RTEKind, RangeTblEntry, TargetEntry};

use super::locks::ACCESS_SHARE;
use super::manip::{column_numbered, entry};
use super::rules::{InsteadTriggers, merge_actions, rules_of, view_query};
use crate::analyze::relation::FIRST_LOW_INVALID_ATTRIBUTE;

/// The member of a set of columns for a number.
pub(super) fn member(number: i32) -> usize {
    usize::try_from(number - i32::from(FIRST_LOW_INVALID_ATTRIBUTE)).unwrap_or_default()
}

/// The only entry a view reads.
pub(super) fn base_index(query: &Query) -> Option<i32> {
    match query.jointree.as_ref().map(|from| from.fromlist.as_slice()) {
        Some([Node::RangeTblRef(reference)]) => Some(reference.rtindex),
        _ => None,
    }
}

const NOT_A_TABLE: &str =
    "Views that do not select from a single table or view are not automatically updatable.";

/// `view_col_is_auto_updatable`: why a column of a view cannot be written.
fn column_problem(base: i32, column: &TargetEntry) -> Option<&'static str> {
    if column.resjunk {
        return Some("Junk view columns are not updatable.");
    }
    let var = match &column.expr {
        Some(Node::Var(var)) if var.varno == base && var.varlevelsup == 0 => var,
        _ => {
            return Some(
                "View columns that are not columns of their base relation are not updatable.",
            );
        }
    };
    match var.varattno {
        ..0 => Some("View columns that refer to system columns are not updatable."),
        0 => Some("View columns that return whole-row references are not updatable."),
        _ => None,
    }
}

fn columns(query: &Query) -> impl Iterator<Item = &TargetEntry> {
    query.target_list.iter().filter_map(|node| match node {
        Node::TargetEntry(column) => Some(&**column),
        _ => None,
    })
}

/// `view_query_is_auto_updatable`: why the rows of a view with a query cannot be written, or `None` when they can. With
/// `check_columns` some column has to be one that can be written.
pub fn query_problem(query: &Query, check_columns: bool) -> Option<&'static str> {
    if !query.distinct_clause.is_empty() {
        return Some("Views containing DISTINCT are not automatically updatable.");
    }
    if !query.group_clause.is_empty() || !query.grouping_sets.is_empty() {
        return Some("Views containing GROUP BY are not automatically updatable.");
    }
    if query.having_qual.is_some() {
        return Some("Views containing HAVING are not automatically updatable.");
    }
    if query.set_operations.is_some() {
        return Some(
            "Views containing UNION, INTERSECT, or EXCEPT are not automatically updatable.",
        );
    }
    if !query.cte_list.is_empty() {
        return Some("Views containing WITH are not automatically updatable.");
    }
    if query.limit_offset.is_some() || query.limit_count.is_some() {
        return Some("Views containing LIMIT or OFFSET are not automatically updatable.");
    }
    if query.has_aggs {
        return Some("Views that return aggregate functions are not automatically updatable.");
    }
    if query.has_window_funcs {
        return Some("Views that return window functions are not automatically updatable.");
    }
    if query.has_target_sr_fs {
        return Some("Views that return set-returning functions are not automatically updatable.");
    }
    let Some(base) = base_index(query) else { return Some(NOT_A_TABLE) };
    let is_table = |e: &RangeTblEntry| {
        let is_kind = matches!(
            e.relkind,
            RELKIND_RELATION | RELKIND_FOREIGN_TABLE | RELKIND_VIEW | RELKIND_PARTITIONED_TABLE
        );
        e.rtekind == RTEKind::RteRelation && is_kind
    };
    let Some(of) = entry(query, base).ok().filter(|e| is_table(e)) else {
        return Some(NOT_A_TABLE);
    };
    if of.tablesample.is_some() {
        return Some("Views containing TABLESAMPLE are not automatically updatable.");
    }
    if check_columns && columns(query).all(|column| column_problem(base, column).is_some()) {
        return Some("Views that have no updatable columns are not automatically updatable.");
    }
    None
}

/// For `Definitions::not_updatable`.
pub(crate) fn not_updatable(
    _: &mut Session,
    query: &Query,
    check_columns: bool,
) -> SqlResult<Option<String>> {
    Ok(query_problem(query, check_columns).map(str::to_owned))
}

/// `view_cols_are_auto_updatable`: the columns of a view that can be written, or the name of the first of the `wanted` ones
/// that cannot, and why.
pub(super) fn updatable_columns(
    query: &Query,
    wanted: &Bitmapset,
) -> Result<Bitmapset, (String, &'static str)> {
    let base = base_index(query).unwrap_or_default();
    let mut found = Bitmapset::new();
    for (column, number) in columns(query).zip(1..) {
        match column_problem(base, column) {
            None => {
                found.insert(member(number));
            }
            Some(why) if wanted.contains(member(number)) => {
                return Err((column.resname.clone().unwrap_or_default(), why));
            }
            Some(_) => {}
        }
    }
    Ok(found)
}

/// `adjust_view_column_set`: the columns of the table that some columns of its view are.
pub(super) fn base_columns(set: &Bitmapset, list: &[Node]) -> SqlResult<Bitmapset> {
    let mut found = Bitmapset::new();
    for column in set.iter() {
        let number = column as i32 + i32::from(FIRST_LOW_INVALID_ATTRIBUTE);
        if number == 0 {
            // The whole row is all its columns.
            for column in list {
                if let Node::TargetEntry(column) = column
                    && !column.resjunk
                    && let Some(Node::Var(var)) = &column.expr
                {
                    found.insert(member(i32::from(var.varattno)));
                }
            }
            continue;
        }
        found.insert(member(i32::from(base_number(list, number)?)));
    }
    Ok(found)
}

/// The number in the table of a column of its view.
pub(super) fn base_number(list: &[Node], number: i32) -> SqlResult<i16> {
    let column = i16::try_from(number).ok().and_then(|n| column_numbered(list, n));
    match column.filter(|c| !c.resjunk).and_then(|c| c.expr.as_ref()) {
        Some(Node::Var(var)) => Ok(var.varattno),
        _ => {
            let message = format!("attribute number {number} not found in view targetlist");
            Err(SqlError::internal(message))
        }
    }
}

/// The bit of a command in the answer of [`updatable_events`].
fn bit(command: CmdType) -> i32 {
    1 << command as i32
}

/// `relation_is_updatable`: the commands that can write a relation, a bit for each one with its number. `outer` has the
/// views being looked at and `include` the columns to look at, all if `None`.
pub fn updatable_events(
    s: &mut Session,
    oid: Oid,
    outer: &mut Vec<Oid>,
    include_triggers: bool,
    include: Option<&Bitmapset>,
) -> SqlResult<i32> {
    use CmdType::{CmdDelete, CmdInsert, CmdUpdate};
    let all = bit(CmdInsert) | bit(CmdUpdate) | bit(CmdDelete);
    s.check_stack()?;
    s.txn().lock_table(s, oid, ACCESS_SHARE, WaitPolicy::Block)?;
    let Some(relation) = s.catalog().relation(s, oid)? else { return Ok(0) };
    if outer.contains(&oid) {
        return Ok(0);
    }
    if matches!(relation.kind, RELKIND_RELATION | RELKIND_PARTITIONED_TABLE) {
        return Ok(all);
    }
    let mut events = 0;
    for rule in rules_of(s, &relation)?.iter() {
        if rule.is_instead && rule.qual.is_none() {
            events |= bit(rule.event) & all;
        }
    }
    if include_triggers {
        let triggers = InsteadTriggers::of(s, &relation)?;
        let of = |command| if triggers.has(command) { bit(command) } else { 0 };
        events |= of(CmdInsert) | of(CmdUpdate) | of(CmdDelete);
    }
    if events == all || relation.kind != RELKIND_VIEW {
        return Ok(events);
    }
    let query = view_query(s, &relation)?;
    if query_problem(&query, false).is_some() {
        return Ok(events);
    }
    let mut found = updatable_columns(&query, &Bitmapset::new()).unwrap_or_default();
    if let Some(include) = include {
        found = found.intersect(include);
    }
    let mut own = if found.is_empty() { bit(CmdDelete) } else { all };
    let base = entry(&query, base_index(&query).unwrap_or_default())?;
    if !matches!(base.relkind, RELKIND_RELATION | RELKIND_PARTITIONED_TABLE) {
        let columns = base_columns(&found, &query.target_list)?;
        outer.push(oid);
        own &= updatable_events(s, base.relid, outer, include_triggers, Some(&columns))?;
        outer.pop();
    }
    Ok(events | own)
}

/// `error_view_not_updatable`: the error of a command over a view that cannot be written.
pub(super) fn not_updatable_error(
    view: &Relation,
    triggers: InsteadTriggers,
    command: CmdType,
    actions: &[Node],
    detail: &str,
) -> SqlError {
    let is_merge = command == CmdType::CmdMerge;
    // Of a `MERGE` it is of its first action without a trigger.
    let is_missing = |c: &CmdType| *c != CmdType::CmdNothing && !triggers.has(*c);
    let first = || merge_actions(actions).map(|a| a.command_type).find(is_missing);
    let of = if is_merge { first() } else { Some(command) };
    let (verb, event, doing) = match of {
        Some(CmdType::CmdInsert) => ("insert into", "INSERT", "inserting into"),
        Some(CmdType::CmdUpdate) => ("update", "UPDATE", "updating"),
        Some(CmdType::CmdDelete) => ("delete from", "DELETE", "deleting from"),
        other => {
            let number = other.unwrap_or_default() as i32;
            return SqlError::internal(format!("unrecognized CmdType: {number}"));
        }
    };
    let hint = if is_merge {
        format!("To enable {doing} the view using MERGE, provide an INSTEAD OF {event} trigger.")
    } else {
        format!(
            "To enable {doing} the view, provide an INSTEAD OF {event} trigger or an unconditional ON {event} DO INSTEAD rule."
        )
    };
    let message = format!("cannot {verb} view \"{}\"", view.name);
    SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message).detail(detail).hint(hint)
}
