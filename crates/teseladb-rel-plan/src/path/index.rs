//! Translated from optimizer/path/indxpath.c of the reference (see NOTICE): the ways to read a table by one of its indexes.

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_am, pg_proc};
use teseladb_rel_core::index_method::ExtensionMethod;
use teseladb_rel_core::{CacheId, SqlResult};
use teseladb_rel_nodes::{CompareType, JoinType, Node, ScanDirection};

use super::all::is_dummy;
use super::bitmap::offer_bitmaps;
use super::cost::pgs;
use super::ec_join::{implied_for_column, join_implied_equalities};
use super::index_match::{collation_matches, match_column, match_operand};
use super::index_order::{OrderBy, match_order};
use super::keys::{build_index_pathkeys, truncate_useless};
use super::make::{ScanOrder, index_scan, offer};
use super::merge_keys::has_useful_keys;
use crate::distributed::partial::offer_index;
use crate::fast::key_index;
use crate::info::clause::PathKey;
use crate::info::path::{IndexClause, Path, PathKind};
use crate::info::rel::{IndexOptInfo, RelKind};
use crate::info::{EcId, EmId, PathId, Planner, RelId, Relids, RinfoId, RootId, State};
use crate::selfuncs::groups::estimate_num_groups;
use crate::util::appendinfo::parents_of;
use crate::util::clauses::contain_mutable_functions;
use crate::util::opfamily::strategy_in;
use crate::util::predtest::implied_by;
use crate::util::restrict::{is_movable_to, is_securely_promotable};
use crate::util::var::{FIRST_LOW_INVALID_ATTRIBUTE, pull_varattnos};

/// `check_index_predicates`: the conditions each index has to see to.
pub fn check_index_predicates(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let conditions = p.st[rel].baserestrictinfo.clone();
    for index in &mut p.st[rel].indexlist {
        Rc::make_mut(index).indrestrictinfo = conditions.clone();
    }
    if p.st[rel].indexlist.iter().all(|index| index.indpred.is_empty()) {
        return Ok(());
    }
    // The conditions of the joins say too which rows are of any use.
    let mut known = conditions.clone();
    known.extend(p.st[rel].joininfo.iter().filter(|r| is_movable_to(&p.st[**r], &p.st[rel])));
    let mut own = p.st[rel].relids.clone();
    if p.st[rel].kind == RelKind::OtherMember {
        own = parents_of(p.st, root, rel);
    }
    let others = p.st[root].all_query_rels.difference(&own);
    let others = others.difference(&p.st[rel].nulling_relids);
    if !others.is_empty() {
        let all = p.st[rel].relids.union(&others);
        known.extend(join_implied_equalities(p, root, &all, &others, rel, false)?);
    }
    let known: Vec<_> = known.iter().map(|r| p.st[*r].clause.clone()).collect();
    let relid = p.st[rel].relid;
    // A row that is written or locked is looked at again with all its conditions.
    let is_target = p.st[root].all_result_relids.contains(relid as usize)
        || p.st[root].row_marks.iter().any(|mark| mark.rti == relid as u32);
    for i in 0..p.st[rel].indexlist.len() {
        let index = p.st[rel].indexlist[i].clone();
        if index.indpred.is_empty() {
            continue;
        }
        let pred_ok = index.pred_ok || implied_by(p.s, &index.indpred, &known, false)?;
        let mut left = conditions.clone();
        if !is_target && index.am.optional_key {
            left.clear();
            for rinfo in &conditions {
                let clause = p.st[*rinfo].clause.clone();
                if contain_mutable_functions(p.s, &clause)?
                    || !implied_by(p.s, &[clause], &index.indpred, false)?
                {
                    left.push(*rinfo);
                }
            }
        }
        let index = Rc::make_mut(&mut p.st[rel].indexlist[i]);
        index.pred_ok = pred_ok;
        index.indrestrictinfo = left;
    }
    Ok(())
}

/// The conditions an index can answer, by its columns: `IndexClauseSet`.
pub(super) type ClauseSet = Vec<Vec<IndexClause>>;

/// `create_index_paths`.
pub fn create_index_paths(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let indexes = match key_index(p, root, rel)? {
        Some(key) => vec![key],
        None => p.st[rel].indexlist.clone(),
    };
    let (mut own_bitmaps, mut join_bitmaps) = (Vec::new(), Vec::new());
    let mut join_ors: Vec<RinfoId> = Vec::new();
    for index in indexes {
        if !index.indpred.is_empty() && !index.pred_ok {
            continue;
        }
        let empty: ClauseSet = vec![Vec::new(); index.nkeycolumns];
        let mut own = empty.clone();
        for rinfo in &index.indrestrictinfo {
            match_clause(p, root, rel, *rinfo, &index, &mut own)?;
        }
        own_bitmaps.extend(offer_paths(p, root, rel, &index, &own)?);
        if is_search(p, &index, own.iter().flatten())? {
            leave_whole_scans(p.st, rel);
        }
        let (mut joins, mut classes) = (empty.clone(), empty);
        for rinfo in p.st[rel].joininfo.clone() {
            if is_movable_to(&p.st[rinfo], &p.st[rel]) {
                if p.st[rinfo].orclause.is_some() && !join_ors.contains(&rinfo) {
                    join_ors.push(rinfo);
                }
                match_clause(p, root, rel, rinfo, &index, &mut joins)?;
            }
        }
        match_classes(p, root, rel, &index, &mut classes)?;
        let (seen, bitmaps) = (Vec::new(), Vec::new());
        let mut parts = Parameterized { root, rel, index, own, joins, classes, seen, bitmaps };
        parts.build(p)?;
        join_bitmaps.append(&mut parts.bitmaps);
    }
    offer_bitmaps(p, root, rel, (own_bitmaps, join_bitmaps), &join_ors)
}

/// Takes out the scans of the whole table: a search is what its index finds.
fn leave_whole_scans(st: &mut State, rel: RelId) {
    let whole = |st: &State, id: &PathId| matches!(st[*id].kind, PathKind::Scan(_));
    let paths = st[rel].pathlist.iter().filter(|id| !whole(st, id)).copied().collect();
    let partial = st[rel].partial_pathlist.iter().filter(|id| !whole(st, id)).copied().collect();
    st[rel].pathlist = paths;
    st[rel].partial_pathlist = partial;
}

/// Whether some of the conditions is a search of an extension, and not only one that leaves rows out.
fn is_search<'c>(
    p: &mut Planner<'_>,
    index: &IndexOptInfo,
    clauses: impl IntoIterator<Item = &'c IndexClause>,
) -> SqlResult<bool> {
    let Some(ExtensionMethod::Search(method)) = &index.extension else { return Ok(false) };
    for clause in clauses {
        let Node::OpExpr(e) = &p.st[clause.rinfo].clause else { continue };
        let strategy = strategy_in(p.s, e.opno, index.opfamily[clause.indexcol])?;
        if method.searches.iter().any(|search| i32::from(*search) == i32::from(strategy)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The order a search gives its rows in, if the query asks for it: from the most to the least score.
fn score_order(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    index: &IndexOptInfo,
) -> SqlResult<Vec<PathKey>> {
    let Some(ExtensionMethod::Search(method)) = &index.extension else { return Ok(Vec::new()) };
    let Some(key) = p.st[root].query_pathkeys.first().copied() else { return Ok(Vec::new()) };
    if key.cmptype != CompareType::CompareGt {
        return Ok(Vec::new());
    }
    for em in p.st[key.ec].members.clone() {
        let Node::FuncExpr(call) = &p.st[em].expr else { continue };
        let (function, args) = (call.funcid, &call.args[..]);
        let [Node::Var(var)] = args else { continue };
        if var.varattno != 0 || var.varno != p.st[rel].relid || var.varlevelsup != 0 {
            continue;
        }
        let row = p.s.need(CacheId::Procoid, &[function.into()])?;
        if row.str(pg_proc::PROSRC)? == method.score {
            return Ok(vec![key]);
        }
    }
    Ok(Vec::new())
}

/// `match_eclass_clauses_to_index`: the conditions the classes say of each column of an index.
fn match_classes(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    index: &IndexOptInfo,
    found: &mut ClauseSet,
) -> SqlResult<()> {
    if !p.st[rel].has_eclass_joins {
        return Ok(());
    }
    let prohibited = p.st[rel].lateral_referencers.clone();
    for column in 0..index.nkeycolumns {
        // `ec_member_matches_indexcol`.
        let mut matches = |p: &mut Planner<'_>, ec: EcId, em: EmId| {
            let class = &p.st[ec];
            let family = &index.opfamily[column];
            Ok((index.relam != pg_am::BTREE_AM_OID || class.opfamilies.contains(family))
                && collation_matches(index.indexcollations[column], class.collation)
                && match_operand(p.st, rel, &p.st[em].expr, column, index)?)
        };
        for rinfo in implied_for_column(p, root, rel, &prohibited, &mut matches)? {
            match_clause(p, root, rel, rinfo, index, found)?;
        }
    }
    Ok(())
}

/// The paths of an index that need columns of other relations.
struct Parameterized {
    root: RootId,
    rel: RelId,
    index: Rc<IndexOptInfo>,
    own: ClauseSet,
    joins: ClauseSet,
    classes: ClauseSet,
    /// The relations looked at.
    seen: Vec<Relids>,
    /// The ones that can give a bitmap.
    bitmaps: Vec<PathId>,
}

impl Parameterized {
    /// `consider_index_join_clauses`.
    fn build(&mut self, p: &mut Planner<'_>) -> SqlResult<()> {
        let mut considered = 0;
        for column in 0..self.index.nkeycolumns {
            for clauses in [self.joins[column].clone(), self.classes[column].clone()] {
                considered += clauses.len();
                self.build_for(p, &clauses, considered)?;
            }
        }
        Ok(())
    }

    /// `consider_index_join_outer_rels`: with the relations of each condition, and with them and those of others.
    fn build_for(
        &mut self,
        p: &mut Planner<'_>,
        clauses: &[IndexClause],
        considered: usize,
    ) -> SqlResult<()> {
        for clause in clauses {
            let relids = p.st[clause.rinfo].clause_relids.clone();
            let parent = p.st[clause.rinfo].parent_ec;
            if self.seen.contains(&relids) {
                continue;
            }
            for at in 0..self.seen.len() {
                let old = self.seen[at].clone();
                if relids.is_subset(&old) || old.is_subset(&relids) {
                    continue;
                }
                // Another condition of the same class says the same.
                let used = parent.is_some()
                    && clauses
                        .iter()
                        .map(|c| &p.st[c.rinfo])
                        .any(|r| r.parent_ec == parent && r.clause_relids.is_subset(&old));
                if used {
                    continue;
                }
                // There would be too many.
                if self.seen.len() >= 10 * considered {
                    break;
                }
                self.build_with(p, relids.union(&old))?;
            }
            self.build_with(p, relids)?;
        }
        Ok(())
    }

    /// `get_join_index_paths`: with the columns of these relations.
    fn build_with(&mut self, p: &mut Planner<'_>, relids: Relids) -> SqlResult<()> {
        if self.seen.contains(&relids) {
            return Ok(());
        }
        let mut set: ClauseSet = Vec::new();
        for column in 0..self.index.nkeycolumns {
            let within = |c: &&IndexClause| p.st[c.rinfo].clause_relids.is_subset(&relids);
            let mut found: Vec<_> = self.joins[column].iter().filter(within).cloned().collect();
            // One of a class is enough.
            found.extend(self.classes[column].iter().find(within).cloned());
            found.extend(self.own[column].iter().cloned());
            set.push(found);
        }
        self.bitmaps.extend(offer_paths(p, self.root, self.rel, &self.index, &set)?);
        self.seen.push(relids);
        Ok(())
    }
}

/// `get_index_paths`: offers the scans of an index with some conditions, and gives those that can make a bitmap.
fn offer_paths(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    index: &Rc<IndexOptInfo>,
    set: &ClauseSet,
) -> SqlResult<Vec<PathId>> {
    let mut bitmaps = Vec::new();
    let of = IndexUse { useful_predicate: index.pred_ok, only_bitmap: false };
    let (paths, skipped) = build_paths(p, root, rel, index, set, of)?;
    for path in paths {
        let PathKind::Index(scan) = &path.kind else { continue };
        if index.am.has_getbitmap && (path.pathkeys.is_empty() || scan.selectivity < 1.0) {
            bitmaps.push(p.st.add_path_node(path.clone()));
        }
        if index.am.has_gettuple {
            offer(p.st, path);
        }
    }
    if skipped {
        // The method does not know the lists of values: a bitmap is made with each value.
        let of = IndexUse { useful_predicate: false, only_bitmap: true };
        let (paths, _) = build_paths(p, root, rel, index, set, of)?;
        bitmaps.extend(paths.into_iter().map(|path| p.st.add_path_node(path)));
    }
    Ok(bitmaps)
}

/// What the paths of an index are for.
#[derive(Clone, Copy)]
pub(super) struct IndexUse {
    /// Whether its predicate alone leaves out rows that are not wanted.
    pub useful_predicate: bool,
    /// Whether it only has to give a bitmap: `ST_BITMAPSCAN`.
    pub only_bitmap: bool,
}

/// `build_index_paths`, and whether some list of values was left out because the method does not know them.
pub(super) fn build_paths(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    index: &Rc<IndexOptInfo>,
    set: &ClauseSet,
    of: IndexUse,
) -> SqlResult<(Vec<Path>, bool)> {
    let (mut result, mut clauses, mut skipped) = (Vec::new(), Vec::new(), false);
    if of.only_bitmap && !index.am.has_getbitmap {
        return Ok((result, skipped));
    }
    for column in set {
        for clause in column {
            let is_list = matches!(p.st[clause.rinfo].clause, Node::ScalarArrayOpExpr(_));
            if !of.only_bitmap && !index.am.search_array && is_list {
                skipped = true;
                continue;
            }
            clauses.push(clause.clone());
        }
    }
    // A method that needs a condition takes it on any of its columns, and one that searches needs a search.
    let searches = is_search(p, index, &clauses)?;
    let lacks_search = matches!(index.extension, Some(ExtensionMethod::Search(_))) && !searches;
    if lacks_search || clauses.is_empty() && !index.am.optional_key {
        return Ok((result, skipped));
    }
    let mut outer = p.st[rel].lateral_relids.clone();
    for clause in &clauses {
        outer = outer.union(&p.st[clause.rinfo].clause_relids);
    }
    outer.remove(p.st[rel].relid as usize);
    let loop_count = loop_count(p, root, p.st[rel].relid, &outer)?;
    let ordered =
        !of.only_bitmap && !index.sortopfamily.is_empty() && has_useful_keys(p.st, root, rel);
    let only = !of.only_bitmap && check_index_only(p, rel, index)?;
    let mut order = OrderBy::default();
    if !of.only_bitmap && !ordered && index.am.can_order_by_op && has_useful_keys(p.st, root, rel) {
        order = match_order(p, root, rel, index)?;
    }
    for backward in [false, true] {
        let mut keys = Vec::new();
        if ordered {
            keys = build_index_pathkeys(p, root, rel, index, backward)?;
            keys = truncate_useless(p.st, root, rel, keys);
        }
        if !backward && !order.keys.is_empty() {
            keys = order.keys.clone();
        }
        if !backward && searches && !of.only_bitmap {
            keys = score_order(p, root, rel, index)?;
        }
        let forward = !backward && (!clauses.is_empty() || of.useful_predicate || only);
        if keys.is_empty() && !forward {
            continue;
        }
        let direction = if backward {
            ScanDirection::BackwardScanDirection
        } else {
            ScanDirection::ForwardScanDirection
        };
        let whose = (rel, index.clone());
        let (orderbys, orderbycols) = (order.clauses.clone(), order.columns.clone());
        let how = ScanOrder { pathkeys: keys, orderbys, orderbycols, direction, only };
        let made = index_scan(p, root, whose, clauses.clone(), how, &outer, loop_count)?;
        let Some(path) = made else { continue };
        if !of.only_bitmap {
            offer_index(p, root, &path)?;
        }
        result.push(path);
    }
    Ok((result, skipped))
}

/// `get_loop_count`: how many times a scan that needs columns of others is done, by the least of them.
pub fn loop_count(p: &mut Planner<'_>, root: RootId, relid: i32, outer: &Relids) -> SqlResult<f64> {
    let mut least: Option<f64> = None;
    for other in outer.iter() {
        let Some(rel) = p.st[root].base_rel_opt(other as i32) else { continue };
        if is_dummy(p.st, rel) {
            continue;
        }
        let rows = rows_for_semijoins(p, root, relid as usize, other, p.st[rel].rows)?;
        least = Some(least.map_or(rows, |least| least.min(rows)));
    }
    Ok(least.unwrap_or(1.0))
}

/// `adjust_rowcount_for_semijoins`: the right side of a semijoin may be joined first, without its equal rows.
fn rows_for_semijoins(
    p: &mut Planner<'_>,
    root: RootId,
    relid: usize,
    outer: usize,
    mut rows: f64,
) -> SqlResult<f64> {
    for id in p.st[root].join_info_list.clone() {
        let sj = &p.st[id];
        if sj.jointype != JoinType::JoinSemi
            || !sj.syn_lefthand.contains(relid)
            || !sj.syn_righthand.contains(outer)
        {
            continue;
        }
        // `approximate_joinrel_size`.
        let rels = sj.syn_righthand.iter().filter_map(|r| p.st[root].base_rel_opt(r as i32));
        let raw = rels.filter(|r| !is_dummy(p.st, *r)).map(|r| p.st[r].rows).product();
        let exprs = sj.semi_rhs_exprs.clone();
        rows = rows.min(estimate_num_groups(p, root, &exprs, raw)?);
    }
    Ok(rows)
}

/// `check_index_only`: whether the index has every column the query needs.
fn check_index_only(p: &Planner<'_>, rel: RelId, index: &IndexOptInfo) -> SqlResult<bool> {
    let r = &p.st[rel];
    if r.pgs_mask & pgs::CONSIDER_INDEXONLY == 0 {
        return Ok(false);
    }
    let mut used = Relids::new();
    let conditions = index.indrestrictinfo.iter().map(|c| &p.st[*c].clause);
    for node in r.reltarget.exprs.iter().chain(conditions) {
        pull_varattnos(node, r.relid, &mut used)?;
    }
    let columns = index.indexkeys.iter().zip(&index.canreturn);
    let given: Relids = columns
        .filter(|(attno, can)| **can && **attno != 0)
        .map(|(attno, _)| (i32::from(*attno) - FIRST_LOW_INVALID_ATTRIBUTE) as usize)
        .collect();
    Ok(used.is_subset(&given))
}

/// `match_clause_to_index`: adds a condition to those of the first column that can answer it.
pub(super) fn match_clause(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    rinfo: RinfoId,
    index: &IndexOptInfo,
    set: &mut ClauseSet,
) -> SqlResult<()> {
    let r = &p.st[rinfo];
    if r.pseudoconstant || !is_securely_promotable(r, &p.st[rel]) {
        return Ok(());
    }
    for (column, found) in set.iter_mut().enumerate() {
        if found.iter().any(|c| c.rinfo == rinfo) {
            return Ok(());
        }
        if let Some(matched) = match_column(p, root, rel, rinfo, column, index)? {
            found.push(IndexClause {
                rinfo,
                indexquals: matched.quals,
                lossy: matched.lossy,
                indexcol: column,
                indexcols: matched.columns,
            });
            return Ok(());
        }
    }
    Ok(())
}
