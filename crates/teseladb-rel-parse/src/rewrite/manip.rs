//! Translated from rewrite/rewriteManip.c of the reference (see NOTICE): changes to the columns and the aggregates of an
//! expression.

use teseladb_rel_core::{SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    Bitmapset, BoolExpr, BoolExprType, BoolTestType, BooleanTest, CmdType, Flow, Node, ParamKind,
    Query, RTEKind, RTEPermissionInfo, RangeTblEntry, RowMarkClause, TargetEntry, VarReturningType,
    Visit, VisitorMut,
};

use crate::analyze::walk::{Step, change, change_query, look, look_query, parts_mut};

/// The entry of a query with a number, from 1.
pub(super) fn entry(query: &Query, rti: i32) -> SqlResult<&RangeTblEntry> {
    let found = usize::try_from(rti - 1).ok().and_then(|n| query.rtable.get(n));
    match found {
        Some(Node::RangeTblEntry(entry)) => Ok(entry),
        _ => Err(SqlError::internal(format!("the query has no entry {rti}"))),
    }
}

/// The same, to change it.
pub(crate) fn entry_mut(query: &mut Query, rti: i32) -> SqlResult<&mut RangeTblEntry> {
    let found = usize::try_from(rti - 1).ok().and_then(|n| query.rtable.get_mut(n));
    match found {
        Some(Node::RangeTblEntry(entry)) => Ok(entry),
        _ => Err(SqlError::internal(format!("the query has no entry {rti}"))),
    }
}

/// `getRTEPermissionInfo`: the privileges the entry with a number needs.
pub(super) fn permission(query: &mut Query, rti: i32) -> SqlResult<&mut RTEPermissionInfo> {
    let (index, relid) = {
        let entry = entry(query, rti)?;
        (entry.perminfoindex, entry.relid)
    };
    let found = (index as usize).checked_sub(1).and_then(|n| query.rteperminfos.get_mut(n));
    match found {
        Some(Node::RTEPermissionInfo(info)) if info.relid == relid => Ok(info),
        _ => {
            let message = format!("invalid perminfoindex {index} in RTE with relid {relid}");
            Err(SqlError::internal(message))
        }
    }
}

/// The columns of a list.
pub(super) fn columns_mut(list: &mut [Node]) -> impl Iterator<Item = &mut TargetEntry> {
    list.iter_mut().filter_map(|n| match n {
        Node::TargetEntry(column) => Some(&mut **column),
        _ => None,
    })
}

/// `get_tle_by_resno`: the column of a list with a number.
pub(super) fn column_numbered(list: &[Node], resno: i16) -> Option<&TargetEntry> {
    list.iter().find_map(|n| match n {
        Node::TargetEntry(column) if column.resno == resno => Some(&**column),
        _ => None,
    })
}

/// `get_parse_rowmark`: how the rows of an entry are locked.
pub(super) fn row_mark(query: &Query, rti: i32) -> Option<&RowMarkClause> {
    query.row_marks.iter().find_map(|mark| match mark {
        Node::RowMarkClause(mark) if mark.rti as i32 == rti => Some(&**mark),
        _ => None,
    })
}

/// The query in a field that holds one.
pub(super) fn inner_query(node: &mut Option<Node>) -> SqlResult<&mut Query> {
    match node {
        Some(Node::Query(query)) => Ok(query),
        _ => Err(SqlError::internal("a subquery was not analysed")),
    }
}

/// Whether an expression has a subquery.
pub fn has_sublink(tree: &impl Visit) -> bool {
    look(tree, &mut |node, _| match node {
        Node::SubLink(_) => Step::Stop,
        Node::Query(_) => Step::Over,
        _ => Step::Into,
    })
}

struct SubLinks<'a> {
    run: &'a mut dyn FnMut(&mut Query) -> SqlResult<()>,
    error: Option<SqlError>,
}

impl VisitorMut for SubLinks<'_> {
    fn node(&mut self, node: &mut Node) -> Flow {
        if let Node::SubLink(link) = node
            && let Err(error) = inner_query(&mut link.subselect).and_then(|q| (self.run)(q))
        {
            self.error = Some(error);
            return Flow::Break(());
        }
        node.visit_children_mut(self)
    }

    fn enter_query(&mut self, _: &mut Query) -> std::ops::ControlFlow<(), bool> {
        std::ops::ControlFlow::Continue(false)
    }
}

/// Runs something on each subquery of an expression, not on those inside them.
pub(super) fn each_sublink(
    tree: &mut impl Visit,
    run: &mut dyn FnMut(&mut Query) -> SqlResult<()>,
) -> SqlResult<()> {
    let mut links = SubLinks { run, error: None };
    let _ = tree.visit_mut(&mut links);
    links.error.map_or(Ok(()), Err)
}

/// The same for the expressions of a query, leaving out those of its `FROM` and its `WITH`.
pub(super) fn each_sublink_of_query(
    query: &mut Query,
    run: &mut dyn FnMut(&mut Query) -> SqlResult<()>,
) -> SqlResult<()> {
    let mut links = SubLinks { run, error: None };
    let _ = parts_mut(query, &mut links);
    links.error.map_or(Ok(()), Err)
}

/// `CombineRangeTables`: puts the entries of a range table, with their privileges, after those of a query.
pub(super) fn append_entries(query: &mut Query, mut entries: Vec<Node>, permissions: Vec<Node>) {
    let offset = query.rteperminfos.len() as u32;
    for entry in &mut entries {
        if let Node::RangeTblEntry(entry) = entry
            && entry.perminfoindex > 0
        {
            entry.perminfoindex += offset;
        }
    }
    query.rteperminfos.extend(permissions);
    query.rtable.extend(entries);
}

fn offset_node(node: &mut Node, level: u32, offset: i32) -> Step {
    match node {
        Node::Var(var) => {
            if var.varlevelsup == level {
                var.varno += offset;
                let moved = var.varnullingrels.iter().map(|n| n + offset as usize);
                var.varnullingrels = set_of(moved);
                if var.varnosyn > 0 {
                    var.varnosyn += offset as u32;
                }
            }
            return Step::Over;
        }
        Node::CurrentOfExpr(current) if level == 0 => current.cvarno += offset as u32,
        Node::RangeTblRef(reference) if level == 0 => reference.rtindex += offset,
        Node::JoinExpr(join) if level == 0 && join.rtindex != 0 => join.rtindex += offset,
        _ => {}
    }
    Step::Into
}

fn set_of(members: impl Iterator<Item = usize>) -> Bitmapset {
    members.fold(Bitmapset::new(), |mut set, member| {
        set.insert(member);
        set
    })
}

/// `OffsetVarNodes`: moves the entries an expression names that many places.
pub fn offset_vars(tree: &mut impl Visit, offset: i32) {
    change(tree, &mut |node, level| offset_node(node, level, offset));
}

/// The same for all a query says of its own entries.
pub fn offset_vars_of_query(query: &mut Query, offset: i32) {
    renumber(query, &|rti| if rti == 0 { 0 } else { rti + offset });
    change_query(query, &mut |node, level| offset_node(node, level, offset));
}

/// Changes the numbers of entries that a query has outside its expressions.
fn renumber(query: &mut Query, to: &dyn Fn(i32) -> i32) {
    query.result_relation = to(query.result_relation);
    query.merge_target_relation = to(query.merge_target_relation);
    if let Some(conflict) = &mut query.on_conflict {
        conflict.excl_rel_index = to(conflict.excl_rel_index);
    }
    for mark in &mut query.row_marks {
        if let Node::RowMarkClause(mark) = mark {
            mark.rti = to(mark.rti as i32) as u32;
        }
    }
}

fn change_node(node: &mut Node, level: u32, old: i32, new: i32) -> Step {
    match node {
        Node::Var(var) => {
            if var.varlevelsup == level {
                if var.varno == old {
                    var.varno = new;
                }
                if var.varnullingrels.remove(old as usize) {
                    var.varnullingrels.insert(new as usize);
                }
                if var.varnosyn as i32 == old {
                    var.varnosyn = new as u32;
                }
            }
            return Step::Over;
        }
        Node::CurrentOfExpr(current) if level == 0 && current.cvarno as i32 == old => {
            current.cvarno = new as u32;
        }
        Node::RangeTblRef(reference) if level == 0 && reference.rtindex == old => {
            reference.rtindex = new;
        }
        Node::JoinExpr(join) if level == 0 && join.rtindex == old => join.rtindex = new,
        _ => {}
    }
    Step::Into
}

/// `ChangeVarNodes`: puts an entry in the place of another in an expression.
pub fn change_vars(tree: &mut impl Visit, old: i32, new: i32) {
    change(tree, &mut |node, level| change_node(node, level, old, new));
}

/// The same for all a query says of its own entries.
pub fn change_vars_of_query(query: &mut Query, old: i32, new: i32) {
    renumber(query, &|rti| if rti == old { new } else { rti });
    change_query(query, &mut |node, level| change_node(node, level, old, new));
}

/// `SetVarReturningType`: makes the columns of the changed table be of its old or its new row.
pub(super) fn set_returning(tree: &mut impl Visit, result: i32, returning: VarReturningType) {
    change(tree, &mut |node, level| {
        if let Node::Var(var) = node
            && var.varno == result
            && var.varlevelsup == level
        {
            var.varreturningtype = returning;
        }
        Step::Into
    });
}

fn uses(node: &Node, level: u32, rti: i32) -> Step {
    let found = match node {
        Node::Var(var) => {
            let own = var.varlevelsup == level;
            own && (var.varno == rti || var.varnullingrels.contains(rti as usize))
        }
        Node::CurrentOfExpr(current) => level == 0 && current.cvarno as i32 == rti,
        Node::RangeTblRef(reference) => level == 0 && reference.rtindex == rti,
        Node::JoinExpr(join) => level == 0 && join.rtindex == rti,
        _ => false,
    };
    if found { Step::Stop } else { Step::Into }
}

/// `rangeTableEntry_used`: whether an expression names an entry.
pub fn entry_used(tree: &impl Visit, rti: i32) -> bool {
    look(tree, &mut |node, level| uses(node, level, rti))
}

/// The same for a query.
pub fn entry_used_in_query(query: &Query, rti: i32) -> bool {
    look_query(query, &mut |node, level| uses(node, level, rti))
}

/// Whether an expression has a column of a multiple assignment.
pub(super) fn has_multiexpr(tree: &impl Visit) -> bool {
    look(tree, &mut |node, _| match node {
        Node::Param(p) if p.paramkind == ParamKind::ParamMultiexpr => Step::Stop,
        Node::Query(_) => Step::Over,
        _ => Step::Into,
    })
}

/// The entry of the old row in the action of a rule.
pub const OLD_VARNO: i32 = 1;
/// The entry of the new row.
pub const NEW_VARNO: i32 = 2;

/// `getInsertSelectQuery`: where the action of a rule has the old and the new row. In an `INSERT … SELECT` it is the
/// `SELECT`, whose entry this gives; otherwise it is the action itself.
pub fn select_of_insert(action: &Query) -> SqlResult<Option<i32>> {
    if action.command_type != CmdType::CmdInsert || has_placeholders(action) {
        return Ok(None);
    }
    let missing = || SqlError::internal("expected to find SELECT subquery");
    let from = action.jointree.as_ref().map(|j| j.fromlist.as_slice()).unwrap_or_default();
    let [Node::RangeTblRef(reference)] = from else { return Err(missing()) };
    let select = entry(action, reference.rtindex)?;
    let select = select.subquery.as_deref().filter(|_| select.rtekind == RTEKind::RteSubquery);
    let select = select.filter(|q| q.command_type == CmdType::CmdSelect).ok_or_else(missing)?;
    if has_placeholders(select) {
        return Ok(Some(reference.rtindex));
    }
    Err(SqlError::internal("could not find rule placeholders"))
}

fn has_placeholders(query: &Query) -> bool {
    let is = |rti: i32, name: &str| {
        let eref = entry(query, rti).ok().and_then(|e| e.eref.as_deref());
        eref.and_then(|a| a.aliasname.as_deref()) == Some(name)
    };
    is(OLD_VARNO, "old") && is(NEW_VARNO, "new")
}

/// `make_and_qual`: both conditions.
fn and_qual(first: Option<Node>, second: Node) -> Node {
    let Some(first) = first else { return second };
    let args = vec![first, second];
    BoolExpr { boolop: BoolExprType::AndExpr, args, location: -1 }.into()
}

/// `AddQual`: one more condition for the rows of a query.
pub fn add_qual(query: &mut Query, qual: Option<&Node>) -> SqlResult<()> {
    let Some(qual) = qual else { return Ok(()) };
    let unsupported = |message| Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message));
    if query.command_type == CmdType::CmdUtility {
        // A `NOTIFY` runs whatever the condition says.
        if matches!(query.utility_stmt, Some(Node::NotifyStmt(_))) {
            return Ok(());
        }
        return unsupported("conditional utility statements are not implemented");
    }
    if query.set_operations.is_some() {
        return unsupported("conditional UNION/INTERSECT/EXCEPT statements are not implemented");
    }
    let from = query.jointree.as_mut();
    let from = from.ok_or_else(|| SqlError::internal("a query has no FROM"))?;
    from.quals = Some(and_qual(from.quals.take(), qual.clone()));
    query.has_sub_links = query.has_sub_links || has_sublink(qual);
    Ok(())
}

/// `AddInvertedQual`: the rows for which a condition is not true.
pub fn add_inverted_qual(query: &mut Query, qual: Node) -> SqlResult<()> {
    let booltesttype = BoolTestType::IsNotTrue;
    let inverted = BooleanTest { arg: Some(qual), booltesttype, location: -1 };
    add_qual(query, Some(&inverted.into()))
}

/// Puts `up` more queries around an expression: what is of a query that is `min` or more levels up goes that much further.
pub fn increment_levels(tree: &mut impl Visit, up: u32, min: u32) -> SqlResult<()> {
    let mut is_current_of = false;
    change(tree, &mut |node, inner| {
        let min = min + inner;
        let raise = |level: &mut u32| {
            if *level >= min {
                *level += up;
            }
        };
        match node {
            Node::Var(var) => {
                raise(&mut var.varlevelsup);
                return Step::Over;
            }
            Node::CurrentOfExpr(_) if min == 0 => {
                is_current_of = true;
                return Step::Stop;
            }
            Node::CurrentOfExpr(_) => return Step::Over,
            Node::Aggref(aggregate) => raise(&mut aggregate.agglevelsup),
            Node::GroupingFunc(grouping) => raise(&mut grouping.agglevelsup),
            Node::PlaceHolderVar(holder) => raise(&mut holder.phlevelsup),
            Node::ReturningExpr(returning) => {
                let mut level = returning.retlevelsup.unsigned_abs();
                raise(&mut level);
                returning.retlevelsup = level as i32;
            }
            Node::RangeTblEntry(entry) if entry.rtekind == RTEKind::RteCte => {
                raise(&mut entry.ctelevelsup);
            }
            _ => {}
        }
        Step::Into
    });
    if is_current_of {
        return Err(SqlError::internal("cannot push down CurrentOfExpr"));
    }
    Ok(())
}
