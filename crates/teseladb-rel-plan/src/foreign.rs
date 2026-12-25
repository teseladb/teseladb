//! What a wrapper of the data of another place does while a query is planned: the part of the planner of `FdwRoutine` of
//! foreign/fdwapi.h of the reference (see NOTICE), and the calls to it of optimizer/. The part of the executor is of its
//! crate.

use std::any::Any;
use std::fmt;
use std::rc::Rc;

use teseladb_rel_catalog::foreign::{handler_of_table, table};
use teseladb_rel_catalog::forms::{Form, PgTrigger};
use teseladb_rel_core::ids::{pg_attribute, pg_class, pg_trigger};
use teseladb_rel_core::trigger::TriggerOp;
use teseladb_rel_core::{HashMap, Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_exec::has_row_triggers;
use teseladb_rel_nodes::{
    Bitmapset, CmdType, ForeignScan, JoinType, LockClauseStrength, ModifyTable, Node, RTEKind,
    RangeTblEntry, RowMarkType,
};

use crate::info::clause::{PathKey, SpecialJoinInfo};
use crate::info::path::{Path, PathKind};
use crate::info::rel::{FIRST_LOW_INVALID_ATTRIBUTE, RelKind, RelOptInfo, UpperRel};
use crate::info::target::PathTarget;
use crate::info::{PathId, Planner, RelId, Relids, RinfoId, RootId};
use crate::path::make::path;
use crate::plan::create::{EXACT, recurse};
use crate::plan::params::replace_params;
use crate::selfuncs::clamp_row_est;
use crate::util::joinrel::baserel_param_info;
use crate::util::restrict::rinfos_cost;
use crate::util::var::{contain_vars_returning_old_or_new, pull_varattnos};
use crate::util::width::set_rel_width;

/// The rows a foreign table is thought to give when its wrapper says nothing.
const DEFAULT_ROWS: f64 = 1000.0;

/// The two sides of a join and its conditions: the arguments of `GetForeignJoinPaths`.
pub struct ForeignJoin<'a> {
    /// The relation of the join.
    pub joinrel: RelId,
    /// Its left side.
    pub outer: RelId,
    /// Its right side.
    pub inner: RelId,
    /// Which kind of join it is.
    pub jointype: JoinType,
    /// The outer join it is, if any.
    pub sjinfo: &'a SpecialJoinInfo,
    /// Its conditions.
    pub restrictlist: &'a [RinfoId],
}

/// What a step above the joins has besides its relations: the `extra` of `GetForeignUpperPaths`.
#[derive(Clone, Debug)]
pub enum UpperExtra {
    /// Nothing.
    None,
    /// The conditions on the groups.
    Group(Vec<Node>),
    /// The rows wanted at the end.
    Final {
        /// Whether there is a limit.
        limit_needed: bool,
        /// The rows wanted with those left out before them; negative when it is not known.
        limit_tuples: f64,
        /// The rows wanted.
        count: i64,
        /// The rows left out before them.
        offset: i64,
    },
}

/// What the plan of a scan is made from: the arguments of `GetForeignPlan`.
pub struct ForeignPlanCall<'a> {
    /// The relation that is scanned.
    pub rel: RelId,
    /// The table; `None` when it is a join or a step above.
    pub table: Option<Oid>,
    /// The path that was chosen.
    pub path: &'a Path,
    /// What the scan gives.
    pub tlist: Vec<Node>,
    /// The conditions on its rows, in the order they are better looked at.
    pub clauses: Vec<RinfoId>,
    /// The plan of the path below, if it had one.
    pub outer: Option<Node>,
}

/// What a wrapper does while a query is planned.
pub trait ForeignPlanner {
    /// How many rows a table gives: leaves `rows`, and what it wants to keep in `fdw_private`.
    fn size(&self, p: &mut Planner<'_>, root: RootId, rel: RelId, table: Oid) -> SqlResult<()>;
    /// Offers the ways to read a table.
    fn paths(&self, p: &mut Planner<'_>, root: RootId, rel: RelId, table: Oid) -> SqlResult<()>;
    /// The node of a path of its own.
    fn plan(
        &self,
        p: &mut Planner<'_>,
        root: RootId,
        call: ForeignPlanCall<'_>,
    ) -> SqlResult<ForeignScan>;
    /// `IsForeignPathAsyncCapable`: whether the rows of a path can be asked for before they are needed.
    fn can_be_async(&self, _: &Planner<'_>, _path: &Path) -> bool {
        false
    }
    /// Offers the ways to do a join there.
    fn join_paths(&self, _: &mut Planner<'_>, _: RootId, _join: &ForeignJoin<'_>) -> SqlResult<()> {
        Ok(())
    }
    /// Offers the ways to do there a step above the joins, from its input to its output.
    fn upper_paths(
        &self,
        _: &mut Planner<'_>,
        _: RootId,
        _stage: UpperRel,
        _rels: (RelId, RelId),
        _extra: &UpperExtra,
    ) -> SqlResult<()> {
        Ok(())
    }
    /// The columns, with their names, that say which row is changed or deleted.
    fn row_identity(
        &self,
        _: &mut Planner<'_>,
        _: RootId,
        _varno: i32,
        _table: &Relation,
    ) -> SqlResult<Vec<(Node, String)>> {
        Ok(Vec::new())
    }
    /// What the plan keeps for the wrapper to change the rows one by one.
    fn modify(
        &self,
        _: &mut Planner<'_>,
        _: RootId,
        _plan: &ModifyTable,
        _target: (i32, usize),
    ) -> SqlResult<Vec<Node>> {
        Ok(Vec::new())
    }
    /// Changes the plan for the scan to make the whole change there; false when it cannot be.
    fn modify_there(
        &self,
        _: &mut Planner<'_>,
        _: RootId,
        _plan: &mut ModifyTable,
        _target: (i32, usize),
    ) -> SqlResult<bool> {
        Ok(false)
    }
    /// How a row is found again or locked.
    fn row_mark(&self, _: &RangeTblEntry, _: LockClauseStrength) -> RowMarkType {
        RowMarkType::RowMarkCopy
    }
}

/// The wrapper of a relation: `fdwroutine` and `fdw_private` of `RelOptInfo`.
#[derive(Clone)]
pub struct Wrapper {
    /// What it does.
    pub planner: Rc<dyn ForeignPlanner>,
    /// What it keeps of the relation.
    pub private: Option<Rc<dyn Any>>,
}

impl fmt::Debug for Wrapper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Wrapper")
    }
}

/// The wrappers of a session, by the name in the code of their handler.
#[derive(Clone, Default)]
pub struct ForeignPlanners(HashMap<&'static str, Rc<dyn ForeignPlanner>>);

impl ForeignPlanners {
    /// Adds a wrapper.
    pub fn add(&mut self, handler: &'static str, planner: Rc<dyn ForeignPlanner>) {
        self.0.insert(handler, planner);
    }
}

/// `GetFdwRoutineByRelId`.
pub fn planner_of(s: &mut Session, relation: Oid) -> SqlResult<Rc<dyn ForeignPlanner>> {
    let handler = handler_of_table(s, relation)?;
    s.slot::<ForeignPlanners>().0.get(handler.as_str()).cloned().ok_or_else(|| {
        let what = "did not return an FdwRoutine struct";
        SqlError::internal(format!("foreign-data wrapper handler function {handler} {what}"))
    })
}

/// What `get_relation_info` leaves of a foreign table.
pub(crate) fn fill(s: &mut Session, relation: Oid, rel: &mut RelOptInfo) -> SqlResult<()> {
    rel.serverid = table(s, relation)?.server;
    rel.wrapper = Some(Wrapper { planner: planner_of(s, relation)?, private: None });
    Ok(())
}

fn need(p: &Planner<'_>, rel: RelId) -> SqlResult<Rc<dyn ForeignPlanner>> {
    let wrapper = p.st[rel].wrapper.as_ref();
    wrapper
        .map(|w| w.planner.clone())
        .ok_or_else(|| SqlError::internal("a relation without a foreign-data wrapper"))
}

/// `set_foreign_size`.
pub(crate) fn set_size(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let table = p.st[root].rte(p.st[rel].relid)?.relid;
    p.st[rel].rows = DEFAULT_ROWS;
    let conditions = p.st[rel].baserestrictinfo.clone();
    p.st[rel].baserestrictcost = rinfos_cost(p, root, &conditions)?;
    set_rel_width(p, root, rel)?;
    need(p, rel)?.size(p, root, rel, table)?;
    let r = &mut p.st[rel];
    r.rows = clamp_row_est(r.rows);
    r.tuples = r.tuples.max(r.rows);
    Ok(())
}

/// `set_foreign_pathlist`.
pub(crate) fn set_paths(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let table = p.st[root].rte(p.st[rel].relid)?.relid;
    need(p, rel)?.paths(p, root, rel, table)
}

/// `set_foreign_rel_properties`: a join of two relations of the same server and read by the same role can be done there.
pub(crate) fn set_join(p: &mut Planner<'_>, joinrel: RelId, (outer, inner): (RelId, RelId)) {
    let (o, i) = (&p.st[outer], &p.st[inner]);
    if !o.serverid.is_valid() || o.serverid != i.serverid {
        return;
    }
    let current = p.s.user;
    let (userid, useridiscurrent) = if o.userid == i.userid {
        (o.userid, o.useridiscurrent || i.useridiscurrent)
    } else if !i.userid.is_valid() && o.userid == current {
        (o.userid, true)
    } else if !o.userid.is_valid() && i.userid == current {
        (i.userid, true)
    } else {
        return;
    };
    let wrapper = o.wrapper.as_ref().map(|w| Wrapper { private: None, ..w.clone() });
    let serverid = o.serverid;
    let r = &mut p.st[joinrel];
    (r.serverid, r.userid, r.useridiscurrent, r.wrapper) =
        (serverid, userid, useridiscurrent, wrapper);
}

/// Offers what the wrapper of a join has.
pub(crate) fn join_paths(
    p: &mut Planner<'_>,
    root: RootId,
    join: &ForeignJoin<'_>,
) -> SqlResult<()> {
    if p.st[join.joinrel].wrapper.is_none() {
        return Ok(());
    }
    need(p, join.joinrel)?.join_paths(p, root, join)
}

/// Gives a step above the joins the wrapper of its input, and offers what it has.
pub(crate) fn upper_paths(
    p: &mut Planner<'_>,
    root: RootId,
    stage: UpperRel,
    (input, output): (RelId, RelId),
    extra: &UpperExtra,
) -> SqlResult<()> {
    let from = &p.st[input];
    let Some(wrapper) = &from.wrapper else { return Ok(()) };
    let wrapper = Wrapper { private: None, ..wrapper.clone() };
    let of = (from.serverid, from.userid, from.useridiscurrent, Some(wrapper));
    let r = &mut p.st[output];
    (r.serverid, r.userid, r.useridiscurrent, r.wrapper) = of;
    need(p, output)?.upper_paths(p, root, stage, (input, output), extra)
}

/// What a wrapper says of a path besides its relation.
#[derive(Clone, Debug, Default)]
pub struct ForeignCosts {
    /// The rows it gives.
    pub rows: f64,
    /// How many of its nodes are of kinds that are not wanted.
    pub disabled_nodes: i32,
    /// The cost until the first row.
    pub startup_cost: f64,
    /// The cost of all.
    pub total_cost: f64,
    /// The order of its rows.
    pub pathkeys: Vec<PathKey>,
}

/// What the wrapper keeps in a path.
#[derive(Clone, Debug, Default)]
pub struct ForeignPath {
    /// A path that does the same here.
    pub outer: Option<PathId>,
    /// The conditions of a join that is done there.
    pub restrictinfo: Vec<RinfoId>,
    /// What only the wrapper reads.
    pub private: Vec<Node>,
}

/// `create_foreignscan_path`, `create_foreign_join_path` and `create_foreign_upper_path`. Without a target it gives the one
/// of the relation.
pub fn foreign_path(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    target: Option<Rc<PathTarget>>,
    costs: ForeignCosts,
    required_outer: &Relids,
    kept: ForeignPath,
) -> SqlResult<Path> {
    let target = target.unwrap_or_else(|| p.st[rel].reltarget.clone());
    let mut made = path(p, rel, target, PathKind::Foreign(kept));
    if p.st[rel].is_simple() {
        made.param_info = baserel_param_info(p, root, rel, required_outer)?;
    } else if !required_outer.is_empty() || !p.st[rel].lateral_relids.is_empty() {
        return Err(SqlError::internal("parameterized foreign joins are not supported yet"));
    }
    made.rows = costs.rows;
    made.disabled_nodes = costs.disabled_nodes;
    made.startup_cost = costs.startup_cost;
    made.total_cost = costs.total_cost;
    made.pathkeys = costs.pathkeys;
    Ok(made)
}

/// Whether the wrapper of a path of its own can ask for its rows before they are needed.
pub(crate) fn can_be_async(p: &Planner<'_>, path: &Path) -> bool {
    let wrapper = p.st[path.parent].wrapper.as_ref();
    wrapper.is_some_and(|wrapper| wrapper.planner.can_be_async(p, path))
}

/// `create_foreignscan_plan`. The conditions are already in their order.
pub(crate) fn scan_plan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    kept: &ForeignPath,
    tlist: Vec<Node>,
    clauses: Vec<RinfoId>,
) -> SqlResult<Node> {
    let rel = path.parent;
    let outer = kept.outer.map(|outer| recurse(p, root, outer, EXACT)).transpose()?;
    let relid = p.st[rel].relid;
    let table = if relid > 0 { Some(p.st[root].rte(relid)?.relid) } else { None };
    let call = ForeignPlanCall { rel, table, path, tlist, clauses, outer };
    let mut scan = need(p, rel)?.plan(p, root, call)?;
    let plan = &mut scan.scan.plan;
    plan.disabled_nodes = path.disabled_nodes;
    plan.startup_cost = path.startup_cost;
    plan.total_cost = path.total_cost;
    plan.plan_rows = path.rows;
    plan.plan_width = path.target.width;
    plan.parallel_aware = path.parallel_aware;
    plan.parallel_safe = path.parallel_safe;
    let r = &p.st[rel];
    scan.check_as_user = r.userid;
    scan.fs_server = r.serverid;
    let all = if r.kind == RelKind::Upper { &p.st[root].all_query_rels } else { &r.relids };
    scan.fs_relids = all.clone();
    scan.fs_base_relids = all.difference(&p.st[root].outer_join_rels);
    if r.useridiscurrent {
        p.st.glob.depends_on_role = true;
    }
    if path.param_info.is_some() {
        for list in [&mut scan.scan.plan.qual, &mut scan.fdw_exprs, &mut scan.fdw_recheck_quals] {
            replace_params(p, root, list)?;
        }
    }
    scan.fs_system_col = relid > 0 && reads_system_columns(p, rel, relid)?;
    Ok(scan.into())
}

fn reads_system_columns(p: &Planner<'_>, rel: RelId, relid: i32) -> SqlResult<bool> {
    let r = &p.st[rel];
    let mut used = Bitmapset::new();
    for expr in &r.reltarget.exprs {
        pull_varattnos(expr, relid, &mut used)?;
    }
    for rinfo in &r.baserestrictinfo {
        pull_varattnos(&p.st[*rinfo].clause, relid, &mut used)?;
    }
    // The row whole is not one of them.
    let whole = usize::from(FIRST_LOW_INVALID_ATTRIBUTE.unsigned_abs());
    Ok(used.iter().any(|column| column < whole))
}

/// `select_rowmark_type` for a foreign table.
pub(crate) fn row_mark(
    s: &mut Session,
    rte: &RangeTblEntry,
    strength: LockClauseStrength,
) -> SqlResult<RowMarkType> {
    Ok(planner_of(s, rte.relid)?.row_mark(rte, strength))
}

/// What a foreign table adds to the plan of an `UPDATE` or a `DELETE` in `add_row_identity_columns`, and whether it needs the
/// old row whole.
pub(crate) fn row_identity(
    p: &mut Planner<'_>,
    root: RootId,
    varno: i32,
    table: &Rc<Relation>,
) -> SqlResult<(Vec<(Node, String)>, bool)> {
    let columns = planner_of(p.s, table.oid)?.row_identity(p, root, varno, table)?;
    let whole = p.st[root].parse.command_type == CmdType::CmdUpdate
        || has_row_triggers(p.s, table, TriggerOp::Delete)?;
    Ok((columns, whole))
}

/// The end of `make_modifytable`: what each foreign table a statement writes to keeps in the plan.
pub(crate) fn plan_modify(
    p: &mut Planner<'_>,
    root: RootId,
    node: &mut ModifyTable,
    targets: &[i32],
) -> SqlResult<()> {
    for (at, rti) in targets.iter().copied().enumerate() {
        let rte = p.st[root].rte(rti)?;
        let is_foreign =
            rte.rtekind == RTEKind::RteRelation && rte.relkind == pg_class::RELKIND_FOREIGN_TABLE;
        if !is_foreign {
            continue;
        }
        let table = p.s.relation(rte.relid)?;
        if node.operation == CmdType::CmdMerge {
            let message = format!("cannot execute MERGE on relation \"{}\"", table.name);
            return Err(SqlError::unsupported(message)
                .detail("This operation is not supported for foreign tables."));
        }
        let planner = planner_of(p.s, table.oid)?;
        if can_change_there(p, root, node, &table)?
            && planner.modify_there(p, root, node, (rti, at))?
        {
            node.fdw_direct_modify_plans.insert(at);
            continue;
        }
        let kept = planner.modify(p, root, node, (rti, at))?;
        if let Some(place) = node.fdw_priv_lists.get_mut(at) {
            *place = Node::List(kept);
        }
    }
    Ok(())
}

/// Whether nothing has to be done here for each row that is changed.
fn can_change_there(
    p: &mut Planner<'_>,
    root: RootId,
    node: &ModifyTable,
    table: &Rc<Relation>,
) -> SqlResult<bool> {
    let op = match node.operation {
        CmdType::CmdInsert => TriggerOp::Insert,
        CmdType::CmdUpdate => TriggerOp::Update,
        _ => TriggerOp::Delete,
    };
    let stored = pg_attribute::ATTRIBUTE_GENERATED_STORED;
    if !node.with_check_option_lists.is_empty()
        || table.desc.attributes.iter().any(|c| c.generated == stored)
        || has_row_triggers(p.s, table, op)?
    {
        return Ok(false);
    }
    let returning = Node::List(p.st[root].parse.returning_list.clone());
    if contain_vars_returning_old_or_new(&returning)? {
        return Ok(false);
    }
    let named = p.st[root].rte(node.nominal_relation as i32)?;
    let named = p.s.relation(named.relid)?;
    Ok(!has_transition_tables(p.s, &named, op)?)
}

/// `has_transition_tables`: whether a trigger of the table a statement names reads the rows that change.
pub(crate) fn has_transition_tables(
    s: &mut Session,
    table: &Relation,
    op: TriggerOp,
) -> SqlResult<bool> {
    // A foreign table cannot have them.
    if table.kind == pg_class::RELKIND_FOREIGN_TABLE || !table.row.bool(pg_class::RELHASTRIGGERS)? {
        return Ok(false);
    }
    let filter = [(pg_trigger::TGRELID, table.oid.into())];
    for row in s.catalog().known(s, PgTrigger::CATALOG, &filter)?.iter() {
        let trigger = PgTrigger::of(row)?;
        let (event, reads) = match op {
            TriggerOp::Insert => (pg_trigger::TRIGGER_TYPE_INSERT, trigger.tgnewtable.is_some()),
            TriggerOp::Delete => (pg_trigger::TRIGGER_TYPE_DELETE, trigger.tgoldtable.is_some()),
            TriggerOp::Update => {
                let reads = trigger.tgoldtable.is_some() || trigger.tgnewtable.is_some();
                (pg_trigger::TRIGGER_TYPE_UPDATE, reads)
            }
            TriggerOp::Truncate => return Ok(false),
        };
        if reads && i32::from(trigger.tgtype) & event != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}
