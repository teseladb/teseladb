//! Translated from optimizer/plan/planmain.c of the reference (see NOTICE): the paths of the tables of a query.

use std::rc::Rc;

use super::analyzejoins::{reduce_unique_semijoins, remove_useless_outer_joins};
use super::deconstruct::{JoinList, deconstruct_jointree, quals_of};
use super::foreign_keys::{match_foreign_keys, note_foreign_keys};
use super::group_columns::remove_useless_columns;
use super::grouping::choose_orders;
use super::initsplan::build_base_rel_tlists;
use super::outer_join::{create_lateral_join_info, find_lateral_references};
use super::self_joins::remove_useless_self_joins;
use crate::distributed::mode::is_row_safe;
use crate::info::clause::JoinDomain;
use crate::info::{Planner, RelId, Relids, RootId};
use crate::path::all::make_one_rel;
use crate::path::eager;
use crate::path::ec_join::reconsider_outer_join_clauses;
use crate::path::equivclass::generate_base_implied_equalities;
use crate::path::make;
use crate::util::appendinfo::distribute_row_identity_vars;
use crate::util::inherit::add_other_rels;
use crate::util::orclauses::extract_or_clauses;
use crate::util::placeholder;
use crate::util::relnode::build_simple_rel;
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{FromExpr, Node, RTEKind};

/// The part of `query_planner` that leaves what is known of the joins as if they were not looked at yet.
fn forget_joins_known(p: &mut Planner<'_>, root: RootId) {
    let r = &mut p.st[root];
    r.simple_rels = Vec::new();
    r.all_baserels = Relids::new();
    r.outer_join_rels = Relids::new();
    r.all_query_rels = Relids::new();
    r.join_rels = Vec::new();
    r.join_rel_by_relids = Default::default();
    r.join_rel_level = Vec::new();
    r.join_cur_level = 0;
    r.eq_classes = Vec::new();
    r.ec_merging_done = false;
    r.left_join_clauses = Vec::new();
    r.right_join_clauses = Vec::new();
    r.full_join_clauses = Vec::new();
    r.join_info_list = Vec::new();
    r.last_rinfo_serial = 0;
    r.placeholder_list = Vec::new();
    r.placeholders_frozen = false;
    r.fkey_list = Vec::new();
    r.eager = Default::default();
    r.initial_rels = Vec::new();
    r.has_pseudo_constant_quals = false;
    r.join_domains.truncate(1);
    if let Some(first) = r.join_domains.first().copied() {
        p.st[first] = JoinDomain::default();
    }
}

/// `query_planner`: the paths of what is in the `FROM`.
pub fn query_planner(p: &mut Planner<'_>, root: RootId) -> SqlResult<RelId> {
    loop {
        if let Some(rel) = try_query_planner(p, root)? {
            return Ok(rel);
        }
        // A join went away, so all is looked at again without it.
        forget_joins_known(p, root);
    }
}

fn try_query_planner(p: &mut Planner<'_>, root: RootId) -> SqlResult<Option<RelId>> {
    note_append_rels(p, root);
    let from = p.st[root].parse.jointree.clone().unwrap_or_default();
    if let [Node::RangeTblRef(only)] = &from.fromlist[..]
        && p.st[root].rte(only.rtindex)?.rtekind == RTEKind::RteResult
    {
        let rel = build_simple_rel(p, root, only.rtindex, None)?;
        let quals = quals_of(from.quals);
        p.st[rel].consider_parallel = is_row_safe(p, root, &quals)?;
        let path = make::group_result(p, root, rel, p.st[rel].reltarget.clone(), quals)?;
        make::offer(p.st, path);
        make::set_cheapest(p.st, rel)?;
        note_result_relation(p, root)?;
        p.st[root].ec_merging_done = true;
        choose_orders(p, root)?;
        return Ok(Some(rel));
    }
    build_base_rels(p, root, &from)?;
    note_foreign_keys(p, root)?;
    remove_useless_columns(p, root)?;
    build_base_rel_tlists(p, root)?;
    placeholder::find_in_jointree(p, root, &from)?;
    find_lateral_references(p, root)?;
    let joinlist = deconstruct_jointree(p, root)?;
    reconsider_outer_join_clauses(p, root)?;
    generate_base_implied_equalities(p, root)?;
    placeholder::fix_input_levels(p, root)?;
    if remove_useless_outer_joins(p, root)?
        || reduce_unique_semijoins(p, root)?
        || remove_useless_self_joins(p, root, &joinlist)?
    {
        return Ok(None);
    }
    choose_orders(p, root)?;
    placeholder::add_to_base_rels(p, root)?;
    create_lateral_join_info(p, root)?;
    match_foreign_keys(p, root)?;
    extract_or_clauses(p, root)?;
    eager::setup(p, root)?;
    note_result_relation(p, root)?;
    add_other_rels(p, root)?;
    distribute_row_identity_vars(p, root)?;
    make_one_rel(p, root, &JoinList::List(joinlist)).map(Some)
}

/// `setup_append_rel_array`: how the columns go to each child, by its number.
fn note_append_rels(p: &mut Planner<'_>, root: RootId) {
    let r = &mut p.st[root];
    r.append_rels = vec![None; r.parse.rtable.len() + 1];
    for info in &r.append_rel_list {
        r.append_rels[info.child_relid as usize] = Some(Rc::new(info.clone()));
    }
}

/// `add_base_rels_to_query`: the relations of the leaves of the tree.
fn build_base_rels(p: &mut Planner<'_>, root: RootId, from: &FromExpr) -> SqlResult<()> {
    fn of_node(p: &mut Planner<'_>, root: RootId, node: &Node) -> SqlResult<()> {
        match node {
            Node::RangeTblRef(only) => build_simple_rel(p, root, only.rtindex, None).map(|_| ()),
            Node::FromExpr(from) => build_base_rels(p, root, from),
            Node::JoinExpr(join) => {
                let mut sides = join.larg.iter().chain(&join.rarg);
                sides.try_for_each(|side| of_node(p, root, side))
            }
            other => Err(SqlError::internal(format!("unrecognized node type: {}", other.tag()))),
        }
    }
    from.fromlist.iter().try_for_each(|node| of_node(p, root, node))
}

fn note_result_relation(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let result = p.st[root].parse.result_relation;
    if result != 0 {
        let only = Relids::singleton(result as usize);
        // With children the rows are of them.
        let inh = p.st[root].rte(result)?.inh;
        p.st[root].leaf_result_relids = if inh { Relids::new() } else { only.clone() };
        p.st[root].all_result_relids = only;
    }
    Ok(())
}
