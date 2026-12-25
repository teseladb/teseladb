//! Translated from nodes/pathnodes.h of the reference (see NOTICE): what the planner knows while it plans.
//!
//! The reference links all of it with pointers. Here each kind is in a store of `State` and is named by its place there, so
//! that `p[rel].rows` is a field of a relation and nothing is shared. A subquery is another `Root` in the same stores.

pub mod clause;
pub mod path;
pub mod rel;
pub mod target;

use std::ops::{Deref, DerefMut, Index, IndexMut};
use std::rc::Rc;

use teseladb_rel_core::{HashMap, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::pipeline::Params;
use teseladb_rel_nodes::{
    AppendRelInfo, Bitmapset, Node, PartitionPruneInfo, PlaceHolderVar, PlanRowMark, Query,
    RTEKind, RangeTblEntry, SetOperationStmt, WindowClause,
};

use crate::distributed::network::Network;
use crate::path::eager::Eager;
use crate::util::const_fold::FoldRoot;
use crate::util::cost::ArrayLengths;
use crate::util::flatten::FlattenRoot;
use crate::util::nonnull::NotNull;
use crate::util::var::Placeholders;
use clause::{
    EquivalenceClass, EquivalenceMember, JoinDomain, OuterJoinClause, PathKey, PlaceHolderInfo,
    RestrictInfo, SpecialJoinInfo,
};
use path::{GroupingSets, Path};
use rel::{AggInfo, AggTransInfo, RelOptInfo, UpperRel};
use target::PathTarget;

/// The first identifier that is not of the initial catalogs: `FirstUnpinnedObjectId`.
const FIRST_UNPINNED: u32 = 12_000;

/// The relations of a set, by their number in the range table.
pub type Relids = Bitmapset;

macro_rules! stores {
    ($($id:ident, $of:ty, $store:ident, $add:ident, $doc:literal;)*) => {
        $(
            #[doc = $doc]
            #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
            pub struct $id(u32);

            impl Index<$id> for State {
                type Output = $of;
                fn index(&self, id: $id) -> &$of {
                    &self.$store[id.0 as usize]
                }
            }

            impl IndexMut<$id> for State {
                fn index_mut(&mut self, id: $id) -> &mut $of {
                    &mut self.$store[id.0 as usize]
                }
            }

            impl State {
                /// Keeps one and gives its name.
                pub fn $add(&mut self, one: $of) -> $id {
                    self.$store.push(one);
                    $id(self.$store.len() as u32 - 1)
                }
            }
        )*

        /// Everything known, of the query and of its subqueries.
        #[derive(Default)]
        pub struct State {
            /// What is of the whole statement.
            pub glob: Global,
            $($store: Vec<$of>,)*
        }
    };
}

stores! {
    RootId, Root, roots, add_root, "A level of a query.";
    RelId, RelOptInfo, rels, add_rel, "A relation: a table, a join or a step above them.";
    PathId, Path, paths, add_path_node, "A way to work out a relation.";
    RinfoId, RestrictInfo, rinfos, add_rinfo, "A condition.";
    EcId, EquivalenceClass, classes, add_ec, "Expressions known to be equal.";
    EmId, EquivalenceMember, members, add_em, "An expression of a class.";
    JdId, JoinDomain, domains, add_domain, "A set of relations where an equality holds.";
    SjId, SpecialJoinInfo, joins, add_special_join, "An outer join or a semijoin.";
}

/// How many relations and paths there were at a moment.
#[derive(Clone, Copy, Debug)]
pub struct Mark {
    rels: usize,
    paths: usize,
}

impl State {
    /// What there is now, to go back to it.
    pub fn mark(&self) -> Mark {
        Mark { rels: self.rels.len(), paths: self.paths.len() }
    }

    /// Frees the relations and the paths made since a moment. Nothing that stays can name them.
    pub fn forget_since(&mut self, mark: Mark) {
        self.rels.truncate(mark.rels);
        self.paths.truncate(mark.paths);
    }
}

/// What is of the whole statement: `PlannerGlobal`.
#[derive(Default)]
#[allow(missing_docs)]
pub struct Global {
    pub bound_params: Option<Params>,
    /// The plans of the subqueries, the path each comes from and its level.
    pub subplans: Vec<Node>,
    pub subpaths: Vec<Option<PathId>>,
    pub subroots: Vec<RootId>,
    pub subplan_names: Vec<String>,
    pub rewind_plan_ids: Bitmapset,
    pub finalrtable: Vec<Node>,
    pub all_relids: Relids,
    pub prunable_relids: Relids,
    pub finalrteperminfos: Vec<Node>,
    pub subrtinfos: Vec<Node>,
    pub finalrowmarks: Vec<Node>,
    pub result_relations: Vec<i32>,
    pub append_relations: Vec<Node>,
    pub part_prune_infos: Vec<Node>,
    pub relation_oids: Vec<Oid>,
    pub inval_items: Vec<Node>,
    /// The type of each parameter the plan sets while it runs.
    pub param_exec_types: Vec<Oid>,
    pub elided_nodes: Vec<Node>,
    pub last_ph_id: u32,
    pub last_row_mark_id: u32,
    pub last_plan_node_id: i32,
    pub transient_plan: bool,
    pub depends_on_role: bool,
    pub parallel_mode_ok: bool,
    pub parallel_mode_needed: bool,
    pub max_parallel_hazard: u8,
    /// Which kinds of paths are wanted, of `pgs`.
    pub default_pgs_mask: u64,
    /// What the network adds.
    pub network: Network,
    /// The columns that take no null of the tables seen.
    pub notnullatts: HashMap<Oid, Bitmapset>,
    /// What reading a page costs in the tablespaces seen, in any place and after the one before it.
    pub page_costs: HashMap<Oid, (f64, f64)>,
}

/// A parameter an outer level gives: `PlannerParamItem`.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs)]
pub struct PlannerParamItem {
    pub item: Node,
    pub param_id: i32,
}

/// A column that says which row it is: `RowIdentityVarInfo`.
#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub struct RowIdentityVarInfo {
    pub rowidvar: teseladb_rel_nodes::Var,
    pub rowidwidth: i32,
    pub rowidname: String,
    pub rowidrels: Relids,
}

/// A level of a query: `PlannerInfo`. The lists by relation have their place 0 empty.
#[derive(Clone, Default)]
#[allow(missing_docs)]
pub struct Root {
    pub parse: Query,
    pub query_level: u32,
    pub parent_root: Option<RootId>,
    pub plan_name: Option<String>,
    pub plan_params: Vec<PlannerParamItem>,
    pub outer_params: Bitmapset,
    pub simple_rels: Vec<Option<RelId>>,
    pub append_rels: Vec<Option<Rc<AppendRelInfo>>>,
    pub part_prune_infos: Vec<PartitionPruneInfo>,
    pub all_baserels: Relids,
    pub outer_join_rels: Relids,
    pub all_query_rels: Relids,
    pub join_rels: Vec<RelId>,
    pub join_rel_by_relids: HashMap<Relids, RelId>,
    /// The joins of each number of tables while they are looked for.
    pub join_rel_level: Vec<Vec<RelId>>,
    pub join_cur_level: usize,
    pub init_plans: Vec<Node>,
    pub cte_plan_ids: Vec<i32>,
    pub multiexpr_params: Vec<Vec<Node>>,
    pub join_domains: Vec<JdId>,
    pub eq_classes: Vec<EcId>,
    pub ec_merging_done: bool,
    pub left_join_clauses: Vec<OuterJoinClause>,
    pub right_join_clauses: Vec<OuterJoinClause>,
    pub full_join_clauses: Vec<OuterJoinClause>,
    pub join_info_list: Vec<SjId>,
    pub last_rinfo_serial: usize,
    pub all_result_relids: Relids,
    pub leaf_result_relids: Relids,
    pub append_rel_list: Vec<AppendRelInfo>,
    pub row_identity_vars: Vec<RowIdentityVarInfo>,
    pub row_marks: Vec<PlanRowMark>,
    pub placeholder_list: Vec<PlaceHolderInfo>,
    /// The foreign keys between the tables of the query.
    pub fkey_list: Vec<rel::ForeignKeyOptInfo>,
    pub join_alias_phvs: Vec<PlaceHolderVar>,
    pub query_pathkeys: Vec<PathKey>,
    pub group_pathkeys: Vec<PathKey>,
    pub num_groupby_pathkeys: usize,
    pub window_pathkeys: Vec<PathKey>,
    /// The windows with functions, in the order they are worked out.
    pub active_windows: Vec<WindowClause>,
    pub distinct_pathkeys: Vec<PathKey>,
    pub sort_pathkeys: Vec<PathKey>,
    pub setop_pathkeys: Vec<PathKey>,
    /// The set operation the query is a part of, when the order of its rows may serve it.
    pub operation: Option<Box<SetOperationStmt>>,
    pub initial_rels: Vec<RelId>,
    pub upper_rels: [Vec<RelId>; UpperRel::COUNT],
    pub upper_targets: [Option<std::rc::Rc<PathTarget>>; UpperRel::COUNT],
    pub processed_group_clause: Vec<Node>,
    pub processed_distinct_clause: Vec<Node>,
    pub processed_tlist: Vec<Node>,
    pub update_colnos: Vec<i32>,
    pub total_table_pages: f64,
    pub tuple_fraction: f64,
    pub limit_tuples: f64,
    pub qual_security_level: u32,
    pub has_join_rtes: bool,
    pub has_lateral_rtes: bool,
    pub has_having_qual: bool,
    pub has_pseudo_constant_quals: bool,
    pub has_alternative_subplans: bool,
    /// The numbers of the plans that are one of several for the same subquery, and of those that were chosen.
    pub alternative_plans: Bitmapset,
    pub used_plans: Bitmapset,
    pub placeholders_frozen: bool,
    pub has_recursion: bool,
    pub group_rtindex: i32,
    /// The sets of a query with `GROUPING SETS`.
    pub grouping_sets: Option<Rc<GroupingSets>>,
    /// The column of the plan below the groups that each clause of the `GROUP BY` is, by its number: `grouping_map`.
    pub grouping_map: Vec<i16>,
    pub agginfos: Vec<AggInfo>,
    pub aggtransinfos: Vec<AggTransInfo>,
    /// What is needed to group before the joins.
    pub eager: Rc<Eager>,
    /// The aggregates whose value is looked for apart, once the plan is made.
    pub minmax_aggs: Vec<crate::plan::min_max::MinMaxAgg>,
    pub num_ordered_aggs: usize,
    pub has_non_partial_aggs: bool,
    pub has_non_serial_aggs: bool,
    pub wt_param_id: i32,
    pub non_recursive_path: Option<PathId>,
    /// While the plan is made: the relations outside the nested loop in course and the parameters it has to give.
    pub cur_outer_rels: Relids,
    pub cur_outer_params: Vec<OuterParam>,
}

/// A parameter a nested loop gives to its inner side: `NestLoopParam` before it is a node.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs)]
pub struct OuterParam {
    pub paramno: i32,
    pub paramval: Node,
}

/// A planning in course: the session and what is known.
pub struct Planner<'a> {
    /// The session.
    pub s: &'a mut Session,
    /// What is known. The fields are apart so that both can be used at once.
    pub st: &'a mut State,
}

impl Deref for Planner<'_> {
    type Target = State;
    fn deref(&self) -> &State {
        self.st
    }
}

impl DerefMut for Planner<'_> {
    fn deref_mut(&mut self) -> &mut State {
        self.st
    }
}

fn place(rti: i32) -> SqlResult<usize> {
    usize::try_from(rti)
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| SqlError::internal(format!("invalid range table reference {rti}")))
}

impl Root {
    /// The entry of the range table with a number.
    pub fn rte(&self, rti: i32) -> SqlResult<&RangeTblEntry> {
        match self.parse.rtable.get(place(rti)? - 1) {
            Some(Node::RangeTblEntry(entry)) => Ok(entry),
            _ => Err(SqlError::internal(format!("invalid range table reference {rti}"))),
        }
    }

    /// The same, to change it.
    pub fn rte_mut(&mut self, rti: i32) -> SqlResult<&mut RangeTblEntry> {
        match self.parse.rtable.get_mut(place(rti)? - 1) {
            Some(Node::RangeTblEntry(entry)) => Ok(entry),
            _ => Err(SqlError::internal(format!("invalid range table reference {rti}"))),
        }
    }

    /// `find_base_rel_noerr`: a relation of the `FROM`, if it was made.
    pub fn base_rel_opt(&self, rti: i32) -> Option<RelId> {
        usize::try_from(rti).ok().and_then(|n| self.simple_rels.get(n).copied().flatten())
    }

    /// `find_base_rel`: a relation of the `FROM`.
    pub fn base_rel(&self, rti: i32) -> SqlResult<RelId> {
        self.base_rel_opt(rti)
            .ok_or_else(|| SqlError::internal(format!("no relation entry for relid {rti}")))
    }

    /// The numbers of the relations made, in order.
    pub fn base_rels(&self) -> impl Iterator<Item = RelId> + '_ {
        self.simple_rels.iter().filter_map(|r| *r)
    }

    /// The members of a set that are not outer joins.
    pub fn without_outer_joins(&self, relids: &Relids) -> Relids {
        relids.difference(&self.outer_join_rels)
    }
}

impl State {
    /// The levels of the query.
    pub fn roots(&self) -> &[Root] {
        &self.roots
    }

    /// A level of the query seen as what `util` asks for.
    pub fn view(&mut self, root: RootId) -> View<'_> {
        View { st: self, root }
    }

    /// `find_join_rel`: the relation of a set of tables, if it was made.
    pub fn find_join_rel(&self, root: RootId, relids: &Relids) -> Option<RelId> {
        self[root].join_rel_by_relids.get(relids).copied()
    }

    /// A placeholder of a level, by its number.
    pub fn placeholder(&self, root: RootId, id: u32) -> Option<&PlaceHolderInfo> {
        self[root].placeholder_list.iter().find(|p| p.ph_var.phid == id)
    }
}

/// A level of the query as `util` sees it.
pub struct View<'a> {
    st: &'a mut State,
    root: RootId,
}

/// A level of the query, only to read.
#[derive(Clone, Copy)]
pub struct Seen<'a> {
    /// What is known.
    pub st: &'a State,
    /// The level.
    pub root: RootId,
}

impl Placeholders for Seen<'_> {
    fn placed(&self, id: u32) -> Option<(&Bitmapset, &Bitmapset)> {
        self.st.placeholder(self.root, id).map(|p| (&p.ph_var.phrels, &p.ph_eval_at))
    }
}

impl Placeholders for View<'_> {
    fn placed(&self, id: u32) -> Option<(&Bitmapset, &Bitmapset)> {
        self.st.placeholder(self.root, id).map(|p| (&p.ph_var.phrels, &p.ph_eval_at))
    }
}

impl FlattenRoot for View<'_> {
    fn make_placeholder(&mut self, expr: Node, rels: Bitmapset) -> PlaceHolderVar {
        self.st.make_placeholder(expr, rels)
    }

    fn join_alias_placeholders(&mut self) -> &mut Vec<PlaceHolderVar> {
        &mut self.st[self.root].join_alias_phvs
    }
}

impl State {
    /// `make_placeholder_expr`: a placeholder with a new number.
    pub fn make_placeholder(&mut self, expr: Node, rels: Relids) -> PlaceHolderVar {
        self.glob.last_ph_id += 1;
        PlaceHolderVar {
            phexpr: Some(expr),
            phrels: rels,
            phid: self.glob.last_ph_id,
            ..PlaceHolderVar::default()
        }
    }
}

impl NotNull for View<'_> {
    fn not_null(&mut self, _: &mut Session, varno: i32, attno: i16) -> SqlResult<bool> {
        let Ok(attno) = usize::try_from(attno) else { return Ok(false) };
        let root = &self.st[self.root];
        if let Some(rel) = root.base_rel_opt(varno) {
            return Ok(self.st[rel].notnullattnums.contains(attno));
        }
        let rte = root.rte(varno)?;
        let partitioned =
            rte.relkind == teseladb_rel_core::ids::pg_class::RELKIND_PARTITIONED_TABLE;
        // A child can take nulls where its parent does not.
        if rte.rtekind != RTEKind::RteRelation || (rte.inh && !partitioned) {
            return Ok(false);
        }
        Ok(self.st.glob.notnullatts.get(&rte.relid).is_some_and(|c| c.contains(attno)))
    }
}

impl FoldRoot for View<'_> {
    fn uses_function(&mut self, function: Oid) {
        self.st
            .glob
            .record_plan_dependency(teseladb_rel_core::ids::CacheId::Procoid as i32, function);
    }

    fn uses_type(&mut self, type_oid: Oid) {
        self.st
            .glob
            .record_plan_dependency(teseladb_rel_core::ids::CacheId::Typeoid as i32, type_oid);
    }
}

impl ArrayLengths for View<'_> {
    fn array_length(&mut self, s: &mut Session, node: &Node) -> SqlResult<Option<f64>> {
        crate::selfuncs::variable::array_length(&mut Planner { s, st: self.st }, self.root, node)
    }
}

impl Global {
    /// `record_plan_function_dependency` and `record_plan_type_dependency`: the plan is no good if this row changes.
    pub fn record_plan_dependency(&mut self, cache: i32, oid: Oid) {
        if oid.0 < FIRST_UNPINNED {
            return;
        }
        let item = teseladb_rel_nodes::PlanInvalItem { cache_id: cache, hash_value: oid.0 };
        self.inval_items.push(item.into());
    }
}
