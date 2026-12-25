//! Translated from utils/cache/plancache.c of the reference (see NOTICE): when what was worked out from a statement is
//! still good, and whether to plan it for any value of its parameters or for the ones it has (034 FR-009).
//!
//! Who keeps a statement keeps with it a [`Stamp`], for its queries, and a [`Choice`], for its plans.

pub mod locks;
#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::rc::Rc;

use teseladb_rel_catalog::namespace::{PathMatcher, path_matcher};
use teseladb_rel_core::plans::PlanResets;
use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_nodes::{
    CURSOR_OPT_CUSTOM_PLAN, CURSOR_OPT_GENERIC_PLAN, CmdType, Node, PlannedStmt,
};

/// How many times a statement is planned for its values before a plan for any value is tried.
const CUSTOM_PLANS: u64 = 5;
/// What planning costs for each relation, in operators run.
const PLANNING_OPERATORS: f64 = 1000.0;

/// What the queries and the plans of a statement were worked out with: the version of the schema, the schemas its names
/// were looked for in and the role, which matters when the rows a role sees are not those of another.
#[derive(Clone, Debug)]
pub struct Stamp {
    version: u64,
    resets: u64,
    path: PathMatcher,
    /// The settings and the role the path was last found the same with, to look at it again only when they change.
    path_of: Cell<(u64, Oid)>,
    role: Oid,
    row_security: bool,
}

fn row_security(s: &Session) -> bool {
    s.guc.on("row_security", true)
}

impl Stamp {
    /// The one of now. It has to be taken before the catalogs are read for what it is kept with.
    pub fn now(s: &mut Session) -> SqlResult<Stamp> {
        let version = s.catalog().version(s);
        Ok(Stamp {
            version,
            resets: s.slot::<PlanResets>().0,
            path: path_matcher(s)?,
            path_of: Cell::new((s.guc.version(), s.user)),
            role: s.user,
            row_security: row_security(s),
        })
    }

    /// Whether what was made with it is still good. `by_role` says whether the rewriting looked at the policies of the
    /// rows, or the planner at the role.
    pub fn is_current(&self, s: &mut Session, by_role: bool) -> SqlResult<bool> {
        if self.version != s.catalog().version(s) {
            return Ok(false);
        }
        if by_role && (self.role != s.user || self.row_security != row_security(s)) {
            return Ok(false);
        }
        self.has_same_names(s)
    }

    /// The same for what uses nothing that can change in the catalogs: whether names are still looked for in the same
    /// schemas and nobody asked for new plans.
    pub fn has_same_names(&self, s: &mut Session) -> SqlResult<bool> {
        if self.resets != s.slot::<PlanResets>().0 {
            return Ok(false);
        }
        let now = (s.guc.version(), s.user);
        if self.path_of.get() != now {
            if !self.path.matches(s)? {
                return Ok(false);
            }
            self.path_of.set(now);
        }
        Ok(true)
    }

    /// The role it was made for.
    pub fn role(&self) -> Oid {
        self.role
    }
}

/// How many plans of each kind a statement has used, and what they cost. It goes on when the plans are made again: what it
/// knows of their costs is still worth it.
#[derive(Clone, Debug)]
pub struct Choice {
    /// `CURSOR_OPT_*`.
    options: i32,
    /// Below zero before there is a plan for any value.
    generic_cost: Cell<f64>,
    custom_cost: Cell<f64>,
    generic_plans: Cell<u64>,
    custom_plans: Cell<u64>,
}

impl Choice {
    /// The one of a statement that has not run.
    pub fn new(options: i32) -> Choice {
        Choice {
            options,
            generic_cost: Cell::new(-1.0),
            custom_cost: Cell::default(),
            generic_plans: Cell::default(),
            custom_plans: Cell::default(),
        }
    }

    /// Whether to plan for the values of the parameters (`choose_custom_plan`). A statement without parameters, or that is
    /// not planned, never needs it.
    pub fn is_custom(&self, s: &Session, has_params: bool, is_planned: bool) -> bool {
        if !has_params || !is_planned {
            return false;
        }
        match s.guc.get("plan_cache_mode") {
            Some("force_generic_plan") => return false,
            Some("force_custom_plan") => return true,
            _ => {}
        }
        if self.options & CURSOR_OPT_GENERIC_PLAN != 0 {
            return false;
        }
        if self.options & CURSOR_OPT_CUSTOM_PLAN != 0 || self.custom_plans.get() < CUSTOM_PLANS {
            return true;
        }
        self.generic_cost.get() >= self.custom_cost.get() / self.custom_plans.get() as f64
    }

    /// Notes what a new plan for any value costs. After it, [`is_custom`](Choice::is_custom) may prefer the values.
    pub fn made_generic(&self, plans: &[Rc<PlannedStmt>]) {
        self.generic_cost.set(run_cost(plans));
    }

    /// Notes that a plan for any value is used.
    pub fn used_generic(&self) {
        self.generic_plans.set(self.generic_plans.get() + 1);
    }

    /// Notes that a plan made for the values is used, with what it costs to run and to make.
    pub fn used_custom(&self, s: &Session, plans: &[Rc<PlannedStmt>]) {
        let cost = run_cost(plans) + planning_cost(s, plans);
        self.custom_cost.set(self.custom_cost.get() + cost);
        self.custom_plans.set(self.custom_plans.get() + 1);
    }

    /// How many times it used a plan for any value and one for its values.
    pub fn uses(&self) -> (u64, u64) {
        (self.generic_plans.get(), self.custom_plans.get())
    }
}

fn planned(plans: &[Rc<PlannedStmt>]) -> impl Iterator<Item = &Rc<PlannedStmt>> {
    plans.iter().filter(|p| p.command_type != CmdType::CmdUtility)
}

fn run_cost(plans: &[Rc<PlannedStmt>]) -> f64 {
    planned(plans).filter_map(|p| p.plan_tree.as_ref()?.plan()).map(|p| p.total_cost).sum()
}

/// A crude estimate by the number of relations, those of the children too.
fn planning_cost(s: &Session, plans: &[Rc<PlannedStmt>]) -> f64 {
    let operator = s.guc.real("cpu_operator_cost", 0.0025);
    planned(plans).map(|p| PLANNING_OPERATORS * operator * (p.rtable.len() + 1) as f64).sum()
}

/// Whether a plan for any value that is kept can run now: one made for a role is of that role only (`CheckCachedPlan`).
pub fn is_for_role(plans: &[Rc<PlannedStmt>], made_for: Oid, role: Oid) -> bool {
    made_for == role || !planned(plans).any(|p| p.depends_on_role)
}

/// Whether some plans are good only in the transaction that made them.
pub fn is_transient(plans: &[Rc<PlannedStmt>]) -> bool {
    planned(plans).any(|p| p.transient_plan)
}

/// Whether some plans take no lock of a table, so that nothing but the [`Stamp`] of a statement has to be looked at to run
/// them again (`CachedPlanAllowsSimpleValidityCheck`).
pub fn is_simple(plans: &[Rc<PlannedStmt>]) -> bool {
    let has_table = |p: &PlannedStmt| {
        let is_table = |n: &Node| match n {
            Node::RangeTblEntry(rte) => rte.rtekind == teseladb_rel_nodes::RTEKind::RteRelation,
            _ => false,
        };
        p.rtable.iter().any(is_table)
    };
    plans.iter().all(|p| {
        p.command_type != CmdType::CmdUtility
            && !p.depends_on_role
            && !p.transient_plan
            && !has_table(p)
    })
}
