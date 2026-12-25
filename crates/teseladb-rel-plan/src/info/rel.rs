//! The relations of nodes/pathnodes.h of the reference (see NOTICE): tables, joins and the steps above them, with their
//! indexes.
#![allow(missing_docs)]

use std::rc::Rc;

use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::index_method::ExtensionMethod;
use teseladb_rel_core::{Datum, Oid};
use teseladb_rel_nodes::partition::{PartitionBounds, PartitionDesc, PartitionKey};
use teseladb_rel_nodes::{Bitmapset, Node, RTEKind};

use super::clause::PathKey;
use super::path::ParamPathInfo;
use super::target::PathTarget;
use super::{EcId, EmId, PathId, RelId, Relids, RinfoId, RootId};
use crate::foreign::Wrapper;
use crate::path::eager::RelAggInfo;
use crate::util::cost::QualCost;

/// The first column of `attr_needed`, less one: the columns of the system are below 0.
pub const FIRST_LOW_INVALID_ATTRIBUTE: i16 = -7;

/// `RelOptKind`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RelKind {
    #[default]
    Base,
    Join,
    OtherMember,
    OtherJoin,
    Upper,
    OtherUpper,
}

/// The steps above the joins: `UpperRelationKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpperRel {
    SetOp,
    PartialGroupAgg,
    GroupAgg,
    Window,
    PartialDistinct,
    Distinct,
    Ordered,
    Final,
}

impl UpperRel {
    /// How many there are.
    pub const COUNT: usize = UpperRel::Final as usize + 1;
}

/// How the rows of a partitioned table are in its partitions.
#[derive(Clone, Debug)]
pub struct PartInfo {
    pub key: Rc<PartitionKey>,
    pub desc: Rc<PartitionDesc>,
    /// The columns of the key, over the relation of the query.
    pub exprs: Vec<Node>,
    /// What its rows meet for the table to be itself a partition.
    pub qual: Vec<Node>,
}

/// By what the rows of a relation are in partitions: `PartitionScheme`, `partexprs` and `nullable_partexprs`.
#[derive(Clone, Debug)]
pub struct PartKeys {
    /// The key of one of the tables; those of all of them are alike.
    pub key: Rc<PartitionKey>,
    /// The expressions that are each column of the key.
    pub exprs: Vec<Vec<Node>>,
    /// Those that are it, or null because of an outer join.
    pub nullable: Vec<Vec<Node>>,
}

/// The bounds of the partitions of a relation.
#[derive(Clone, Debug)]
pub enum PartBounds {
    /// Those of a table.
    Table(Rc<PartitionDesc>),
    /// Those of a join between tables that have others.
    Merged(Rc<PartitionBounds>),
}

impl PartBounds {
    /// The bounds; `None` when there are no partitions.
    pub fn get(&self) -> Option<&PartitionBounds> {
        match self {
            PartBounds::Table(desc) => desc.bounds.as_ref(),
            PartBounds::Merged(bounds) => Some(bounds),
        }
    }
}

/// `RelOptInfo`.
#[derive(Clone, Debug, Default)]
pub struct RelOptInfo {
    pub kind: RelKind,
    pub relids: Relids,
    pub rows: f64,
    pub consider_startup: bool,
    pub consider_param_startup: bool,
    pub consider_parallel: bool,
    pub pgs_mask: u64,
    pub reltarget: Rc<PathTarget>,
    pub pathlist: Vec<PathId>,
    pub ppilist: Vec<Rc<ParamPathInfo>>,
    pub partial_pathlist: Vec<PathId>,
    pub cheapest_startup_path: Option<PathId>,
    pub cheapest_total_path: Option<PathId>,
    pub cheapest_parameterized_paths: Vec<PathId>,
    pub direct_lateral_relids: Relids,
    pub lateral_relids: Relids,
    // Of a relation of the range table.
    pub relid: i32,
    pub reltablespace: Oid,
    pub rtekind: RTEKind,
    pub min_attr: i16,
    pub max_attr: i16,
    pub attr_needed: Vec<Relids>,
    pub attr_widths: Vec<i32>,
    pub notnullattnums: Bitmapset,
    pub nulling_relids: Relids,
    pub lateral_vars: Vec<Node>,
    pub lateral_referencers: Relids,
    pub indexlist: Vec<Rc<IndexOptInfo>>,
    pub statlist: Vec<Rc<StatisticExtInfo>>,
    pub pages: f64,
    pub tuples: f64,
    pub allvisfrac: f64,
    /// How many ranges have its rows, when some are of other nodes.
    pub ranges: f64,
    pub eclass_indexes: Bitmapset,
    pub subroot: Option<RootId>,
    pub subplan_params: Vec<super::PlannerParamItem>,
    pub rel_parallel_workers: i32,
    pub has_tid_range: bool,
    pub serverid: Oid,
    pub userid: Oid,
    pub useridiscurrent: bool,
    pub wrapper: Option<Wrapper>,
    pub unique_for_rels: Vec<UniqueRelInfo>,
    pub non_unique_for_rels: Vec<Relids>,
    /// The same without equal rows, for the right side of a semijoin.
    pub unique_rel: Option<RelId>,
    pub unique_pathkeys: Vec<PathKey>,
    pub unique_groupclause: Vec<Node>,
    /// The same with its rows grouped in part, and how: of the relation itself, and of the one of its groups.
    pub grouped_rel: Option<RelId>,
    pub agg_info: Option<RelAggInfo>,
    pub baserestrictinfo: Vec<RinfoId>,
    pub baserestrictcost: QualCost,
    pub baserestrict_min_security: u32,
    pub joininfo: Vec<RinfoId>,
    pub has_eclass_joins: bool,
    pub consider_partitionwise_join: bool,
    pub parent: Option<RelId>,
    pub top_parent: Option<RelId>,
    pub top_parent_relids: Relids,
    pub part: Option<Rc<PartInfo>>,
    /// The same of a table and of a join whose rows are in partitions as those of its sides.
    pub part_keys: Option<Rc<PartKeys>>,
    pub part_bounds: Option<PartBounds>,
    /// Whether the bounds are not those of both sides.
    pub parts_merged: bool,
    /// How many there are; `None` until it is known.
    pub nparts: Option<usize>,
    pub part_rels: Vec<Option<RelId>>,
    pub live_parts: Bitmapset,
    pub all_partrels: Relids,
}

impl RelOptInfo {
    /// `IS_SIMPLE_REL`.
    pub fn is_simple(&self) -> bool {
        matches!(self.kind, RelKind::Base | RelKind::OtherMember)
    }

    /// `IS_JOIN_REL`.
    pub fn is_join(&self) -> bool {
        matches!(self.kind, RelKind::Join | RelKind::OtherJoin)
    }

    /// `IS_OTHER_REL`.
    pub fn is_other(&self) -> bool {
        matches!(self.kind, RelKind::OtherMember | RelKind::OtherJoin | RelKind::OtherUpper)
    }

    /// The relations a path of others can say that it needs of it: as it is, and the one it is a part of.
    pub fn known_as(&self) -> Relids {
        self.relids.union(&self.top_parent_relids)
    }

    /// The same without what it is a part of, which goes in its place: the paths of a join by partitions need the columns of the
    /// whole tables until the plan is written.
    pub fn of_top(&self) -> &Relids {
        if self.top_parent.is_some() { &self.top_parent_relids } else { &self.relids }
    }

    /// `IS_PARTITIONED_REL`, but for whether it is known that it has no rows.
    pub fn is_partitioned(&self) -> bool {
        self.part_keys.is_some() && self.nparts != Some(0) && !self.part_rels.is_empty()
    }

    /// The place of a column in `attr_needed` and `attr_widths`.
    pub fn attr(&self, attno: i16) -> Option<usize> {
        let at = usize::try_from(i32::from(attno) - i32::from(self.min_attr)).ok()?;
        (attno <= self.max_attr).then_some(at)
    }
}

/// `UniqueRelInfo`.
#[derive(Clone, Debug)]
pub struct UniqueRelInfo {
    pub outerrelids: Relids,
    pub self_join: bool,
    pub extra_clauses: Vec<RinfoId>,
}

/// An index of a relation: `IndexOptInfo`. Which relation it is of is known where it is found.
#[derive(Clone, Debug, Default)]
pub struct IndexOptInfo {
    pub indexoid: Oid,
    pub reltablespace: Oid,
    pub pages: f64,
    pub tuples: f64,
    pub tree_height: i32,
    pub ncolumns: usize,
    pub nkeycolumns: usize,
    pub indexkeys: Vec<i16>,
    pub indexcollations: Vec<Oid>,
    pub opfamily: Vec<Oid>,
    pub opcintype: Vec<Oid>,
    /// Empty when the index gives no order.
    pub sortopfamily: Vec<Oid>,
    pub reverse_sort: Vec<bool>,
    pub nulls_first: Vec<bool>,
    pub opclassoptions: Vec<Option<Datum>>,
    pub canreturn: Vec<bool>,
    pub relam: Oid,
    /// The method of the initial catalogs that has its handler: `relam`, but for one that a client made. What the functions of
    /// the method say goes by it.
    pub method: Oid,
    pub indexprs: Vec<Node>,
    pub indpred: Vec<Node>,
    pub indextlist: Vec<Node>,
    pub indrestrictinfo: Vec<RinfoId>,
    pub pred_ok: bool,
    pub unique: bool,
    /// Whether it is the table itself, by its primary key.
    pub primary: bool,
    pub nullsnotdistinct: bool,
    pub immediate: bool,
    pub disabled: bool,
    pub hypothetical: bool,
    pub am: AmRoutine,
    /// The access method when it is of an extension.
    pub extension: Option<ExtensionMethod>,
    /// The options given when it was made, each a name and its text.
    pub options: Vec<(String, String)>,
}

impl IndexOptInfo {
    /// An option given when it was made, when it is a number.
    pub fn option(&self, name: &str) -> Option<f64> {
        let (_, value) = self.options.iter().find(|(given, _)| given == name)?;
        value.parse().ok()
    }
}

/// What a method of access can do, of `IndexAmRoutine`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AmRoutine {
    pub can_order: bool,
    pub can_order_by_op: bool,
    pub optional_key: bool,
    pub search_array: bool,
    pub search_nulls: bool,
    pub has_gettuple: bool,
    pub has_getbitmap: bool,
    pub can_parallel: bool,
    pub can_mark_pos: bool,
    /// Whether some column can be given back from the index.
    pub can_return: bool,
}

impl AmRoutine {
    /// What the methods of the initial catalogs can do. The rows of a table are in its primary key and every index is a tree of
    /// ordered keys in the store (D-252), but the planner sees of each method what the reference says of it.
    pub fn of(method: Oid) -> Option<AmRoutine> {
        use teseladb_rel_core::ids::pg_am;
        let none = AmRoutine::default();
        Some(match method {
            pg_am::BTREE_AM_OID => AmRoutine {
                can_order: true,
                optional_key: true,
                search_array: true,
                search_nulls: true,
                has_gettuple: true,
                has_getbitmap: true,
                can_parallel: true,
                can_mark_pos: true,
                can_return: true,
                ..none
            },
            pg_am::HASH_AM_OID => AmRoutine { has_gettuple: true, has_getbitmap: true, ..none },
            pg_am::GIST_AM_OID => AmRoutine {
                can_order_by_op: true,
                optional_key: true,
                search_nulls: true,
                has_gettuple: true,
                has_getbitmap: true,
                can_return: true,
                ..none
            },
            pg_am::GIN_AM_OID => AmRoutine { optional_key: true, has_getbitmap: true, ..none },
            pg_am::SPGIST_AM_OID => AmRoutine {
                can_order_by_op: true,
                optional_key: true,
                search_nulls: true,
                has_gettuple: true,
                has_getbitmap: true,
                can_return: true,
                ..none
            },
            pg_am::BRIN_AM_OID => {
                AmRoutine { optional_key: true, search_nulls: true, has_getbitmap: true, ..none }
            }
            _ => return None,
        })
    }

    /// What the methods of an extension can do: those by distance only give an order, and those of a search only answer
    /// conditions.
    pub fn of_extension(method: &ExtensionMethod) -> AmRoutine {
        let by_distance = matches!(method, ExtensionMethod::Distance(_));
        AmRoutine {
            can_order_by_op: by_distance,
            // There is nothing to look for without a condition.
            optional_key: by_distance,
            has_gettuple: true,
            ..AmRoutine::default()
        }
    }
}

/// Whether a relation of a kind has rows of its own.
pub fn has_storage(kind: u8) -> bool {
    matches!(
        kind,
        pg_class::RELKIND_RELATION
            | pg_class::RELKIND_INDEX
            | pg_class::RELKIND_SEQUENCE
            | pg_class::RELKIND_TOASTVALUE
            | pg_class::RELKIND_MATVIEW
    )
}

/// A foreign key between two tables of the query: `ForeignKeyOptInfo`.
#[derive(Clone, Debug, Default)]
pub struct ForeignKeyOptInfo {
    pub con_relid: i32,
    pub ref_relid: i32,
    pub columns: Vec<ForeignKeyColumn>,
    /// How many columns some class says are equal, how many of them are a constant, and how many other conditions do.
    pub matched_ec: usize,
    pub const_ec: usize,
    pub matched_ri: usize,
}

/// A column of a foreign key.
#[derive(Clone, Debug, Default)]
pub struct ForeignKeyColumn {
    pub conkey: i16,
    pub confkey: i16,
    pub conpfeqop: Oid,
    /// The class that says that the two are equal, and its member of the referencing table.
    pub eclass: Option<(EcId, EmId)>,
    pub rinfos: Vec<RinfoId>,
}

/// `StatisticExtInfo`.
#[derive(Clone, Debug)]
pub struct StatisticExtInfo {
    pub stat_oid: Oid,
    pub inherit: bool,
    pub kind: u8,
    pub keys: Bitmapset,
    pub exprs: Vec<Node>,
}

/// `AggInfo`: the calls that are the same aggregate.
#[derive(Clone, Debug)]
pub struct AggInfo {
    pub aggrefs: Vec<Node>,
    pub transno: usize,
    pub shareable: bool,
    pub finalfn_oid: Oid,
}

/// `AggTransInfo`: the aggregates that share their state.
#[derive(Clone, Debug)]
pub struct AggTransInfo {
    pub args: Vec<Node>,
    pub aggfilter: Option<Node>,
    pub transfn_oid: Oid,
    pub serialfn_oid: Oid,
    pub deserialfn_oid: Oid,
    pub combinefn_oid: Oid,
    pub aggtranstype: Oid,
    pub aggtranstypmod: i32,
    pub transtype_len: i16,
    pub transtype_by_val: bool,
    pub aggtransspace: i32,
    pub init_value: Option<Datum>,
}
