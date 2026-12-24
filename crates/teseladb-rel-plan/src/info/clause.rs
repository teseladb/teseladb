//! The conditions, the classes of equal expressions and the outer joins of nodes/pathnodes.h of the reference (see NOTICE).
#![allow(missing_docs)]

use teseladb_rel_core::{HashMap, Oid};
use teseladb_rel_nodes::{CompareType, JoinType, Node, PlaceHolderVar};

use super::{EcId, EmId, JdId, Relids, RinfoId, SjId};
use crate::util::cost::QualCost;

/// The arms of an `OR` whose conditions are kept apart, as `orclause` has them.
#[derive(Clone, Debug)]
pub enum OrClause {
    Or(Vec<OrClause>),
    And(Vec<OrClause>),
    Rinfo(RinfoId),
}

/// The part of a merge that is read, once it was worked out: `MergeScanSelCache`.
#[derive(Clone, Copy, Debug)]
pub struct MergeScanSel {
    pub opfamily: Oid,
    pub collation: Oid,
    pub cmptype: CompareType,
    pub nulls_first: bool,
    pub leftstartsel: f64,
    pub leftendsel: f64,
    pub rightstartsel: f64,
    pub rightendsel: f64,
}

/// A condition and what was found of it: `RestrictInfo`. It never goes inside a `Node`.
#[derive(Clone, Debug)]
pub struct RestrictInfo {
    pub clause: Node,
    pub is_pushed_down: bool,
    pub can_join: bool,
    pub pseudoconstant: bool,
    pub has_clone: bool,
    pub is_clone: bool,
    pub leakproof: bool,
    pub has_volatile: Option<bool>,
    pub security_level: u32,
    pub num_base_rels: usize,
    pub clause_relids: Relids,
    pub required_relids: Relids,
    pub incompatible_relids: Relids,
    pub outer_relids: Relids,
    pub left_relids: Relids,
    pub right_relids: Relids,
    pub orclause: Option<OrClause>,
    pub rinfo_serial: usize,
    pub parent_ec: Option<EcId>,
    pub eval_cost: Option<QualCost>,
    /// The part of the rows it keeps as an inner join and as the join it is of.
    pub norm_selec: Option<f64>,
    pub outer_selec: Option<f64>,
    pub mergeopfamilies: Vec<Oid>,
    pub left_ec: Option<EcId>,
    pub right_ec: Option<EcId>,
    pub left_em: Option<EmId>,
    pub right_em: Option<EmId>,
    pub scansel_cache: Vec<MergeScanSel>,
    pub outer_is_left: bool,
    pub hashjoinoperator: Oid,
    pub left_bucketsize: Option<f64>,
    pub right_bucketsize: Option<f64>,
    pub left_mcvfreq: Option<f64>,
    pub right_mcvfreq: Option<f64>,
    pub left_hasheqoperator: Oid,
    pub right_hasheqoperator: Oid,
}

impl RestrictInfo {
    /// A condition of which nothing is known yet.
    pub fn of(clause: Node, orclause: Option<OrClause>) -> RestrictInfo {
        RestrictInfo {
            clause,
            is_pushed_down: false,
            can_join: false,
            pseudoconstant: false,
            has_clone: false,
            is_clone: false,
            leakproof: false,
            has_volatile: None,
            security_level: 0,
            num_base_rels: 0,
            clause_relids: Relids::new(),
            required_relids: Relids::new(),
            incompatible_relids: Relids::new(),
            outer_relids: Relids::new(),
            left_relids: Relids::new(),
            right_relids: Relids::new(),
            orclause,
            rinfo_serial: 0,
            parent_ec: None,
            eval_cost: None,
            norm_selec: None,
            outer_selec: None,
            mergeopfamilies: Vec::new(),
            left_ec: None,
            right_ec: None,
            left_em: None,
            right_em: None,
            scansel_cache: Vec::new(),
            outer_is_left: false,
            hashjoinoperator: Oid::INVALID,
            left_bucketsize: None,
            right_bucketsize: None,
            left_mcvfreq: None,
            right_mcvfreq: None,
            left_hasheqoperator: Oid::INVALID,
            right_hasheqoperator: Oid::INVALID,
        }
    }

    /// `RINFO_IS_PUSHED_DOWN`: whether it is above the join and not one of its conditions.
    pub fn is_pushed_down_in(&self, joinrelids: &Relids) -> bool {
        self.is_pushed_down || !self.required_relids.is_subset(joinrelids)
    }
}

/// Expressions equal in every row that comes out: `EquivalenceClass`.
#[derive(Clone, Debug, Default)]
pub struct EquivalenceClass {
    pub opfamilies: Vec<Oid>,
    pub collation: Oid,
    pub members: Vec<EmId>,
    /// The members of the children of an inheritance, by their relation.
    pub childmembers: HashMap<usize, Vec<EmId>>,
    pub sources: Vec<RinfoId>,
    pub derives: Vec<RinfoId>,
    pub relids: Relids,
    pub has_const: bool,
    pub has_volatile: bool,
    pub broken: bool,
    pub sortref: u32,
    pub min_security: u32,
    pub max_security: u32,
    /// The class this one is part of now.
    pub merged: Option<EcId>,
}

impl EquivalenceClass {
    /// `EC_MUST_BE_REDUNDANT`.
    pub fn must_be_redundant(&self) -> bool {
        self.has_const
    }
}

/// `EquivalenceMember`.
#[derive(Clone, Debug)]
pub struct EquivalenceMember {
    pub expr: Node,
    pub relids: Relids,
    pub is_const: bool,
    pub is_child: bool,
    pub datatype: Oid,
    pub jdomain: Option<JdId>,
    pub parent: Option<EmId>,
}

/// `JoinDomain`.
#[derive(Clone, Debug, Default)]
pub struct JoinDomain {
    pub relids: Relids,
}

/// An order by a class: `PathKey`. Two are the same when their fields are, once the classes are merged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PathKey {
    pub ec: EcId,
    pub opfamily: Oid,
    pub cmptype: CompareType,
    pub nulls_first: bool,
}

/// An outer join or a semijoin, with the order it asks for: `SpecialJoinInfo`.
#[derive(Clone, Debug, Default)]
pub struct SpecialJoinInfo {
    pub min_lefthand: Relids,
    pub min_righthand: Relids,
    pub syn_lefthand: Relids,
    pub syn_righthand: Relids,
    pub jointype: JoinType,
    pub ojrelid: i32,
    pub commute_above_l: Relids,
    pub commute_above_r: Relids,
    pub commute_below_l: Relids,
    pub commute_below_r: Relids,
    pub lhs_strict: bool,
    pub semi_can_btree: bool,
    pub semi_can_hash: bool,
    pub semi_operators: Vec<Oid>,
    pub semi_rhs_exprs: Vec<Node>,
}

/// `OuterJoinClauseInfo`.
#[derive(Clone, Copy, Debug)]
pub struct OuterJoinClause {
    pub rinfo: RinfoId,
    pub sjinfo: SjId,
}

/// Where a placeholder is worked out and where it is needed: `PlaceHolderInfo`.
#[derive(Clone, Debug, Default)]
pub struct PlaceHolderInfo {
    pub ph_var: PlaceHolderVar,
    pub ph_eval_at: Relids,
    pub ph_lateral: Relids,
    pub ph_needed: Relids,
    pub ph_width: i32,
}
