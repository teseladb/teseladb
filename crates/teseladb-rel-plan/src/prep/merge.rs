//! Translated from `transform_MERGE_to_join` of optimizer/prep/prepjointree.c and the part of optimizer/prep/preptlist.c of
//! the reference (see NOTICE) for `MERGE`: the table that is written and the source as a join, and the columns the actions
//! need from it.

use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{
    Alias, Bitmapset, CmdType, FromExpr, JoinExpr, JoinType, MergeMatchKind, Node, NullTest,
    NullTestType, Query, RTEKind, RangeTblEntry, RangeTblRef,
};

use super::jointree::{relids_in_jointree, unknown};
use super::tlist::{expand_insert, extract_update_colnos};
use crate::info::target::{entry, make_entry};
use crate::info::{Planner, RootId};
use crate::util::make::{and_clause, whole_row_var};
use crate::util::manip::add_nulling_relids;
use crate::util::var::{Pull, PullFlags, pull_var_clauses};

/// The placeholders whole. There are no aggregates in an action.
const PLACEHOLDERS: PullFlags =
    PullFlags { aggregates: Pull::Refuse, windows: Pull::Refuse, placeholders: Pull::Include };

/// Which rows have something to do, of those with a pair and those of each side without one.
fn join_type(query: &Query) -> JoinType {
    let does = |kind: MergeMatchKind| {
        query.merge_action_list.iter().any(|node| {
            matches!(node, Node::MergeAction(action)
                if action.match_kind == kind && action.command_type != CmdType::CmdNothing)
        })
    };
    let by_source = does(MergeMatchKind::MergeWhenNotMatchedBySource);
    match (by_source, does(MergeMatchKind::MergeWhenNotMatchedByTarget)) {
        (true, true) => JoinType::JoinFull,
        (true, false) => JoinType::JoinLeft,
        (false, true) => JoinType::JoinRight,
        (false, false) => JoinType::JoinInner,
    }
}

/// `transform_MERGE_to_join`.
pub fn transform_to_join(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let query = &mut p.st[root].parse;
    if query.command_type != CmdType::CmdMerge {
        return Ok(());
    }
    let jointype = join_type(query);
    let join = RangeTblEntry {
        rtekind: RTEKind::RteJoin,
        jointype,
        eref: Some(Box::new(Alias { aliasname: Some("*MERGE*".into()), ..Alias::default() })),
        in_from_cl: true,
        ..RangeTblEntry::default()
    };
    query.rtable.push(join.into());
    let joinrti = query.rtable.len() as i32;
    let from = query.jointree.get_or_insert_default();
    let target = FromExpr {
        fromlist: vec![RangeTblRef { rtindex: query.merge_target_relation }.into()],
        quals: from.quals.take(),
    };
    let source = from.fromlist.pop();
    let source = source.ok_or_else(|| SqlError::internal("a MERGE without its source"))?;
    let source_rti = match &source {
        Node::RangeTblRef(rel) => rel.rtindex,
        Node::JoinExpr(join) => join.rtindex,
        other => return Err(unknown(other)),
    };
    let source_relids = relids_in_jointree(&source, true, true)?;
    let expr = JoinExpr {
        jointype,
        larg: Some(target.into()),
        rarg: Some(source),
        quals: query.merge_join_condition.clone(),
        rtindex: joinrti,
        ..JoinExpr::default()
    };
    from.fromlist = vec![expr.into()];
    let join = Bitmapset::singleton(joinrti as usize);
    if matches!(jointype, JoinType::JoinRight | JoinType::JoinFull) {
        let target = Bitmapset::singleton(query.merge_target_relation as usize);
        for node in &mut query.target_list {
            add_nulling_relids(node, Some(&target), &join)?;
        }
    }
    if !matches!(jointype, JoinType::JoinLeft | JoinType::JoinFull) {
        query.merge_join_condition = None;
        return Ok(());
    }
    let mut exprs: Vec<&mut Node> = query.merge_join_condition.iter_mut().collect();
    exprs.extend(&mut query.returning_list);
    for node in &mut query.merge_action_list {
        let Node::MergeAction(action) = node else { continue };
        exprs.extend(action.qual.iter_mut().chain(&mut action.target_list));
    }
    for node in exprs {
        add_nulling_relids(node, Some(&source_relids), &join)?;
    }
    // The rows without a pair in the source are told by its columns.
    let rte = p.st[root].rte(source_rti)?.clone();
    let mut row = whole_row_var(p.s, &rte, source_rti)?;
    if let Node::Var(var) = &mut row {
        var.varnullingrels = join;
    }
    let is_there = NullTest {
        arg: Some(row),
        nulltesttype: NullTestType::IsNotNull,
        argisrow: false,
        location: -1,
    };
    let query = &mut p.st[root].parse;
    query.merge_join_condition = Some(match query.merge_join_condition.take() {
        Some(condition) => and_clause(vec![is_there.into(), condition]),
        None => is_there.into(),
    });
    Ok(())
}

/// The part of `preprocess_targetlist` for `MERGE`: what each action gives to the table, and the columns of the source the
/// actions and the condition use, at the end of the target list.
pub(super) fn add_action_columns(
    p: &mut Planner<'_>,
    root: RootId,
    tlist: &mut Vec<Node>,
    relation: &Relation,
) -> SqlResult<()> {
    let result = p.st[root].parse.result_relation;
    let mut actions = std::mem::take(&mut p.st[root].parse.merge_action_list);
    let mut used = Vec::new();
    for node in &mut actions {
        let Node::MergeAction(action) = node else { continue };
        match action.command_type {
            CmdType::CmdInsert => {
                let given = std::mem::take(&mut action.target_list);
                action.target_list = expand_insert(p, root, given, relation)?;
            }
            CmdType::CmdUpdate => {
                let columns = extract_update_colnos(&mut action.target_list);
                action.update_colnos = columns.into_iter().map(Node::IntItem).collect();
            }
            _ => {}
        }
        used.extend(pull_var_clauses(action.qual.iter().chain(&action.target_list), PLACEHOLDERS)?);
    }
    p.st[root].parse.merge_action_list = actions;
    used.extend(pull_var_clauses(&p.st[root].parse.merge_join_condition, PLACEHOLDERS)?);
    for node in used {
        let ours = matches!(&node, Node::Var(v) if v.varno == result);
        let known = tlist.iter().filter_map(entry).any(|e| e.expr.as_ref() == Some(&node));
        if !ours && !known {
            tlist.push(make_entry(node, tlist.len() + 1, None, true).into());
        }
    }
    Ok(())
}
