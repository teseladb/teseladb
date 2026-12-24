//! Translated from optimizer/plan/createplan.c of the reference (see NOTICE): the nodes of the plan of a path.

use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{
    Agg, AggStrategy, Group, Limit, LimitOption, LockRows, Material, ModifyTable, Node, Plan,
    ProjectSet, ResultPlan, ResultType, Sort, TargetEntry, WindowAgg,
};

use super::create_append::{append_plan, merge_append_plan};
use super::create_gather::gather_plan;
use super::create_join::{join_plan, memoize_plan};
use super::create_scan::{label_groups, order_plain, scan_plan, takes_any_tlist};
use super::create_set_operation::set_operation_plan;
use super::create_sort::{incremental_sort_plan, sort_plan, unique_plan};
use super::min_max::min_max_plan;
use super::params::replace_params;
use crate::distributed::remote;
use crate::foreign;
use crate::info::path::{ModifyTablePath, Path, PathKind, RollupData};
use crate::info::rel::RelKind;
use crate::info::target::entry;
use crate::info::{PathId, Planner, Relids, RootId, State};
use crate::path::cost::cost_material;
use crate::path::keys::{group_clause, sortgroupref_expr};
use crate::path::make::can_project;
use crate::prep::tlist::extract_update_colnos;
use crate::util::arbiter::infer_arbiter_indexes;
use crate::util::expr::expr_collation;
use crate::util::make::bool_const;

/// The columns of the target are given as they are, and no other.
pub(crate) const EXACT: u32 = 1;
/// No columns that are not needed.
pub(super) const SMALL: u32 = 2;
/// The columns to group or sort by have their reference.
pub(super) const LABEL: u32 = 4;
/// Whoever asks puts other columns.
pub(super) const IGNORE: u32 = 8;

/// `create_plan`.
pub fn create_plan(p: &mut Planner<'_>, root: RootId, path: PathId) -> SqlResult<Node> {
    p.st[root].cur_outer_rels = Relids::new();
    p.st[root].cur_outer_params.clear();
    let mut plan = recurse(p, root, path, EXACT)?;
    if !matches!(plan, Node::ModifyTable(_)) {
        label_all(&mut plan, &p.st[root].processed_tlist)?;
    }
    // What is worked out once goes with the node that is over all.
    base(&mut plan)?.init_plan = p.st[root].init_plans.clone();
    if !p.st[root].cur_outer_params.is_empty() {
        return Err(SqlError::internal("failed to assign all NestLoopParams to plan nodes"));
    }
    p.st[root].plan_params.clear();
    Ok(plan)
}

pub(crate) fn base(node: &mut Node) -> SqlResult<&mut Plan> {
    let tag = node.tag();
    node.plan_mut().ok_or_else(|| SqlError::internal(format!("unrecognized node type: {tag}")))
}

/// The names of the columns that come out, also in the nodes below that give the same ones: a lock looks there for the place
/// of its rows. In the reference all of them have one list.
fn label_all(plan: &mut Node, from: &[Node]) -> SqlResult<()> {
    let mut at = Some(plan);
    while let Some(node) = at {
        let same = matches!(
            node,
            Node::LockRows(_)
                | Node::Limit(_)
                | Node::Sort(_)
                | Node::IncrementalSort(_)
                | Node::Unique(_)
                | Node::Material(_)
        );
        let plan = base(node)?;
        label(plan, from)?;
        at = plan.lefttree.as_mut().filter(|_| same);
    }
    Ok(())
}

/// `apply_tlist_labeling`: the names of the columns that come out.
pub(super) fn label(plan: &mut Plan, from: &[Node]) -> SqlResult<()> {
    if plan.targetlist.len() != from.len() {
        return Err(SqlError::internal("a plan with another number of columns"));
    }
    for (to, from) in plan.targetlist.iter_mut().zip(from) {
        let (Node::TargetEntry(to), Some(from)) = (to, entry(from)) else { continue };
        let expr = to.expr.take();
        **to = TargetEntry { expr, ..from.clone() };
    }
    Ok(())
}

/// `create_plan_recurse`.
pub(crate) fn recurse(
    p: &mut Planner<'_>,
    root: RootId,
    id: PathId,
    flags: u32,
) -> SqlResult<Node> {
    p.s.check_stack()?;
    let path = p.st[id].clone();
    match &path.kind {
        PathKind::Scan(_)
        | PathKind::Index(_)
        | PathKind::Tid { .. }
        | PathKind::TidRange { .. }
        | PathKind::BitmapHeap { .. }
        | PathKind::Foreign(_)
        | PathKind::SubqueryScan { .. } => scan_plan(p, root, &path, flags),
        PathKind::Nest(join) | PathKind::Merge { join, .. } | PathKind::Hash { join, .. } => {
            join_plan(p, root, &path, join)
        }
        PathKind::Material { subpath } => {
            let sub = recurse(p, root, *subpath, flags | SMALL)?;
            let plan = plan_of(&path, targetlist(&sub));
            Ok(Material { plan: Plan { lefttree: Some(sub), ..plan } }.into())
        }
        PathKind::Memoize { subpath, .. } => {
            let sub = recurse(p, root, *subpath, flags | SMALL)?;
            memoize_plan(p, root, &path, sub)
        }
        PathKind::Append { subpaths, .. } if subpaths.is_empty() => {
            let never = vec![bool_const(Some(false))];
            let tlist = path_tlist(p, root, &path)?;
            Ok(one_row(p.st, &path, tlist, never))
        }
        PathKind::Append { .. } => append_plan(p, root, &path, flags),
        PathKind::MergeAppend { .. } => merge_append_plan(p, root, &path, flags),
        PathKind::GroupResult { quals } => {
            let quals = order_plain(p, root, quals.clone())?;
            let tlist = path_tlist(p, root, &path)?;
            Ok(one_row(p.st, &path, tlist, quals))
        }
        PathKind::MinMaxAgg { quals, aggs } => min_max_plan(p, root, &path, quals, aggs),
        PathKind::ProjectSet { subpath } => {
            let sub = recurse(p, root, *subpath, 0)?;
            let plan = plan_of(&path, path_tlist(p, root, &path)?);
            Ok(ProjectSet { plan: Plan { lefttree: Some(sub), ..plan } }.into())
        }
        PathKind::Projection { subpath, .. } => projection_plan(p, root, &path, *subpath, flags),
        PathKind::Sort { subpath } => {
            let sub = recurse(p, root, *subpath, flags | SMALL)?;
            let relids = relids_of_child(p.st, *subpath);
            sort_plan(p, root, plan_of(&path, Vec::new()), sub, (&path.pathkeys, &relids))
        }
        PathKind::IncrementalSort { subpath, presorted } => {
            let sub = recurse(p, root, *subpath, flags | SMALL)?;
            let keys = (&path.pathkeys[..], *presorted);
            let relids = relids_of_child(p.st, *subpath);
            incremental_sort_plan(p, root, plan_of(&path, Vec::new()), sub, keys, &relids)
        }
        PathKind::Agg { subpath, strategy, split, num_groups, transition_space, clause, qual } => {
            let (sub, by) = grouped_input(p, root, *subpath, clause)?;
            let plan = Plan {
                lefttree: Some(sub),
                qual: order_plain(p, root, qual.clone())?,
                ..plan_of(&path, path_tlist(p, root, &path)?)
            };
            Ok(Agg {
                plan,
                aggstrategy: *strategy,
                aggsplit: *split,
                num_cols: by.columns.len() as i32,
                grp_col_idx: by.columns,
                grp_operators: by.operators,
                grp_collations: by.collations,
                num_groups: *num_groups,
                transition_space: *transition_space,
                ..Agg::default()
            }
            .into())
        }
        PathKind::RemoteGroups { subpath, table } => {
            remote::groups_plan(p, root, &path, (*subpath, *table))
        }
        PathKind::GroupingSets { subpath, strategy, rollups, qual, transition_space } => {
            let how = (*strategy, *transition_space);
            sets_plan(p, root, &path, *subpath, how, (rollups, qual))
        }
        PathKind::Group { subpath, clause, qual } => {
            let (sub, by) = grouped_input(p, root, *subpath, clause)?;
            let plan = Plan {
                lefttree: Some(sub),
                qual: order_plain(p, root, qual.clone())?,
                ..plan_of(&path, path_tlist(p, root, &path)?)
            };
            Ok(Group {
                plan,
                num_cols: by.columns.len() as i32,
                grp_col_idx: by.columns,
                grp_operators: by.operators,
                grp_collations: by.collations,
            }
            .into())
        }
        PathKind::WindowAgg { subpath, winclause, qual, run_condition, topwindow } => {
            let sub = recurse(p, root, *subpath, LABEL | SMALL)?;
            let (part, by) = {
                let below = targetlist(&sub);
                (
                    group_columns(&below, &winclause.partition_clause)?,
                    group_columns(&below, &winclause.order_clause)?,
                )
            };
            let plan = Plan {
                lefttree: Some(sub),
                qual: qual.clone(),
                ..plan_of(&path, path_tlist(p, root, &path)?)
            };
            Ok(WindowAgg {
                plan,
                winname: winclause.name.clone(),
                winref: winclause.winref,
                part_num_cols: part.columns.len() as i32,
                part_col_idx: part.columns,
                part_operators: part.operators,
                part_collations: part.collations,
                ord_num_cols: by.columns.len() as i32,
                ord_col_idx: by.columns,
                ord_operators: by.operators,
                ord_collations: by.collations,
                frame_options: winclause.frame_options,
                start_offset: winclause.start_offset.clone(),
                end_offset: winclause.end_offset.clone(),
                run_condition: run_condition.clone(),
                run_condition_orig: run_condition.clone(),
                start_in_range_func: winclause.start_in_range_func,
                end_in_range_func: winclause.end_in_range_func,
                in_range_coll: winclause.in_range_coll,
                in_range_asc: winclause.in_range_asc,
                in_range_nulls_first: winclause.in_range_nulls_first,
                top_window: *topwindow,
            }
            .into())
        }
        PathKind::Unique { subpath, numkeys } => {
            let sub = recurse(p, root, *subpath, flags | LABEL)?;
            unique_plan(p, &path, sub, *numkeys)
        }
        PathKind::Limit { subpath, offset, count, option } => {
            let sub = recurse(p, root, *subpath, flags)?;
            let mut limit = Limit {
                plan: Plan { lefttree: Some(sub), ..plan_of(&path, Vec::new()) },
                limit_offset: offset.clone(),
                limit_count: count.clone(),
                limit_option: *option,
                ..Limit::default()
            };
            limit.plan.targetlist = tlist_of(&limit.plan);
            if *option == LimitOption::LimitOptionWithTies {
                ties(p.st, root, &mut limit)?;
            }
            Ok(limit.into())
        }
        PathKind::LockRows { subpath, row_marks, epq_param } => {
            let sub = recurse(p, root, *subpath, flags)?;
            let mut plan = Plan { lefttree: Some(sub), ..plan_of(&path, Vec::new()) };
            plan.targetlist = tlist_of(&plan);
            let row_marks = row_marks.iter().cloned().map(Node::from).collect();
            Ok(LockRows { plan, row_marks, epq_param: *epq_param }.into())
        }
        PathKind::Gather { .. } | PathKind::GatherMerge { .. } => gather_plan(p, root, &path),
        PathKind::ModifyTable(modify) => modify_plan(p, root, &path, modify),
        PathKind::SetOp { .. } | PathKind::RecursiveUnion { .. } => {
            set_operation_plan(p, root, &path, flags)
        }
        _ => Err(SqlError::unsupported("a path of that kind has no plan yet")),
    }
}

/// The columns rows are grouped by, with the equality of each one and its collation.
#[derive(Default)]
pub(super) struct GroupColumns {
    pub(super) columns: Vec<i16>,
    pub(super) operators: Vec<Oid>,
    pub(super) collations: Vec<Oid>,
}

/// The plan below a grouping, and its columns.
fn grouped_input(
    p: &mut Planner<'_>,
    root: RootId,
    subpath: PathId,
    clauses: &[Node],
) -> SqlResult<(Node, GroupColumns)> {
    let sub = recurse(p, root, subpath, LABEL)?;
    let by = group_columns(&targetlist(&sub), clauses)?;
    Ok((sub, by))
}

/// `create_groupingsets_plan`: the node of the first chain, with one for each of the others.
fn sets_plan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    subpath: PathId,
    (strategy, transition_space): (AggStrategy, u64),
    (rollups, qual): (&[RollupData], &[Node]),
) -> SqlResult<Node> {
    let clauses = p.st[root].processed_group_clause.clone();
    let (mut sub, by) = grouped_input(p, root, subpath, &clauses)?;
    let mut map = Vec::new();
    for (clause, column) in clauses.iter().zip(by.columns) {
        let place = group_clause(clause)?.tle_sort_group_ref as usize;
        map.resize(map.len().max(place + 1), 0);
        map[place] = column;
    }
    p.st[root].grouping_map = map;
    let below = targetlist(&sub);
    let sort_disabled =
        base(&mut sub)?.disabled_nodes + i32::from(!p.s.guc.on("enable_sort", true));
    let agg = |rollup: &RollupData, aggstrategy, plan: Plan, chain: Vec<Node>| {
        let by = group_columns(&below, &rollup.group_clause)?;
        let set = |set: &Vec<i32>| Node::List(set.iter().copied().map(Node::IntItem).collect());
        SqlResult::Ok(Agg {
            plan,
            aggstrategy,
            num_cols: rollup.gsets.first().map_or(0, Vec::len) as i32,
            grp_col_idx: by.columns,
            grp_operators: by.operators,
            grp_collations: by.collations,
            num_groups: rollup.num_groups,
            transition_space,
            grouping_sets: rollup.gsets.iter().map(set).collect(),
            chain,
            ..Agg::default()
        })
    };
    let missing = || SqlError::internal("a grouping without its sets");
    let (first, others) = rollups.split_first().ok_or_else(missing)?;
    let mut chain = Vec::with_capacity(others.len());
    let mut in_order = first.is_hashed;
    for rollup in others {
        let mut plan = Plan::default();
        if !rollup.is_hashed && !in_order {
            let sort = sort_of_groups(&below, &rollup.group_clause, sort_disabled)?;
            plan.lefttree = Some(sort.into());
        }
        in_order &= rollup.is_hashed;
        let how = match rollup.gsets.first() {
            _ if rollup.is_hashed => AggStrategy::AggHashed,
            Some(set) if !set.is_empty() => AggStrategy::AggSorted,
            _ => AggStrategy::AggPlain,
        };
        chain.push(agg(rollup, how, plan, Vec::new())?.into());
    }
    let plan = Plan { qual: qual.to_vec(), ..plan_of(path, path_tlist(p, root, path)?) };
    let mut made = agg(first, strategy, plan, chain)?;
    made.plan.lefttree = Some(sub);
    Ok(made.into())
}

/// `make_sort_from_groupcols`: the sort of a chain, without the rows it reads, which are those of the first one.
fn sort_of_groups(below: &[Node], clauses: &[Node], disabled_nodes: i32) -> SqlResult<Sort> {
    let by = group_columns(below, clauses)?;
    let mut sort = Sort {
        plan: Plan { disabled_nodes, ..Plan::default() },
        num_cols: clauses.len() as i32,
        sort_col_idx: by.columns,
        collations: by.collations,
        ..Sort::default()
    };
    for clause in clauses {
        let clause = group_clause(clause)?;
        sort.sort_operators.push(clause.sortop);
        sort.nulls_first.push(clause.nulls_first);
    }
    Ok(sort)
}

/// `extract_grouping_cols` and its like.
pub(super) fn group_columns(tlist: &[Node], clauses: &[Node]) -> SqlResult<GroupColumns> {
    let mut by = GroupColumns::default();
    for clause in clauses {
        let clause = group_clause(clause)?;
        let reference = clause.tle_sort_group_ref;
        let expr = sortgroupref_expr(reference, tlist)?;
        let found = tlist.iter().filter_map(entry).find(|e| e.ressortgroupref == reference);
        by.columns.push(found.map_or(0, |e| e.resno));
        by.operators.push(clause.eqop);
        by.collations.push(expr_collation(expr)?);
    }
    Ok(by)
}

/// The relations of a path of a child, whose columns are not those of the classes; none for another one.
fn relids_of_child(st: &State, path: PathId) -> Relids {
    let rel = &st[st[path].parent];
    if rel.is_other() { rel.relids.clone() } else { Relids::new() }
}

fn tlist_of(plan: &Plan) -> Vec<Node> {
    plan.lefttree.as_ref().and_then(Node::plan).map(|p| p.targetlist.clone()).unwrap_or_default()
}

/// `copy_generic_path_info`.
pub(crate) fn plan_of(path: &Path, targetlist: Vec<Node>) -> Plan {
    Plan {
        disabled_nodes: path.disabled_nodes,
        startup_cost: path.startup_cost,
        total_cost: path.total_cost,
        plan_rows: path.rows,
        plan_width: path.target.width,
        parallel_aware: path.parallel_aware,
        parallel_safe: path.parallel_safe,
        targetlist,
        ..Plan::default()
    }
}

/// `build_path_tlist`.
pub(super) fn path_tlist(p: &mut Planner<'_>, root: RootId, path: &Path) -> SqlResult<Vec<Node>> {
    let mut tlist = path.target.to_tlist();
    if path.param_info.is_some() {
        replace_params(p, root, &mut tlist)?;
    }
    Ok(tlist)
}

/// `is_projection_capable_plan`: whether a node can work out expressions over the rows it reads.
pub(super) fn plan_can_project(plan: &Node) -> bool {
    // The groups of the ranges come out as they are.
    let gives_groups = matches!(plan, Node::RemoteScan(n) if n.scan.plan.lefttree.is_some());
    !gives_groups
        && !matches!(
            plan,
            Node::Hash(_)
                | Node::Material(_)
                | Node::Memoize(_)
                | Node::Sort(_)
                | Node::IncrementalSort(_)
                | Node::Unique(_)
                | Node::SetOp(_)
                | Node::LockRows(_)
                | Node::Limit(_)
                | Node::ModifyTable(_)
                | Node::Append(_)
                | Node::MergeAppend(_)
                | Node::RecursiveUnion(_)
                | Node::ProjectSet(_)
        )
}

/// `create_gating_plan`: a node over another that looks once at the conditions that do not depend on the rows.
pub(super) fn gating_plan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    mut sub: Node,
    quals: Vec<Node>,
) -> SqlResult<Node> {
    let tlist = path_tlist(p, root, path)?;
    let plan = Plan { parallel_safe: path.parallel_safe, ..costs_of(base(&mut sub)?) };
    if let Node::ResultPlan(below) = &sub
        && below.plan.lefttree.is_none()
        && below.resconstantqual.is_none()
    {
        // One is enough.
        return Ok(ResultPlan {
            plan: Plan { targetlist: tlist, ..plan },
            result_type: below.result_type,
            resconstantqual: Some(Node::List(quals)),
            relids: below.relids.clone(),
        }
        .into());
    }
    Ok(over(sub, tlist, quals, plan))
}

/// `inject_projection_plan`: a node over another that gives other columns.
pub(super) fn inject_projection(mut sub: Node, tlist: Vec<Node>) -> SqlResult<Node> {
    let plan = costs_of(base(&mut sub)?);
    Ok(over(sub, tlist, Vec::new(), plan))
}

/// The columns a node gives.
pub(crate) fn targetlist(node: &Node) -> Vec<Node> {
    node.plan().map(|plan| plan.targetlist.clone()).unwrap_or_default()
}

/// `make_one_row_result`: a node that gives one row, if the conditions hold.
pub(super) fn one_row(st: &State, path: &Path, targetlist: Vec<Node>, quals: Vec<Node>) -> Node {
    let rel = &st[path.parent];
    let result_type = match rel.kind {
        RelKind::Upper => ResultType::ResultTypeUpper,
        _ if rel.is_join() => ResultType::ResultTypeJoin,
        _ => ResultType::ResultTypeScan,
    };
    ResultPlan {
        plan: plan_of(path, targetlist),
        result_type,
        resconstantqual: (!quals.is_empty()).then_some(Node::List(quals)),
        relids: rel.relids.clone(),
    }
    .into()
}

/// `make_gating_result`: a node over another, that looks at the conditions once.
fn over(sub: Node, targetlist: Vec<Node>, quals: Vec<Node>, plan: Plan) -> Node {
    ResultPlan {
        plan: Plan { targetlist, lefttree: Some(sub), ..plan },
        result_type: ResultType::ResultTypeGating,
        resconstantqual: (!quals.is_empty()).then_some(Node::List(quals)),
        ..ResultPlan::default()
    }
    .into()
}

/// `copy_plan_costsize`.
pub(super) fn costs_of(plan: &Plan) -> Plan {
    Plan {
        disabled_nodes: plan.disabled_nodes,
        startup_cost: plan.startup_cost,
        total_cost: plan.total_cost,
        plan_rows: plan.plan_rows,
        plan_width: plan.plan_width,
        parallel_safe: plan.parallel_safe,
        ..Plan::default()
    }
}

/// `create_projection_plan`.
fn projection_plan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    subpath: PathId,
    flags: u32,
) -> SqlResult<Node> {
    let mut sub;
    let mut tlist;
    // The columns of the table serve as well if whoever is above can take them.
    if takes_any_tlist(p, root, path, flags) {
        sub = recurse(p, root, subpath, 0)?;
        tlist = base(&mut sub)?.targetlist.clone();
        if flags & LABEL != 0 {
            label_groups(&mut tlist, &path.target)?;
        }
    } else if can_project(&p.st[subpath]) {
        sub = recurse(p, root, subpath, IGNORE)?;
        tlist = path_tlist(p, root, path)?;
    } else {
        sub = recurse(p, root, subpath, 0)?;
        tlist = path_tlist(p, root, path)?;
        // `tlist_same_exprs`.
        let exprs = |list: &[Node]| -> Vec<_> {
            list.iter().filter_map(entry).map(|e| e.expr.clone()).collect()
        };
        if exprs(&tlist) != exprs(&base(&mut sub)?.targetlist) {
            return Ok(over(sub, tlist, Vec::new(), plan_of(path, Vec::new())));
        }
    }
    let plan = base(&mut sub)?;
    plan.targetlist = tlist;
    plan.startup_cost = path.startup_cost;
    plan.total_cost = path.total_cost;
    plan.plan_rows = path.rows;
    plan.plan_width = path.target.width;
    plan.parallel_safe = path.parallel_safe;
    Ok(sub)
}

/// The columns that tell which rows are the same as the last one of a limit.
fn ties(st: &State, root: RootId, limit: &mut Limit) -> SqlResult<()> {
    let parse = &st[root].parse;
    for node in &parse.sort_clause {
        let Node::SortGroupClause(clause) = node else { continue };
        let expr = sortgroupref_expr(clause.tle_sort_group_ref, &parse.target_list)?;
        let place = parse
            .target_list
            .iter()
            .filter_map(entry)
            .find(|e| e.ressortgroupref == clause.tle_sort_group_ref)
            .map_or(0, |e| e.resno);
        limit.uniq_col_idx.push(place);
        limit.uniq_operators.push(clause.eqop);
        limit.uniq_collations.push(expr_collation(expr)?);
    }
    limit.uniq_num_cols = limit.uniq_col_idx.len() as i32;
    Ok(())
}

/// `create_modifytable_plan` and `make_modifytable`.
fn modify_plan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    modify: &ModifyTablePath,
) -> SqlResult<Node> {
    let mut sub = recurse(p, root, modify.subpath, EXACT)?;
    label(base(&mut sub)?, &p.st[root].processed_tlist)?;
    let ints = |list: &[i32]| list.iter().map(|n| Node::IntItem(*n)).collect::<Vec<_>>();
    let lists = |lists: &[Vec<Node>]| lists.iter().cloned().map(Node::List).collect::<Vec<_>>();
    let parse = &p.st[root].parse;
    let mut node = ModifyTable {
        plan: Plan { lefttree: Some(sub), ..plan_of(path, Vec::new()) },
        operation: modify.operation,
        can_set_tag: modify.can_set_tag,
        nominal_relation: modify.nominal_relation as u32,
        root_relation: modify.root_relation as u32,
        result_relations: ints(&modify.result_relations),
        update_colnos_lists: modify
            .update_colnos_lists
            .iter()
            .map(|list| Node::List(ints(list)))
            .collect(),
        with_check_option_lists: lists(&modify.with_check_option_lists),
        returning_old_alias: parse.returning_old_alias.clone(),
        returning_new_alias: parse.returning_new_alias.clone(),
        returning_lists: lists(&modify.returning_lists),
        fdw_priv_lists: modify.result_relations.iter().map(|_| Node::List(Vec::new())).collect(),
        row_marks: modify.row_marks.iter().cloned().map(Node::from).collect(),
        merge_action_lists: lists(&modify.merge_action_lists),
        merge_join_conditions: modify
            .merge_join_conditions
            .iter()
            .map(|condition| condition.clone().unwrap_or(Node::Null))
            .collect(),
        epq_param: modify.epq_param,
        ..ModifyTable::default()
    };
    if let Some(conflict) = &modify.onconflict {
        node.on_conflict_action = conflict.action;
        node.on_conflict_lock_strength = conflict.lock_strength;
        node.on_conflict_set = conflict.on_conflict_set.clone();
        node.on_conflict_cols = ints(&extract_update_colnos(&mut node.on_conflict_set));
        node.on_conflict_where = conflict.on_conflict_where.clone();
        node.arbiter_indexes =
            infer_arbiter_indexes(p, root, conflict)?.into_iter().map(Node::OidItem).collect();
        node.excl_rel_rti = conflict.excl_rel_index as u32;
        node.excl_rel_tlist = conflict.excl_rel_tlist.clone();
    }
    foreign::plan_modify(p, root, &mut node, &modify.result_relations)?;
    Ok(node.into())
}

/// `ExecSupportsBackwardScan`: whether a plan can go back to the rows it gave.
pub fn supports_backward(node: &Node) -> bool {
    let below = |plan: &Plan| plan.lefttree.as_ref().is_some_and(supports_backward);
    if node.plan().is_some_and(|plan| plan.parallel_aware) {
        // The others would not go back with it.
        return false;
    }
    match node {
        Node::ResultPlan(n) => below(&n.plan),
        Node::LockRows(n) => below(&n.plan),
        Node::Limit(n) => below(&n.plan),
        Node::SubqueryScan(n) => n.subplan.as_ref().is_some_and(supports_backward),
        Node::Append(n) => n.nasyncplans == 0 && n.appendplans.iter().all(supports_backward),
        Node::SeqScan(_)
        | Node::TidScan(_)
        | Node::FunctionScan(_)
        | Node::CteScan(_)
        | Node::IndexScan(_)
        | Node::IndexOnlyScan(_)
        | Node::ValuesScan(_)
        | Node::Material(_)
        | Node::Sort(_) => true,
        _ => false,
    }
}

/// `materialize_finished_plan`: keeps the rows of a plan so that they can be read again.
pub fn materialize_finished(s: &Session, mut sub: Node) -> SqlResult<Node> {
    let below = base(&mut sub)?;
    let input = (below.startup_cost, below.total_cost);
    let (startup_cost, total_cost) = cost_material(s, input, below.plan_rows, below.plan_width);
    let plan = Plan {
        startup_cost,
        total_cost,
        targetlist: below.targetlist.clone(),
        init_plan: std::mem::take(&mut below.init_plan),
        ..costs_of(below)
    };
    Ok(Material { plan: Plan { lefttree: Some(sub), ..plan } }.into())
}
