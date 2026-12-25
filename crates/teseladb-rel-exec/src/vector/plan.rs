//! Which parts of a plan can work on columns, and how.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_aggregate;
use teseladb_rel_core::relation::Storage;
use teseladb_rel_core::{CacheId, Oid, Session, SqlResult};
use teseladb_rel_nodes::{
    Agg, AggSplit, AggStrategy, Aggref, Flow, HashJoin, INNER_VAR, JoinType, Node, OUTER_VAR, Plan,
    Sort, Var, Visitor,
};

use super::allowed::{ALLOWED, Kernel, Order, Reduce, TRANSITIONS, find, internal_name};
use super::expr::{Expr, compile, compile_all, storage_of};
use crate::hash::Estimate;
use crate::lookup::operator_function;
use crate::typing::{need, target};
use crate::volatile::is_volatile;

/// The first identifier that is not of the initial catalogs.
const FIRST_NORMAL: u32 = 16384;

/// What a node does with the columns it has: the conditions, one after another, and the columns it gives.
#[derive(Clone, Debug)]
pub(super) struct Shape {
    /// The number of the node in the plan.
    pub id: i32,
    pub qual: Vec<Expr>,
    pub list: Vec<Expr>,
}

impl Shape {
    fn fails(&self) -> bool {
        self.qual.iter().chain(&self.list).any(Expr::fails)
    }
}

/// A side of a join: its rows, with the keys that are not columns of them at the end.
#[derive(Clone, Debug)]
pub(super) struct Side {
    pub part: Part,
    pub more: Vec<Expr>,
    /// The places of the keys.
    pub keys: Vec<usize>,
}

#[derive(Clone, Debug)]
pub(super) struct Joined {
    pub shape: Shape,
    /// The number of the node of the table.
    pub hash: i32,
    pub estimate: Estimate,
    pub kind: JoinType,
    pub left: Side,
    pub right: Side,
    pub filter: Option<Expr>,
}

/// A node that works on columns, or one that gives them its rows.
#[derive(Clone, Debug)]
pub(super) enum Part {
    /// Some columns of a table of the statement.
    Table {
        shape: Shape,
        table: u32,
        aware: bool,
        columns: Vec<i16>,
        storages: Vec<Storage>,
    },
    /// A node that works by rows.
    Rows(Box<Node>, Vec<Storage>),
    /// The rows of some parts, one after another.
    Append {
        shape: Shape,
        parts: Vec<Part>,
    },
    Join(Box<Joined>),
}

impl Part {
    /// How the values of its columns are held.
    pub fn storages(&self) -> Vec<Storage> {
        let of = |shape: &Shape| shape.list.iter().map(Expr::storage).collect();
        match self {
            Part::Rows(_, storages) => storages.clone(),
            Part::Table { shape, .. } | Part::Append { shape, .. } => of(shape),
            Part::Join(join) => of(&join.shape),
        }
    }

    /// Whether it gives its rows in the same order as the nodes by rows.
    fn is_ordered(&self) -> bool {
        match self {
            Part::Table { .. } | Part::Rows(..) => true,
            Part::Append { parts, .. } => parts.iter().all(Part::is_ordered),
            Part::Join(_) => false,
        }
    }

    fn fails(&self) -> bool {
        match self {
            Part::Rows(..) => false,
            Part::Table { shape, .. } => shape.fails(),
            Part::Append { shape, parts } => shape.fails() || parts.iter().any(Part::fails),
            Part::Join(join) => {
                let side = |s: &Side| s.part.fails() || s.more.iter().any(Expr::fails);
                join.shape.fails()
                    || side(&join.left)
                    || side(&join.right)
                    || join.filter.as_ref().is_some_and(Expr::fails)
            }
        }
    }
}

/// A column rows are put in order by.
#[derive(Clone, Debug)]
pub(super) struct OrderedBy {
    pub expr: Expr,
    pub descending: bool,
    pub nulls_first: bool,
}

/// The state of some aggregates.
#[derive(Clone, Debug)]
pub(super) struct Reduced {
    pub reduce: Reduce,
    pub arg: Option<Expr>,
    pub filter: Option<Expr>,
    pub aggregate: Aggref,
}

/// What is done with the rows of the part, where its result goes back to rows.
#[derive(Clone, Debug)]
pub(super) enum Top {
    Rows,
    Sorted {
        id: i32,
        keys: Vec<OrderedBy>,
        list: Vec<Expr>,
    },
    /// The columns of each group and the states of its aggregates; the rest is done by rows.
    Groups {
        agg: Rc<Agg>,
        keys: Vec<Expr>,
        states: Vec<Reduced>,
    },
}

/// A part of a plan that works on columns.
#[derive(Clone, Debug)]
pub(super) struct Section {
    pub top: Top,
    pub part: Part,
    /// Whether its rows are the ones the nodes give by rows, in the same order.
    pub ordered: bool,
}

/// The section a plan makes; `None` when it has to work by rows.
pub(super) fn section(s: &mut Session, node: &Node) -> SqlResult<Option<Section>> {
    let Some(plan) = node.plan().filter(|p| p.init_plan.is_empty()) else { return Ok(None) };
    let (top, part) = match node {
        Node::Agg(n) => {
            let Some(part) = child(s, plan)? else { return Ok(None) };
            let Some(top) = groups(s, n, &part)? else { return Ok(None) };
            (top, part)
        }
        Node::Sort(n) => {
            let Some(part) = child(s, plan)? else { return Ok(None) };
            let Some(top) = sorted(s, n, &part)? else { return Ok(None) };
            (top, part)
        }
        _ => match part(s, node)? {
            Some(part) if !matches!(part, Part::Rows(..)) => (Top::Rows, part),
            _ => return Ok(None),
        },
    };
    let ordered = matches!(top, Top::Rows) && part.is_ordered();
    // Rows that were given already cannot be found again among others in another order.
    if matches!(top, Top::Rows) && !ordered && part.fails() {
        return Ok(None);
    }
    Ok(Some(Section { top, part, ordered }))
}

fn child(s: &mut Session, plan: &Plan) -> SqlResult<Option<Part>> {
    part(s, need(plan.lefttree.as_ref())?)
}

/// A node as a part: by columns when it can, by rows when it is a scan that can run again, or `None`.
fn part(s: &mut Session, node: &Node) -> SqlResult<Option<Part>> {
    s.check_stack()?;
    let Some(plan) = node.plan().filter(|p| p.init_plan.is_empty()) else { return Ok(None) };
    let by_columns = match node {
        Node::SeqScan(n) => table(s, plan, n.scan.scanrelid)?,
        Node::Append(n) if n.part_prune_index < 0 && !plan.parallel_aware => {
            let mut parts = Vec::with_capacity(n.appendplans.len());
            for node in &n.appendplans {
                match part(s, node)? {
                    Some(part) => parts.push(part),
                    None => return Ok(None),
                }
            }
            let Some(storages) = parts.first().map(Part::storages) else { return Ok(None) };
            if parts.iter().any(|p| p.storages() != storages) {
                return Ok(None);
            }
            shape(s, plan, &storages, None)?.map(|shape| Part::Append { shape, parts })
        }
        Node::HashJoin(n) => join(s, n)?.map(|join| Part::Join(Box::new(join))),
        _ => None,
    };
    if by_columns.is_some() {
        return Ok(by_columns);
    }
    // Reading one of these again does nothing else.
    let again = matches!(
        node,
        Node::SeqScan(_)
            | Node::IndexScan(_)
            | Node::IndexOnlyScan(_)
            | Node::BitmapHeapScan(_)
            | Node::ValuesScan(_)
    );
    if !again || is_volatile(s, node)? {
        return Ok(None);
    }
    let mut storages = Vec::with_capacity(plan.targetlist.len());
    for entry in &plan.targetlist {
        storages.push(storage_of(s, need(target(entry)?.expr.as_ref())?)?);
    }
    Ok(Some(Part::Rows(Box::new(node.clone()), storages)))
}

/// The conditions and the columns of a node over one child, or over the two of a join.
fn shape(
    s: &mut Session,
    plan: &Plan,
    outer: &[Storage],
    inner: Option<(usize, &[Storage])>,
) -> SqlResult<Option<Shape>> {
    let mut places = |_: &mut Session, var: &Var| Ok(place(var, outer, inner));
    let Some(qual) = compile_all(s, &plan.qual, &mut places)? else { return Ok(None) };
    let mut list = Vec::with_capacity(plan.targetlist.len());
    for entry in &plan.targetlist {
        match compile(s, need(target(entry)?.expr.as_ref())?, &mut places)? {
            Some(expr) => list.push(expr),
            None => return Ok(None),
        }
    }
    Ok(Some(Shape { id: plan.plan_node_id, qual, list }))
}

/// Where a column of a child is: those of the inner one start at a place.
fn place(
    var: &Var,
    outer: &[Storage],
    inner: Option<(usize, &[Storage])>,
) -> Option<(usize, Storage)> {
    let number = usize::try_from(var.varattno).ok()?.checked_sub(1)?;
    match (var.varno, inner) {
        (OUTER_VAR, _) => outer.get(number).map(|storage| (number, *storage)),
        (INNER_VAR, Some((from, inner))) => {
            inner.get(number).map(|storage| (from + number, *storage))
        }
        _ => None,
    }
}

/// A scan of a whole table. What it reads is found while its expressions are looked at.
fn table(s: &mut Session, plan: &Plan, number: u32) -> SqlResult<Option<Part>> {
    let mut columns = Vec::new();
    let mut storages = Vec::new();
    let mut places = |s: &mut Session, var: &Var| {
        if var.varno != number as i32 {
            return Ok(None);
        }
        let place = columns.iter().position(|c| *c == var.varattno);
        if let Some(place) = place {
            return Ok(Some((place, storages[place])));
        }
        let storage = storage_of(s, &Node::Var(Box::new(var.clone())))?;
        columns.push(var.varattno);
        storages.push(storage);
        Ok(Some((columns.len() - 1, storage)))
    };
    let Some(qual) = compile_all(s, &plan.qual, &mut places)? else { return Ok(None) };
    let mut list = Vec::with_capacity(plan.targetlist.len());
    for entry in &plan.targetlist {
        match compile(s, need(target(entry)?.expr.as_ref())?, &mut places)? {
            Some(expr) => list.push(expr),
            None => return Ok(None),
        }
    }
    let shape = Shape { id: plan.plan_node_id, qual, list };
    Ok(Some(Part::Table { shape, table: number, aware: plan.parallel_aware, columns, storages }))
}

/// An integer in the widest type.
pub(super) fn widened(expr: Expr) -> Option<Expr> {
    let from = [expr.storage()];
    let widens = |a: &&super::allowed::Allowed| {
        a.kernel == Kernel::Cast && a.result == Storage::Int8 && a.args == from
    };
    match from[0] {
        Storage::Int8 => Some(expr),
        _ => ALLOWED.iter().copied().flatten().find(widens).map(|a| Expr::Call(a, vec![expr])),
    }
}

/// The keys of a clause of a join, when equal values have the same bytes.
fn keys_of(
    s: &mut Session,
    clause: &Node,
    outer: &[Storage],
    inner: &[Storage],
) -> SqlResult<Option<[Expr; 2]>> {
    let Node::OpExpr(n) = clause else { return Ok(None) };
    let [left, right] = &n.args[..] else { return Ok(None) };
    let mut places = |_: &mut Session, var: &Var| Ok(place(var, outer, None));
    let Some(left) = compile(s, left, &mut places)? else { return Ok(None) };
    let mut places = |_: &mut Session, var: &Var| Ok(place(var, &[], Some((0, inner))));
    let Some(right) = compile(s, right, &mut places)? else { return Ok(None) };
    let function = operator_function(s, n.opno)?;
    let storages = [left.storage(), right.storage()];
    let equal = find(s, function, &storages, n.inputcollid)?;
    if equal.is_none_or(|f| f.kernel != Kernel::Compare(Order::Eq)) {
        return Ok(None);
    }
    if storages[0] == storages[1] {
        return Ok(Some([left, right]));
    }
    Ok(widened(left).zip(widened(right)).map(<[Expr; 2]>::from))
}

impl Side {
    fn new(part: Part, wanted: Vec<Expr>) -> Side {
        let width = part.storages().len();
        let mut side = Side { part, more: Vec::new(), keys: Vec::with_capacity(wanted.len()) };
        for key in wanted {
            side.keys.push(match key {
                Expr::Column(place, _) => place,
                other => {
                    side.more.push(other);
                    width + side.more.len() - 1
                }
            });
        }
        side
    }
}

fn join(s: &mut Session, n: &HashJoin) -> SqlResult<Option<Joined>> {
    use JoinType::{JoinAnti, JoinFull, JoinInner, JoinLeft, JoinRight, JoinSemi};
    let kind = n.join.jointype;
    let plan = &n.join.plan;
    let known = matches!(kind, JoinInner | JoinLeft | JoinFull | JoinRight | JoinSemi | JoinAnti);
    let Some(Node::Hash(hash)) = &plan.righttree else { return Ok(None) };
    // One table for all the sessions is not made here.
    if !known || plan.parallel_aware || !hash.plan.init_plan.is_empty() || n.hashclauses.is_empty()
    {
        return Ok(None);
    }
    let Some(left) = child(s, plan)? else { return Ok(None) };
    let Some(right) = child(s, &hash.plan)? else { return Ok(None) };
    let (outer, inner) = (left.storages(), right.storages());
    let (mut left_keys, mut right_keys) = (Vec::new(), Vec::new());
    for clause in &n.hashclauses {
        let Some([a, b]) = keys_of(s, clause, &outer, &inner)? else { return Ok(None) };
        left_keys.push(a);
        right_keys.push(b);
    }
    let (left, right) = (Side::new(left, left_keys), Side::new(right, right_keys));
    let from = outer.len() + left.more.len();
    let mut places = |_: &mut Session, var: &Var| Ok(place(var, &outer, Some((from, &inner))));
    let Some(mut filter) = compile_all(s, &n.join.joinqual, &mut places)? else { return Ok(None) };
    let filter = if filter.len() > 1 { Some(Expr::And(filter)) } else { filter.pop() };
    let Some(shape) = shape(s, plan, &outer, Some((from, &inner)))? else { return Ok(None) };
    let (estimate, hash) = (Estimate::new(hash), hash.plan.plan_node_id);
    Ok(Some(Joined { shape, hash, estimate, kind, left, right, filter }))
}

fn sorted(s: &mut Session, n: &Sort, part: &Part) -> SqlResult<Option<Top>> {
    let storages = part.storages();
    let mut keys = Vec::with_capacity(n.sort_col_idx.len());
    for (i, column) in n.sort_col_idx.iter().enumerate() {
        let place = *column as usize - 1;
        let Some(storage) = storages.get(place).copied() else { return Ok(None) };
        let function = operator_function(s, n.sort_operators[i])?;
        let order = find(s, function, &[storage; 2], n.collations[i])?.map(|f| f.kernel);
        let descending = match order {
            Some(Kernel::Compare(Order::Lt) | Kernel::CompareFloats(Order::Lt)) => false,
            Some(Kernel::Compare(Order::Gt) | Kernel::CompareFloats(Order::Gt)) => true,
            _ => return Ok(None),
        };
        let expr = Expr::Column(place, storage);
        keys.push(OrderedBy { expr, descending, nulls_first: n.nulls_first[i] });
    }
    let Some(shape) = shape(s, &n.plan, &storages, None)? else { return Ok(None) };
    Ok(Some(Top::Sorted { id: shape.id, keys, list: shape.list }))
}

/// The aggregates of some expressions, and whether these read a column that is not one of the group.
struct Found<'a> {
    aggregates: Vec<Aggref>,
    columns: &'a [i16],
    others: bool,
}

impl Visitor for Found<'_> {
    fn node(&mut self, node: &Node) -> Flow {
        match node {
            Node::Aggref(n) => {
                self.aggregates.push((**n).clone());
                return Flow::Continue(());
            }
            Node::Var(var) => self.others |= !self.columns.contains(&var.varattno),
            Node::GroupingFunc(_) => self.others = true,
            _ => {}
        }
        node.visit_children(self)
    }
}

fn groups(s: &mut Session, n: &Agg, part: &Part) -> SqlResult<Option<Top>> {
    let one_way = n.grouping_sets.is_empty() && n.chain.is_empty();
    let known = matches!(n.aggstrategy, AggStrategy::AggPlain | AggStrategy::AggHashed);
    if !one_way || !known || n.aggsplit != AggSplit::AggsplitSimple {
        return Ok(None);
    }
    let storages = part.storages();
    let mut keys = Vec::with_capacity(n.grp_col_idx.len());
    for (i, column) in n.grp_col_idx.iter().enumerate() {
        let place = *column as usize - 1;
        let Some(storage) = storages.get(place).copied() else { return Ok(None) };
        let function = operator_function(s, n.grp_operators[i])?;
        let equal = find(s, function, &[storage; 2], n.grp_collations[i])?;
        // Two floats that are equal can have different bytes, and the group shows those of the first one.
        if equal.is_none_or(|f| f.kernel != Kernel::Compare(Order::Eq)) {
            return Ok(None);
        }
        keys.push(Expr::Column(place, storage));
    }
    let mut found = Found { aggregates: Vec::new(), columns: &n.grp_col_idx, others: false };
    for node in n.plan.targetlist.iter().chain(&n.plan.qual) {
        let _ = found.node(node);
    }
    if found.others {
        return Ok(None);
    }
    let count = found.aggregates.iter().map(|a| a.aggtransno + 1).max().unwrap_or(0);
    let mut states: Vec<Option<Reduced>> = vec![None; count.max(0) as usize];
    for aggregate in found.aggregates {
        let place = aggregate.aggtransno as usize;
        if states[place].is_none() {
            states[place] = reduced(s, aggregate, &storages)?;
            if states[place].is_none() {
                return Ok(None);
            }
        }
    }
    let Some(states) = states.into_iter().collect() else { return Ok(None) };
    Ok(Some(Top::Groups { agg: Rc::new(n.clone()), keys, states }))
}

fn reduced(s: &mut Session, n: Aggref, storages: &[Storage]) -> SqlResult<Option<Reduced>> {
    let plain = n.aggkind == pg_aggregate::AGGKIND_NORMAL
        && n.aggdistinct.is_empty()
        && n.aggorder.is_empty()
        && !n.aggvariadic
        && n.args.len() <= 1
        && n.aggfnoid.0 < FIRST_NORMAL;
    if !plain {
        return Ok(None);
    }
    let row = s.need(CacheId::Aggfnoid, &[n.aggfnoid.into()])?;
    let function: Oid = row.oid(pg_aggregate::AGGTRANSFN)?;
    let Some(name) = internal_name(s, function)? else { return Ok(None) };
    let Some(of) = TRANSITIONS.iter().find(|t| *t.name == *name) else { return Ok(None) };
    let mut places = |_: &mut Session, var: &Var| Ok(place(var, storages, None));
    let arg = match n.args.first() {
        None => None,
        Some(arg) => match compile(s, need(target(arg)?.expr.as_ref())?, &mut places)? {
            None => return Ok(None),
            some => some,
        },
    };
    let filter = match &n.aggfilter {
        None => None,
        Some(filter) => match compile(s, filter, &mut places)? {
            None => return Ok(None),
            some => some,
        },
    };
    let fits = match of.arg {
        None => of.reduce == Reduce::Count,
        some => arg.as_ref().map(Expr::storage) == some,
    };
    Ok(fits.then_some(Reduced { reduce: of.reduce, arg, filter, aggregate: n }))
}
