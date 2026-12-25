//! Translated from optimizer/plan/planner.c and planmain.c of the reference (see NOTICE): from a query to its plan.
//!
//! What a query has that is not here yet gives an error that says so.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL;
use teseladb_rel_core::ids::pg_class::RELKIND_VIEW;
use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_exec::check_permissions;
use teseladb_rel_nodes::{
    Alias, CURSOR_OPT_FAST_PLAN, CURSOR_OPT_SCROLL, CmdType, Node, PlannedStmt, PlannedStmtOrigin,
    Query, RTEKind, RangeTblEntry, RangeTblRef, SetOperationStmt, pipeline::Params,
};
use teseladb_rel_parse::analyze::statement::check_select_locking;

use super::create::{create_plan, materialize_finished};
use super::ctes::process_ctes;
use super::deconstruct::quals_of;
use super::expressions::preprocess_expressions;
use super::grouping::{
    distinct_paths, group_input_target, grouping_paths, has_grouping, preprocess_group_clause,
};
use super::grouping_sets;
use super::limit::{limit_needed, preprocess_limit};
use super::min_max::offer_min_max;
use super::planmain::query_planner;
use super::refs::set_plan_references;
use super::row_marks::preprocess_rowmarks;
use super::set_functions::{Step, put_over, split};
use super::set_operations::{plan_set_operations, with_references};
use super::subplans::{charge_for_init_plans, identify_outer_params};
use super::subselect::finalize_plan;
use super::windows::{Functions, find_windows, window_input_target, window_paths};
use crate::distributed::gather::{apply_projection, generate_useful};
use crate::distributed::{aggregate, is_on, mode, network, partial, vector};
use crate::foreign::{self, UpperExtra};
use crate::info::clause::{JoinDomain, PathKey};
use crate::info::path::ModifyTablePath;
use crate::info::rel::{RelKind, UpperRel};
use crate::info::target::PathTarget;
use crate::info::{Global, PathId, Planner, RelId, Relids, Root, RootId, State};
use crate::path::all::is_dummy;
use crate::path::append::add_append_paths;
use crate::path::cost::pgs;
use crate::path::keys::pathkeys_for_sortclauses;
use crate::path::make;
use crate::path::ordered::ordered;
use crate::prep::agg::preprocess_aggrefs;
use crate::prep::functions::preprocess_functions;
use crate::prep::merge::transform_to_join;
use crate::prep::outer::{has_outer_joins, reduce_outer_joins};
use crate::prep::results::remove_useless_results;
use crate::prep::sublinks::pull_up_sublinks;
use crate::prep::subqueries::{expand_virtual_columns, flatten_union_all, pull_up_subqueries};
use crate::prep::tlist::preprocess_targetlist;
use crate::selfuncs::variable::permission_info;
use crate::util::appendinfo::{
    adjust_attrs_multilevel, adjust_target, child_columns_multilevel, find_appinfos,
};
use crate::util::catalog::has_subclass;
use crate::util::clauses::contain_volatile_functions;
use crate::util::cost::{cost_qual_eval, cpu_operator_cost};
use crate::util::expr::returns_set;
use crate::util::plancat::note_not_null_columns;
use crate::util::relnode::fetch_upper_rel;
use crate::util::var::{Pull, PullFlags, pull_var_clauses};
use crate::util::width::set_target_cost_width;

/// `standard_planner`: what the stage of the session calls.
pub fn plan(
    s: &mut Session,
    query: Query,
    options: i32,
    params: Option<Params>,
) -> SqlResult<PlannedStmt> {
    let (max_parallel_hazard, parallel_mode_ok) = mode::hazard(s, &query, options)?;
    let network = network::of_statement(s, &query)?;
    let mut st = State::default();
    st.glob = Global {
        bound_params: params,
        max_parallel_hazard,
        parallel_mode_ok,
        parallel_mode_needed: parallel_mode_ok && mode::forced(s).is_some(),
        default_pgs_mask: wanted_paths(s),
        network,
        ..Global::default()
    };
    let mut fraction = 0.0;
    if options & CURSOR_OPT_FAST_PLAN != 0 {
        // 0 would be all of them, as 1.
        fraction = s.guc.real("cursor_tuple_fraction", 0.1);
        fraction = if fraction >= 1.0 { 0.0 } else { fraction.max(1e-10) };
    }
    let p = &mut Planner { s, st: &mut st };
    let mut query = query;
    let head = head_of(&mut query);
    let has_returning = !query.returning_list.is_empty();
    let root = subquery_planner(p, query, Level { fraction, ..Level::default() })?;
    let last = fetch_upper_rel(p.st, root, UpperRel::Final, &Relids::new());
    let best = cheapest_fractional(p.st, last, fraction)?;
    let mut top = create_plan(p, root, best)?;
    if options & CURSOR_OPT_SCROLL != 0 && !teseladb_rel_exec::reads_backward(p.s, &top)? {
        top = materialize_finished(p.s, top)?;
    }
    top = mode::whole_in_worker(p, top)?;
    let subroots = p.st.glob.subroots.clone();
    if !p.st.glob.param_exec_types.is_empty() {
        for (i, subroot) in subroots.iter().enumerate() {
            let mut plan = std::mem::take(&mut p.st.glob.subplans[i]);
            finalize_plan(p.st, *subroot, &mut plan)?;
            p.st.glob.subplans[i] = plan;
        }
        finalize_plan(p.st, root, &mut top)?;
    }
    set_plan_references(p, root, &mut top)?;
    for (i, subroot) in subroots.iter().enumerate() {
        let mut plan = std::mem::take(&mut p.st.glob.subplans[i]);
        set_plan_references(p, *subroot, &mut plan)?;
        p.st.glob.subplans[i] = plan;
    }
    // A row that is changed or locked needs its place, which the columns do not have.
    let only_reads = head.command_type == CmdType::CmdSelect
        && !head.has_modifying_cte
        && p.st.glob.finalrowmarks.is_empty();
    if only_reads && options & CURSOR_OPT_SCROLL == 0 && is_on(p.s) {
        vector::choose(p, &mut top, options & CURSOR_OPT_FAST_PLAN == 0)?;
        for i in 0..p.st.glob.subplans.len() {
            let mut plan = std::mem::take(&mut p.st.glob.subplans[i]);
            // Whoever reads a subquery can stop at any row.
            vector::choose(p, &mut plan, false)?;
            p.st.glob.subplans[i] = plan;
        }
    }
    let glob = std::mem::take(&mut p.st.glob);
    let marks = glob.finalrowmarks.iter().filter_map(|m| match m {
        Node::PlanRowMark(mark) => Some(mark.rti as usize),
        _ => None,
    });
    Ok(PlannedStmt {
        command_type: head.command_type,
        query_id: head.query_id,
        plan_origin: PlannedStmtOrigin::PlanStmtStandard,
        has_returning,
        has_modifying_cte: head.has_modifying_cte,
        can_set_tag: head.can_set_tag,
        transient_plan: glob.transient_plan,
        depends_on_role: glob.depends_on_role,
        parallel_mode_needed: glob.parallel_mode_needed,
        plan_tree: Some(top),
        part_prune_infos: glob.part_prune_infos,
        unprunable_relids: glob.all_relids.difference(&glob.prunable_relids),
        perm_infos: glob.finalrteperminfos,
        result_relation_relids: glob.result_relations.iter().map(|r| *r as usize).collect(),
        append_relations: glob.append_relations,
        subplans: glob.subplans,
        subrtinfos: glob.subrtinfos,
        rewind_plan_ids: glob.rewind_plan_ids,
        row_mark_relids: marks.collect(),
        row_marks: glob.finalrowmarks,
        rtable: glob.finalrtable,
        relation_oids: glob.relation_oids.into_iter().map(Node::OidItem).collect(),
        inval_items: glob.inval_items,
        param_exec_types: glob.param_exec_types.into_iter().map(Node::OidItem).collect(),
        utility_stmt: head.utility_stmt,
        elided_nodes: glob.elided_nodes,
        stmt_location: head.stmt_location,
        stmt_len: head.stmt_len,
        ..PlannedStmt::default()
    })
}

/// A query without what comes out of it, its tables and its conditions, which are the most of it.
fn head_of(query: &mut Query) -> Query {
    let targets = std::mem::take(&mut query.target_list);
    let tables = std::mem::take(&mut query.rtable);
    let permissions = std::mem::take(&mut query.rteperminfos);
    let from = query.jointree.take();
    let head = query.clone();
    (query.target_list, query.rtable, query.rteperminfos) = (targets, tables, permissions);
    query.jointree = from;
    head
}

/// The kinds of paths the settings ask for.
pub(crate) fn wanted_paths(s: &Session) -> u64 {
    let on = |name: &str, bits: u64| if s.guc.on(name, true) { bits } else { 0 };
    let material = s.guc.on("enable_material", true);
    let with = |yes: bool, bits: u64| if yes { bits } else { 0 };
    let partitionwise = s.guc.on("enable_partitionwise_join", false);
    pgs::APPEND
        | pgs::MERGE_APPEND
        | pgs::FOREIGNJOIN
        | pgs::GATHER
        | pgs::CONSIDER_NONPARTIAL
        | on("enable_tidscan", pgs::TIDSCAN)
        | on("enable_seqscan", pgs::SEQSCAN)
        | on("enable_indexscan", pgs::INDEXSCAN | pgs::INDEXONLYSCAN)
        | on("enable_indexonlyscan", pgs::CONSIDER_INDEXONLY)
        | on("enable_bitmapscan", pgs::BITMAPSCAN)
        | on("enable_mergejoin", pgs::MERGEJOIN_PLAIN | with(material, pgs::MERGEJOIN_MATERIALIZE))
        | on(
            "enable_nestloop",
            pgs::NESTLOOP_PLAIN
                | with(material, pgs::NESTLOOP_MATERIALIZE)
                | on("enable_memoize", pgs::NESTLOOP_MEMOIZE),
        )
        | on("enable_hashjoin", pgs::HASHJOIN)
        | on("enable_gathermerge", pgs::GATHER_MERGE)
        | with(partitionwise, pgs::CONSIDER_PARTITIONWISE)
}

/// Where a level of the query is, and how it is read.
#[derive(Clone, Debug, Default)]
pub struct Level {
    /// The name of its plan.
    pub name: Option<String>,
    /// The query around it.
    pub parent: Option<RootId>,
    /// Whether it reads its own rows.
    pub recursive: bool,
    /// How much of it is read: a part when it is less than 1, some rows if not, and all with 0.
    pub fraction: f64,
    /// The set operation it is a part of, when the order of its rows may serve it.
    pub operation: Option<Box<SetOperationStmt>>,
}

/// `choose_plan_name`: a name for the plan of a subquery that no other has.
pub fn choose_plan_name(glob: &mut Global, name: &str, always_number: bool) -> String {
    let is_free = |wanted: &String| !glob.subplan_names.contains(wanted);
    let numbered = (1u64..).map(|n| format!("{name}_{n}"));
    let plain = (!always_number).then(|| name.to_string());
    let chosen = plain.into_iter().chain(numbered).find(is_free).unwrap_or_default();
    glob.subplan_names.push(chosen.clone());
    chosen
}

/// `subquery_planner`: plans a level of the query; its paths are left in the last of its relations.
pub fn subquery_planner(p: &mut Planner<'_>, query: Query, level: Level) -> SqlResult<RootId> {
    p.s.check_stack()?;
    let jdomain = p.st.add_domain(JoinDomain::default());
    let root = p.st.add_root(Root {
        parse: query,
        query_level: level.parent.map_or(1, |parent| p.st[parent].query_level + 1),
        parent_root: level.parent,
        plan_name: level.name,
        join_domains: vec![jdomain],
        has_recursion: level.recursive,
        wt_param_id: -1,
        operation: level.operation,
        ..Root::default()
    });
    if level.recursive {
        p.st[root].wt_param_id = special_param(p.st);
    }
    process_ctes(p, root)?;
    transform_to_join(p, root)?;
    preprocess_relations(p, root)?;
    replace_empty_jointree(&mut p.st[root].parse);
    if p.st[root].parse.has_sub_links {
        pull_up_sublinks(p, root)?;
    }
    preprocess_functions(p, root)?;
    pull_up_subqueries(p, root)?;
    if p.st[root].parse.set_operations.is_some() {
        flatten_union_all(p, root)?;
    }
    p.st[root].has_having_qual = p.st[root].parse.having_qual.is_some();
    let r = &mut p.st[root];
    for (i, node) in r.parse.rtable.iter().enumerate() {
        let Node::RangeTblEntry(rte) = node else { continue };
        r.has_lateral_rtes |= rte.lateral;
        r.qual_security_level = r.qual_security_level.max(rte.security_quals.len() as u32);
        if rte.rtekind == RTEKind::RteGroup {
            r.group_rtindex = i as i32 + 1;
        }
        r.has_join_rtes |= rte.rtekind == RTEKind::RteJoin;
    }
    check_views(p, root)?;
    preprocess_rowmarks(p, root)?;
    preprocess_expressions(p, root)?;
    let outer_joins = has_outer_joins(&p.st[root].parse);
    if outer_joins {
        reduce_outer_joins(p, root)?;
    }
    let is_result =
        |n: &Node| matches!(n, Node::RangeTblEntry(rte) if rte.rtekind == RTEKind::RteResult);
    if outer_joins || p.st[root].parse.rtable.iter().any(is_result) {
        remove_useless_results(p, root)?;
    }
    grouping_planner(p, root, level.fraction)?;
    identify_outer_params(p, root);
    let last = fetch_upper_rel(p.st, root, UpperRel::Final, &Relids::new());
    charge_for_init_plans(p, root, last);
    make::set_cheapest(p.st, last)?;
    Ok(root)
}

/// Who cannot read a view cannot learn what it has from how it is planned.
fn check_views(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let parse = &p.st[root].parse;
    for node in &parse.rtable {
        let Node::RangeTblEntry(rte) = node else { continue };
        if rte.perminfoindex != 0 && rte.relkind == RELKIND_VIEW {
            check_permissions(p.s, permission_info(&parse.rteperminfos, rte)?)?;
        }
    }
    Ok(())
}

/// `preprocess_relation_rtes`: what the catalogs say of the tables that changes the query.
pub fn preprocess_relations(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    for i in 1..=p.st[root].parse.rtable.len() as i32 {
        let rte = p.st[root].rte(i)?;
        if rte.rtekind != RTEKind::RteRelation {
            continue;
        }
        let (relid, inh) = (rte.relid, rte.inh);
        if inh {
            p.st[root].rte_mut(i)?.inh = has_subclass(p.s, relid)?;
        }
        note_not_null_columns(p, relid)?;
        let relation = p.s.relation(relid)?;
        let is_virtual =
            |c: &teseladb_rel_core::Attribute| c.generated == ATTRIBUTE_GENERATED_VIRTUAL;
        if relation.desc.attributes.iter().any(is_virtual) {
            expand_virtual_columns(p, root, i, &relation)?;
        }
    }
    Ok(())
}

/// `replace_empty_jointree`: a query without `FROM` is over one row without columns.
pub fn replace_empty_jointree(query: &mut Query) {
    let from = query.jointree.get_or_insert_default();
    if !from.fromlist.is_empty() || query.set_operations.is_some() {
        return;
    }
    let name = Alias { aliasname: Some("*RESULT*".into()), ..Alias::default() };
    let rte = RangeTblEntry {
        rtekind: RTEKind::RteResult,
        eref: Some(Box::new(name)),
        ..RangeTblEntry::default()
    };
    query.rtable.push(rte.into());
    from.fromlist.push(RangeTblRef { rtindex: query.rtable.len() as i32 }.into());
}

/// `create_pathtarget`.
pub(super) fn path_target(
    p: &mut Planner<'_>,
    root: RootId,
    tlist: &[Node],
) -> SqlResult<Rc<PathTarget>> {
    set_target_cost_width(p, root, PathTarget::from_tlist(tlist))
}

/// `make_sort_input_target`: what is worked out before the sort. What changes each time, or costs much when there is a
/// limit, waits until after it, and so do the functions that give rows if none of them is to sort by. Tells whether some of
/// these wait.
fn sort_input_target(
    p: &mut Planner<'_>,
    root: RootId,
    last: &Rc<PathTarget>,
) -> SqlResult<(Rc<PathTarget>, bool)> {
    let has_limit = p.st[root].parse.limit_count.is_some() || p.st[root].tuple_fraction > 0.0;
    let mut now = PathTarget::default();
    let mut later = Vec::new();
    let gives_rows: Vec<bool> = if p.st[root].parse.has_target_sr_fs {
        last.exprs.iter().map(returns_set).collect::<SqlResult<_>>()?
    } else {
        vec![false; last.exprs.len()]
    };
    let is_key = |i: usize| last.sortgroupref(i) != 0;
    let is_set = |i: usize| gives_rows[i];
    let columns = 0..last.exprs.len();
    let sets_wait = columns.clone().any(|i| is_set(i) && !is_key(i))
        && !columns.clone().any(|i| is_set(i) && is_key(i));
    let mut has_reason = sets_wait;
    for (i, expr) in last.exprs.iter().enumerate() {
        let sortref = last.sortgroupref(i);
        if sortref == 0 && gives_rows[i] {
            if sets_wait {
                later.push(expr.clone());
                continue;
            }
        } else if sortref == 0 {
            let is_volatile = contain_volatile_functions(p.s, expr)?;
            let cost = cost_qual_eval(p.s, Some(&mut p.st.view(root)), [expr])?;
            if is_volatile || cost.per_tuple > 10.0 * cpu_operator_cost(p.s) {
                has_reason |= is_volatile || has_limit;
                later.push(expr.clone());
                continue;
            }
        }
        now.add(expr.clone(), sortref);
    }
    if !has_reason {
        return Ok((last.clone(), false));
    }
    let flags = PullFlags {
        aggregates: Pull::Include,
        windows: Pull::Include,
        placeholders: Pull::Include,
    };
    now.add_new_all(pull_var_clauses(&later, flags)?);
    Ok((set_target_cost_width(p, root, now)?, sets_wait))
}

/// `apply_scanjoin_target_to_paths`: what comes out of the `FROM` is what the next step needs.
fn apply_scan_target(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    (steps, is_safe): (&[Step], bool),
) -> SqlResult<()> {
    let exprs = &p.st[rel].reltarget.exprs;
    let same = matches!(steps, [only] if only.target.exprs == *exprs);
    apply_target(p, root, rel, (steps, is_safe), same)
}

/// The same once it is known whether what comes out has the `same` expressions.
fn apply_target(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    (steps, is_safe): (&[Step], bool),
    same: bool,
) -> SqlResult<()> {
    p.s.check_stack()?;
    let (Some(first), Some(last)) = (steps.first(), steps.last()) else { return Ok(()) };
    let target = first.target.clone();
    let partitioned = p.st[rel].is_partitioned() && !is_dummy(p.st, rel);
    if partitioned && p.st[rel].is_simple() {
        // It is worked out in each partition, below what puts them together.
        p.st[rel].pathlist.clear();
    }
    mode::leave_if_unsafe(p, root, rel, is_safe)?;
    if partitioned && p.st[rel].is_simple() {
        p.st[rel].partial_pathlist.clear();
    }
    let mut paths = Vec::new();
    for id in p.st[rel].pathlist.clone() {
        if same {
            Rc::make_mut(&mut p.st[id].target).sortgrouprefs = target.sortgrouprefs.clone();
            paths.push(id);
        } else {
            let path = make::projection(p, rel, id, target.clone());
            paths.push(p.st.add_path_node(path));
        }
    }
    p.st[rel].pathlist = paths;
    mode::apply_target(p, rel, &target, same);
    put_over(p, root, rel, steps)?;
    p.st[rel].reltarget = last.target.clone();
    if partitioned {
        let mut live = Vec::new();
        for i in p.st[rel].live_parts.clone().iter() {
            let Some(child) = p.st[rel].part_rels[i].filter(|r| !is_dummy(p.st, *r)) else {
                continue;
            };
            let infos = find_appinfos(p.st, root, &p.st[child].relids)?;
            let mut of_child = Vec::with_capacity(steps.len());
            for step in steps {
                let target = Rc::new(adjust_target(p, root, &infos, &step.target)?);
                of_child.push(Step { target, gives_rows: step.gives_rows });
            }
            apply_target(p, root, child, (&of_child, is_safe), same)?;
            if !is_dummy(p.st, child) {
                live.push(child);
            }
        }
        add_append_paths(p, root, rel, &live)?;
    }
    let is_child = matches!(p.st[rel].kind, RelKind::OtherMember | RelKind::OtherJoin);
    if p.st[rel].consider_parallel && !is_child {
        generate_useful(p, root, rel, false)?;
    }
    make::set_cheapest(p.st, rel)
}

/// `create_ordered_paths`.
fn ordered_paths(
    p: &mut Planner<'_>,
    root: RootId,
    input: RelId,
    (target, is_safe): (&Rc<PathTarget>, bool),
    limit_tuples: f64,
) -> SqlResult<RelId> {
    let rel = fetch_upper_rel(p.st, root, UpperRel::Ordered, &Relids::new());
    p.st[rel].pgs_mask = p.st[input].pgs_mask;
    p.st[rel].consider_parallel = p.st[input].consider_parallel && is_safe;
    let keys: Vec<PathKey> = p.st[root].sort_pathkeys.clone();
    let cheapest = p.st[input].cheapest_total_path;
    for id in p.st[input].pathlist.clone() {
        let sorted = ordered(p, root, rel, (id, cheapest), &keys, limit_tuples)?;
        let Some(id) = sorted else { continue };
        let mut path = p.st[id].clone();
        if path.target.exprs != target.exprs {
            path = apply_projection(p, root, rel, id, target.clone())?;
        }
        make::offer_in(p.st, rel, path);
    }
    aggregate::order_in_parts(p, root, (input, rel), target, limit_tuples)?;
    if p.st[rel].pathlist.is_empty() {
        return Err(SqlError::internal("no path was found for the order"));
    }
    foreign::upper_paths(p, root, UpperRel::Ordered, (input, rel), &UpperExtra::None)?;
    make::set_cheapest(p.st, rel)?;
    Ok(rel)
}

/// The part of `grouping_planner` for a set operation, whose rows can still be put in order.
fn operations_step(p: &mut Planner<'_>, root: RootId, limit_tuples: f64) -> SqlResult<RelId> {
    let current = plan_set_operations(p, root)?;
    let tlist = std::mem::take(&mut p.st[root].processed_tlist);
    let tlist = with_references(tlist, &p.st[root].parse)?;
    p.st[root].processed_tlist = tlist.clone();
    if let Some(Node::RowMarkClause(first)) = p.st[root].parse.row_marks.first() {
        check_select_locking(&p.st[root].parse, first.strength)?;
    }
    let sort = p.st[root].parse.sort_clause.clone();
    p.st[root].sort_pathkeys = pathkeys_for_sortclauses(p, root, &sort, &tlist)?;
    if sort.is_empty() {
        return Ok(current);
    }
    let best = p.st[current].cheapest_total_path;
    let best = best.ok_or_else(|| SqlError::internal("a set operation without a path"))?;
    let target = p.st[best].target.clone();
    let is_safe = partial::is_safe(p, root, &target.exprs)?;
    ordered_paths(p, root, current, (&target, is_safe), limit_tuples)
}

/// The part of `grouping_planner` for a query that is not a set operation: the `FROM` and what is done to its rows.
fn query_steps(p: &mut Planner<'_>, root: RootId, limit_tuples: f64) -> SqlResult<RelId> {
    let grouped = has_grouping(p, root);
    let distinct = !p.st[root].parse.distinct_clause.is_empty();
    if p.st[root].parse.grouping_sets.is_empty() {
        p.st[root].processed_group_clause = preprocess_group_clause(&p.st[root].parse)?;
    } else {
        grouping_sets::preprocess(p, root)?;
    }
    preprocess_targetlist(p, root)?;
    if p.st[root].parse.has_aggs {
        let mut tlist = std::mem::take(&mut p.st[root].processed_tlist);
        preprocess_aggrefs(p, root, &mut tlist)?;
        p.st[root].processed_tlist = tlist;
        let mut having = quals_of(p.st[root].parse.having_qual.take());
        preprocess_aggrefs(p, root, &mut having)?;
        p.st[root].parse.having_qual = (!having.is_empty()).then_some(Node::List(having));
    }
    let mut functions = Functions::default();
    if p.st[root].parse.has_window_funcs {
        functions = find_windows(p, root)?;
    }
    offer_min_max(p, root)?;
    let windowed = p.st[root].parse.has_window_funcs;
    let gives_sets = p.st[root].parse.has_target_sr_fs;
    let reads_all = grouped || distinct || windowed || gives_sets;
    p.st[root].limit_tuples = if reads_all { -1.0 } else { limit_tuples };
    let mut current = query_planner(p, root)?;
    let tlist = p.st[root].processed_tlist.clone();
    let last_target = path_target(p, root, &tlist)?;
    let sorts = !p.st[root].parse.sort_clause.is_empty();
    let (first_target, sets_wait) = if sorts {
        sort_input_target(p, root, &last_target)?
    } else {
        (last_target.clone(), false)
    };
    let group_target =
        if windowed { window_input_target(p, root, &last_target)? } else { first_target.clone() };
    let scan_target =
        if grouped { group_input_target(p, root, &last_target)? } else { group_target.clone() };
    let targets = [&*last_target, &*first_target, &*group_target, &*scan_target];
    let safe = mode::safe_targets(p, root, current, targets)?;
    let last_steps = split(p, root, &last_target, Some(&first_target), false)?;
    let first_steps = split(p, root, &first_target, Some(&group_target), false)?;
    let group_steps = split(p, root, &group_target, Some(&scan_target), true)?;
    let scan_steps = split(p, root, &scan_target, None, false)?;
    let [last_target, first_target, group_target] =
        [&last_steps, &first_steps, &group_steps].map(|steps| steps[0].target.clone());
    apply_scan_target(p, root, current, (&scan_steps, safe[3]))?;
    // Nothing here reads them: they are for the wrappers of foreign tables.
    for (step, target) in [
        (UpperRel::Final, &last_target),
        (UpperRel::Ordered, &last_target),
        (UpperRel::Distinct, &first_target),
        (UpperRel::PartialDistinct, &first_target),
        (UpperRel::Window, &first_target),
        (UpperRel::GroupAgg, &group_target),
    ] {
        p.st[root].upper_targets[step as usize] = Some(target.clone());
    }
    if grouped {
        current = grouping_paths(p, root, current, (group_target.clone(), safe[2]))?;
        put_over(p, root, current, &group_steps)?;
    }
    if windowed {
        let targets = (&group_target, &first_target, safe[1]);
        current = window_paths(p, root, current, targets, &functions)?;
        put_over(p, root, current, &first_steps)?;
    }
    if distinct {
        current = distinct_paths(p, root, current)?;
    }
    if sorts {
        let limit_tuples = if sets_wait { -1.0 } else { limit_tuples };
        current = ordered_paths(p, root, current, (&last_target, safe[0]), limit_tuples)?;
        put_over(p, root, current, &last_steps)?;
    }
    Ok(current)
}

/// `grouping_planner`: the steps after the `FROM`.
fn grouping_planner(p: &mut Planner<'_>, root: RootId, fraction: f64) -> SqlResult<()> {
    let (fraction, offset_est, count_est) = preprocess_limit(p, root, fraction)?;
    let mut limit_tuples = -1.0;
    if count_est > 0 && offset_est >= 0 {
        limit_tuples = count_est as f64 + offset_est as f64;
    }
    p.st[root].tuple_fraction = fraction;
    let current = if p.st[root].parse.set_operations.is_some() {
        operations_step(p, root, limit_tuples)?
    } else {
        query_steps(p, root, limit_tuples)?
    };
    let last = fetch_upper_rel(p.st, root, UpperRel::Final, &Relids::new());
    let parse = &mut p.st[root].parse;
    let reads = parse.command_type == CmdType::CmdSelect;
    let query = if reads { head_of(parse) } else { parse.clone() };
    let limited = limit_needed(&query)?;
    let limit: Vec<_> = query.limit_offset.iter().chain(&query.limit_count).cloned().collect();
    mode::finish(p, root, (current, last), (limited, &limit))?;
    for mut id in p.st[current].pathlist.clone() {
        if !query.row_marks.is_empty() {
            let (marks, param) = (p.st[root].row_marks.clone(), special_param(p.st));
            let path = make::lock_rows(p, last, id, marks, param);
            id = p.st.add_path_node(path);
        }
        if limited {
            let clauses =
                (query.limit_offset.clone(), query.limit_count.clone(), query.limit_option);
            let path = make::limit(p, last, id, clauses, offset_est, count_est);
            id = p.st.add_path_node(path);
        }
        if query.command_type != CmdType::CmdSelect {
            let modify = modify_path(p, root, id, &query)?;
            let path = make::modify_table(p, last, modify);
            id = p.st.add_path_node(path);
        }
        let path = p.st[id].clone();
        make::offer_in(p.st, last, path);
    }
    let extra = UpperExtra::Final {
        limit_needed: limited,
        limit_tuples,
        count: count_est,
        offset: offset_est,
    };
    foreign::upper_paths(p, root, UpperRel::Final, (current, last), &extra)
}

/// `assign_special_exec_param`: a parameter that only says that a node has to start again.
pub fn special_param(st: &mut State) -> i32 {
    st.glob.param_exec_types.push(teseladb_rel_core::Oid::INVALID);
    st.glob.param_exec_types.len() as i32 - 1
}

/// The tables that are written, with what is worked out for each one over its own columns.
#[derive(Default)]
struct Written {
    tables: Vec<i32>,
    colnos: Vec<Vec<i32>>,
    checks: Vec<Vec<Node>>,
    returning: Vec<Vec<Node>>,
    actions: Vec<Vec<Node>>,
    /// The conditions of a `MERGE` that say whether a row has its pair.
    conditions: Vec<Option<Node>>,
}

fn written_tables(p: &mut Planner<'_>, root: RootId, query: &Query) -> SqlResult<Written> {
    let top = query.result_relation;
    let mut written = Written::default();
    if p.st[root].all_result_relids.len() > 1 {
        let parent = p.st[root].base_rel(top)?;
        for relid in p.st[root].leaf_result_relids.clone().iter() {
            let relid = relid as i32;
            let child = p.st[root].base_rel(relid)?;
            if is_dummy(p.st, child) {
                continue;
            }
            let columns = &p.st[root].update_colnos;
            written.colnos.push(child_columns_multilevel(p.st, root, columns, relid, top)?);
            let mut checks = query.with_check_options.clone();
            let mut returning = query.returning_list.clone();
            let mut actions = query.merge_action_list.clone();
            let mut condition = query.merge_join_condition.clone();
            let own = checks.iter_mut().chain(&mut returning).chain(&mut actions);
            for node in own.chain(&mut condition) {
                adjust_attrs_multilevel(p, root, node, child, parent)?;
            }
            for node in &mut actions {
                let Node::MergeAction(action) = node else { continue };
                if action.command_type == CmdType::CmdUpdate {
                    let columns = action.update_colnos.iter();
                    let columns: Vec<_> = columns
                        .filter_map(|n| match n {
                            Node::IntItem(column) => Some(*column),
                            _ => None,
                        })
                        .collect();
                    let own = child_columns_multilevel(p.st, root, &columns, relid, top)?;
                    action.update_colnos = own.into_iter().map(Node::IntItem).collect();
                }
            }
            written.actions.push(actions);
            written.conditions.push(condition);
            written.checks.push(checks);
            written.returning.push(returning);
            written.tables.push(relid);
        }
    }
    if written.tables.is_empty() {
        // Without children, or with none of them left, it is the table itself.
        written = Written {
            tables: vec![top],
            colnos: vec![p.st[root].update_colnos.clone()],
            checks: vec![query.with_check_options.clone()],
            returning: vec![query.returning_list.clone()],
            actions: vec![query.merge_action_list.clone()],
            conditions: vec![query.merge_join_condition.clone()],
        };
    }
    Ok(written)
}

fn modify_path(
    p: &mut Planner<'_>,
    root: RootId,
    subpath: PathId,
    query: &Query,
) -> SqlResult<ModifyTablePath> {
    let updates = query.command_type == CmdType::CmdUpdate;
    let merges = query.command_type == CmdType::CmdMerge;
    let written = written_tables(p, root, query)?;
    let r = &p.st[root];
    let has_children = r.all_result_relids.len() > 1;
    let some = |list: &[Node], of_each| if list.is_empty() { Vec::new() } else { of_each };
    let row_marks = if query.row_marks.is_empty() { r.row_marks.clone() } else { Vec::new() };
    Ok(ModifyTablePath {
        subpath,
        operation: query.command_type,
        can_set_tag: query.can_set_tag,
        nominal_relation: query.result_relation,
        root_relation: if has_children { query.result_relation } else { 0 },
        update_colnos_lists: if updates { written.colnos } else { Vec::new() },
        with_check_option_lists: some(&query.with_check_options, written.checks),
        returning_lists: some(&query.returning_list, written.returning),
        result_relations: written.tables,
        row_marks,
        onconflict: query.on_conflict.clone(),
        epq_param: special_param(p.st),
        merge_action_lists: some(&query.merge_action_list, written.actions),
        merge_join_conditions: if merges { written.conditions } else { Vec::new() },
    })
}

/// `get_cheapest_fractional_path`.
pub fn cheapest_fractional(st: &State, rel: RelId, fraction: f64) -> SqlResult<PathId> {
    let best = st[rel].cheapest_total_path;
    let best = best.ok_or_else(|| SqlError::internal("a query without a path"))?;
    if fraction <= 0.0 {
        return Ok(best);
    }
    let rows = st[best].rows;
    let part = if fraction >= 1.0 && rows > 0.0 { fraction / rows } else { fraction };
    let others = st[rel].pathlist.iter().copied();
    let usable = others.filter(|id| *id != best && st[*id].param_info.is_none());
    Ok(usable.fold(best, |best, id| {
        let better = make::compare_fractional_costs(&st[best], &st[id], part).is_gt();
        if better { id } else { best }
    }))
}
