//! Translated from `split_pathtarget_at_srfs` and its like of optimizer/util/tlist.c, `adjust_paths_for_srfs` of
//! optimizer/plan/planner.c and `create_set_projection_path` of optimizer/util/pathnode.c of the reference (see NOTICE): the
//! functions of a target list that give rows, each level of them in its own node.

use std::rc::Rc;

use teseladb_rel_core::SqlResult;
use teseladb_rel_nodes::Node;

use crate::distributed::gather::{apply_projection, projection};
use crate::info::path::{Path, PathKind};
use crate::info::target::PathTarget;
use crate::info::{PathId, Planner, RelId, Relids, RootId};
use crate::path::cost::cpu_tuple_cost;
use crate::path::functions::set_rows;
use crate::path::make::over;
use crate::util::manip::remove_nulling_relids;
use crate::util::walk::{Walk, walk, walk_children};
use crate::util::width::set_target_cost_width;

/// The expressions of a node, and whether some of them give rows.
#[derive(Clone, Debug)]
pub struct Step {
    /// What it gives.
    pub target: Rc<PathTarget>,
    /// Whether it needs a `ProjectSet`.
    pub gives_rows: bool,
}

/// An expression with the reference of its column: `split_pathtarget_item`.
#[derive(Clone, Debug)]
struct Item {
    expr: Node,
    sortgroupref: u32,
}

/// What there is at a depth: the functions, and the columns and the functions below that they read.
#[derive(Default)]
struct Depth {
    functions: Vec<Item>,
    vars: Vec<Item>,
    below: Vec<Item>,
}

/// `split_pathtarget_context`.
struct Split<'a> {
    /// What the node below gives.
    input: &'a [Node],
    /// The relation of the groups, when what it adds to the columns is not in the input yet.
    group: Option<Relids>,
    depths: Vec<Depth>,
    vars: Vec<Item>,
    functions: Vec<Item>,
    depth: usize,
    sortgroupref: u32,
}

/// `IS_SRF_CALL`.
fn gives_rows(node: &Node) -> bool {
    match node {
        Node::FuncExpr(e) => e.funcretset,
        Node::OpExpr(e) => e.opretset,
        _ => false,
    }
}

impl Walk for Split<'_> {
    fn node(&mut self, node: &Node) -> SqlResult<bool> {
        let sortgroupref = std::mem::take(&mut self.sortgroupref);
        let known = match &self.group {
            Some(group) => {
                let mut plain = node.clone();
                remove_nulling_relids(&mut plain, group, &Relids::new())?;
                self.input.contains(&plain)
            }
            None => self.input.contains(node),
        };
        let is_column = matches!(
            node,
            Node::Var(_)
                | Node::PlaceHolderVar(_)
                | Node::Aggref(_)
                | Node::GroupingFunc(_)
                | Node::WindowFunc(_)
        );
        if known || is_column {
            self.sortgroupref = sortgroupref;
            self.vars.push(Item { expr: node.clone(), sortgroupref });
            return Ok(false);
        }
        if !gives_rows(node) {
            return walk_children(node, self);
        }
        let vars = std::mem::take(&mut self.vars);
        let functions = std::mem::take(&mut self.functions);
        let depth = std::mem::take(&mut self.depth);
        walk_children(node, self)?;
        let own = self.depth + 1;
        let item = Item { expr: node.clone(), sortgroupref };
        if own >= self.depths.len() {
            self.depths.push(Depth::default());
        }
        let at = &mut self.depths[own];
        at.functions.push(item.clone());
        at.vars.append(&mut self.vars);
        at.below.append(&mut self.functions);
        (self.vars, self.functions) = (vars, functions);
        self.functions.push(item);
        self.depth = depth.max(own);
        Ok(false)
    }
}

/// `add_sp_item_to_pathtarget`.
fn add(target: &mut PathTarget, item: &Item) {
    let same = |(i, expr): (usize, &Node)| {
        let there = target.sortgroupref(i);
        let agree = item.sortgroupref == there || item.sortgroupref == 0 || there == 0;
        agree && *expr == item.expr
    };
    match target.exprs.iter().enumerate().position(same) {
        Some(_) if item.sortgroupref == 0 => {}
        Some(place) => {
            target.sortgrouprefs.resize(target.exprs.len(), 0);
            target.sortgrouprefs[place] = item.sortgroupref;
        }
        None => target.add(item.expr.clone(), item.sortgroupref),
    }
}

/// `split_pathtarget_at_srfs`: the nodes a target needs, from the lowest. `input` is what the one below gives.
pub fn split(
    p: &mut Planner<'_>,
    root: RootId,
    target: &Rc<PathTarget>,
    input: Option<&Rc<PathTarget>>,
    of_groups: bool,
) -> SqlResult<Vec<Step>> {
    let whole = || vec![Step { target: target.clone(), gives_rows: false }];
    let is_input = input.is_some_and(|input| Rc::ptr_eq(input, target));
    if is_input || !p.st[root].parse.has_target_sr_fs {
        return Ok(whole());
    }
    let r = &p.st[root];
    let is_apart = of_groups && r.parse.has_group_rte && !r.parse.grouping_sets.is_empty();
    let mut found = Split {
        input: input.map_or(&[], |input| &input.exprs),
        group: is_apart.then(|| Relids::singleton(r.group_rtindex as usize)),
        depths: vec![Depth::default()],
        vars: Vec::new(),
        functions: Vec::new(),
        depth: 0,
        sortgroupref: 0,
    };
    let mut deepest = 0;
    let mut is_inside = false;
    for (i, expr) in target.exprs.iter().enumerate() {
        found.sortgroupref = target.sortgroupref(i);
        found.depth = 0;
        walk(expr, &mut found)?;
        if found.depth > deepest {
            deepest = found.depth;
            is_inside = false;
        }
        // One that is only a part of its expression needs another node above.
        is_inside |= found.depth > 0 && found.depth == deepest && !gives_rows(expr);
    }
    if deepest == 0 {
        return Ok(whole());
    }
    let Split { mut depths, mut vars, mut functions, .. } = found;
    if is_inside {
        depths.push(Depth { functions: Vec::new(), vars, below: functions });
    } else {
        depths[deepest].vars.append(&mut vars);
        depths[deepest].below.append(&mut functions);
    }
    let mut steps: Vec<Step> = Vec::with_capacity(depths.len());
    for (i, depth) in depths.iter().enumerate() {
        let gives_rows = !depth.functions.is_empty();
        if i + 1 == depths.len() {
            steps.push(Step { target: target.clone(), gives_rows });
            break;
        }
        let mut made = PathTarget::default();
        depth.functions.iter().for_each(|item| add(&mut made, item));
        let above = &depths[i + 1..];
        above.iter().flat_map(|d| &d.vars).for_each(|item| add(&mut made, item));
        // What was worked out below goes on up as far as it is read.
        let before = steps.last().map_or(&[][..], |step| &step.target.exprs);
        let carried = above.iter().flat_map(|d| &d.below).filter(|i| before.contains(&i.expr));
        carried.for_each(|item| add(&mut made, item));
        steps.push(Step { target: set_target_cost_width(p, root, made)?, gives_rows });
    }
    Ok(steps)
}

/// `create_set_projection_path`: as many rows for each one as the function that gives more.
fn set_projection(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    subpath: PathId,
    target: Rc<PathTarget>,
) -> SqlResult<Path> {
    let mut each = 1.0f64;
    for expr in &target.exprs {
        each = each.max(set_rows(p, root, expr)?);
    }
    let tuple = cpu_tuple_cost(p.s);
    let cost = target.cost;
    let mut path = over(p, rel, subpath, target, PathKind::ProjectSet { subpath });
    let input = path.rows;
    path.param_info = None;
    path.rows = input * each;
    path.startup_cost += cost.startup;
    path.total_cost += cost.startup;
    path.total_cost += (tuple + cost.per_tuple) * input;
    path.total_cost += (path.rows - input) * tuple / 2.0;
    Ok(path)
}

/// `adjust_paths_for_srfs`: puts over the paths of a relation, which give the first of the steps, the others.
pub fn put_over(p: &mut Planner<'_>, root: RootId, rel: RelId, steps: &[Step]) -> SqlResult<()> {
    if steps.len() < 2 {
        return Ok(());
    }
    for i in 0..p.st[rel].pathlist.len() {
        let old = p.st[rel].pathlist[i];
        let new = steps_over(p, root, rel, old, steps, false)?;
        let r = &mut p.st[rel];
        r.pathlist[i] = new;
        for cheapest in [&mut r.cheapest_startup_path, &mut r.cheapest_total_path] {
            if *cheapest == Some(old) {
                *cheapest = Some(new);
            }
        }
    }
    for i in 0..p.st[rel].partial_pathlist.len() {
        let old = p.st[rel].partial_pathlist[i];
        p.st[rel].partial_pathlist[i] = steps_over(p, root, rel, old, steps, true)?;
    }
    Ok(())
}

fn steps_over(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    mut id: PathId,
    steps: &[Step],
    is_partial: bool,
) -> SqlResult<PathId> {
    for step in steps {
        if is_partial && !step.gives_rows {
            id = projection(p, root, rel, id, step.target.clone())?;
            continue;
        }
        let path = if step.gives_rows {
            set_projection(p, root, rel, id, step.target.clone())?
        } else {
            apply_projection(p, root, rel, id, step.target.clone())?
        };
        id = p.st.add_path_node(path);
    }
    Ok(id)
}
