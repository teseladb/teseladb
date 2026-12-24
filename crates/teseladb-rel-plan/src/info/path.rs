//! The paths of nodes/pathnodes.h of the reference (see NOTICE).
#![allow(missing_docs)]

use std::rc::Rc;

use teseladb_rel_core::Oid;
use teseladb_rel_nodes::{
    AggSplit, AggStrategy, CmdType, JoinType, LimitOption, Node, OnConflictExpr, PlanRowMark,
    ScanDirection, SetOpCmd, SetOpStrategy, WindowClause,
};

use super::clause::PathKey;
use super::rel::IndexOptInfo;
use super::target::PathTarget;
use super::{PathId, RelId, Relids, RinfoId};
use crate::foreign::ForeignPath;
use crate::plan::min_max::MinMaxAgg;

/// `ParamPathInfo`: what a path that needs columns of others gives.
#[derive(Clone, Debug, Default)]
pub struct ParamPathInfo {
    pub req_outer: Relids,
    pub rows: f64,
    pub clauses: Vec<RinfoId>,
    /// The `rinfo_serial` of every clause, also of those of the joins inside.
    pub serials: Relids,
}

/// A path: `Path`, and in `kind` what each kind adds.
#[derive(Clone, Debug)]
pub struct Path {
    pub parent: RelId,
    pub target: Rc<PathTarget>,
    pub param_info: Option<Rc<ParamPathInfo>>,
    pub parallel_aware: bool,
    pub parallel_safe: bool,
    pub parallel_workers: i32,
    pub rows: f64,
    pub disabled_nodes: i32,
    pub startup_cost: f64,
    pub total_cost: f64,
    pub pathkeys: Vec<PathKey>,
    pub kind: PathKind,
}

/// The scans that need nothing more than their relation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlainScan {
    Seq,
    /// The ranges look at some of the conditions, and send only the rows that meet them.
    Remote,
    Sample,
    Function,
    TableFunc,
    Values,
    Cte,
    NamedTuplestore,
    WorkTable,
    /// A `FROM` with nothing in it.
    Result,
}

/// `IndexClause`: a condition and how the index answers it.
#[derive(Clone, Debug)]
pub struct IndexClause {
    pub rinfo: RinfoId,
    pub indexquals: Vec<RinfoId>,
    pub lossy: bool,
    pub indexcol: usize,
    /// Of a comparison of rows, the column of the index of each part.
    pub indexcols: Vec<usize>,
}

/// `IndexPath`.
#[derive(Clone, Debug)]
pub struct IndexPath {
    pub index: Rc<IndexOptInfo>,
    /// Whether the table is not read.
    pub only: bool,
    pub clauses: Vec<IndexClause>,
    pub orderbys: Vec<Node>,
    pub orderbycols: Vec<usize>,
    pub direction: ScanDirection,
    pub total_cost: f64,
    pub selectivity: f64,
}

/// `JoinPath`.
#[derive(Clone, Debug)]
pub struct JoinPath {
    pub jointype: JoinType,
    pub inner_unique: bool,
    pub outer: PathId,
    pub inner: PathId,
    pub restrictinfo: Vec<RinfoId>,
}

/// `GroupingSetData`: the columns of a set, by the numbers of their clauses, and how many groups they make.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SetGroups {
    pub set: Vec<i32>,
    pub groups: f64,
}

/// `grouping_sets_data`.
#[derive(Clone, Debug, Default)]
pub struct GroupingSets {
    /// Each chain of sets that goes in one order of the rows.
    pub rollups: Vec<RollupData>,
    /// The sets that no order serves, and how many groups all of them make.
    pub unsortable: Vec<SetGroups>,
    pub hash_groups: f64,
    pub any_hashable: bool,
}

/// `RollupData`.
#[derive(Clone, Debug, Default)]
pub struct RollupData {
    pub group_clause: Vec<Node>,
    pub gsets: Vec<Vec<i32>>,
    pub gsets_data: Vec<SetGroups>,
    pub num_groups: f64,
    pub hashable: bool,
    pub is_hashed: bool,
}

/// `ModifyTablePath`.
#[derive(Clone, Debug)]
pub struct ModifyTablePath {
    pub subpath: PathId,
    pub operation: CmdType,
    pub can_set_tag: bool,
    pub nominal_relation: i32,
    pub root_relation: i32,
    pub result_relations: Vec<i32>,
    pub update_colnos_lists: Vec<Vec<i32>>,
    pub with_check_option_lists: Vec<Vec<Node>>,
    pub returning_lists: Vec<Vec<Node>>,
    pub row_marks: Vec<PlanRowMark>,
    pub onconflict: Option<Box<OnConflictExpr>>,
    pub epq_param: i32,
    pub merge_action_lists: Vec<Vec<Node>>,
    pub merge_join_conditions: Vec<Option<Node>>,
}

/// What each kind of path adds.
#[derive(Clone, Debug)]
pub enum PathKind {
    Scan(PlainScan),
    Index(Box<IndexPath>),
    BitmapHeap {
        qual: PathId,
    },
    BitmapAnd {
        quals: Vec<PathId>,
        selectivity: f64,
    },
    BitmapOr {
        quals: Vec<PathId>,
        selectivity: f64,
    },
    Tid {
        quals: Vec<RinfoId>,
    },
    TidRange {
        quals: Vec<RinfoId>,
    },
    SubqueryScan {
        subpath: PathId,
    },
    Foreign(ForeignPath),
    Append {
        subpaths: Vec<PathId>,
        first_partial: usize,
        limit_tuples: f64,
        /// The relations of the ones whose parts were taken into it.
        sets: Vec<Relids>,
    },
    MergeAppend {
        subpaths: Vec<PathId>,
        limit_tuples: f64,
        sets: Vec<Relids>,
    },
    GroupResult {
        quals: Vec<Node>,
    },
    Material {
        subpath: PathId,
    },
    Memoize {
        subpath: PathId,
        hash_operators: Vec<Oid>,
        param_exprs: Vec<Node>,
        singlerow: bool,
        binary_mode: bool,
        est_entries: u32,
        est_calls: f64,
        est_unique_keys: f64,
        est_hit_ratio: f64,
    },
    Gather {
        subpath: PathId,
        single_copy: bool,
        workers: i32,
    },
    GatherMerge {
        subpath: PathId,
        workers: i32,
    },
    Nest(JoinPath),
    Merge {
        join: JoinPath,
        clauses: Vec<RinfoId>,
        outersortkeys: Vec<PathKey>,
        innersortkeys: Vec<PathKey>,
        outer_presorted_keys: usize,
        skip_mark_restore: bool,
        materialize_inner: bool,
    },
    Hash {
        join: JoinPath,
        clauses: Vec<RinfoId>,
        num_batches: i32,
        inner_rows_total: f64,
    },
    /// `dummy` when the path below can give the target itself and there is no node.
    Projection {
        subpath: PathId,
        dummy: bool,
    },
    ProjectSet {
        subpath: PathId,
    },
    Sort {
        subpath: PathId,
    },
    IncrementalSort {
        subpath: PathId,
        presorted: usize,
    },
    Group {
        subpath: PathId,
        clause: Vec<Node>,
        qual: Vec<Node>,
    },
    Unique {
        subpath: PathId,
        numkeys: usize,
    },
    Agg {
        subpath: PathId,
        strategy: AggStrategy,
        split: AggSplit,
        num_groups: f64,
        transition_space: u64,
        clause: Vec<Node>,
        qual: Vec<Node>,
    },
    /// The first phase of the groups of a table, which its ranges do. The path below says how it is done.
    RemoteGroups {
        subpath: PathId,
        table: RelId,
    },
    GroupingSets {
        subpath: PathId,
        strategy: AggStrategy,
        rollups: Vec<RollupData>,
        qual: Vec<Node>,
        transition_space: u64,
    },
    MinMaxAgg {
        quals: Vec<Node>,
        aggs: Vec<MinMaxAgg>,
    },
    WindowAgg {
        subpath: PathId,
        winclause: Box<WindowClause>,
        qual: Vec<Node>,
        run_condition: Vec<Node>,
        topwindow: bool,
    },
    SetOp {
        left: PathId,
        right: PathId,
        cmd: SetOpCmd,
        strategy: SetOpStrategy,
        group_list: Vec<Node>,
        num_groups: f64,
    },
    RecursiveUnion {
        left: PathId,
        right: PathId,
        distinct_list: Vec<Node>,
        wt_param: i32,
        num_groups: f64,
    },
    LockRows {
        subpath: PathId,
        row_marks: Vec<PlanRowMark>,
        epq_param: i32,
    },
    ModifyTable(Box<ModifyTablePath>),
    Limit {
        subpath: PathId,
        offset: Option<Node>,
        count: Option<Node>,
        option: LimitOption,
    },
}

impl Path {
    /// `PATH_REQ_OUTER`: the relations whose columns it needs.
    pub fn req_outer(&self) -> Relids {
        self.param_info.as_ref().map(|p| p.req_outer.clone()).unwrap_or_default()
    }

    /// Whether it needs columns of other relations.
    pub fn is_parameterized(&self) -> bool {
        self.param_info.as_ref().is_some_and(|p| !p.req_outer.is_empty())
    }

    /// `IS_DUMMY_APPEND`: it gives nothing.
    pub fn is_dummy_append(&self) -> bool {
        matches!(&self.kind, PathKind::Append { subpaths, .. } if subpaths.is_empty())
    }
}
