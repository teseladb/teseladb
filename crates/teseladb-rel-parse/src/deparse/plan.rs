//! Translated from what utils/adt/ruleutils.c of the reference knows of plans (see NOTICE): where in a plan an expression
//! is, to say what the columns of the plans under it are.

use std::rc::Rc;

use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::explain::{PlanPlace, PlanStyle, PlanTexts};
use teseladb_rel_nodes::{
    AppendRelInfo, Bitmapset, CmdType, Node, PlannedStmt, TargetEntry, WindowAgg, WorkTableScan,
};

use super::columns::simple_columns;
use super::space::{Name, Space, table_names};
use super::writer::{Writer, internal};

/// A plan, the plans under it and the lists of what they give.
#[derive(Clone)]
pub(super) struct Place<'q> {
    pub plan: &'q Node,
    /// The plans and the subplans over it, from the farthest to the nearest.
    pub ancestors: Rc<Vec<&'q Node>>,
    pub outer: Option<&'q Node>,
    pub inner: Option<&'q Node>,
    pub outer_list: &'q [Node],
    pub inner_list: &'q [Node],
    pub index_list: &'q [Node],
}

fn targets(plan: Option<&Node>) -> &[Node] {
    plan.and_then(Node::plan).map_or(&[], |plan| &plan.targetlist)
}

/// The column with a number of a list.
pub(super) fn column(list: &[Node], number: i16) -> Option<&TargetEntry> {
    list.iter().find_map(|node| match node {
        Node::TargetEntry(entry) if entry.resno == number => Some(&**entry),
        _ => None,
    })
}

/// The plan of a part that works by columns.
fn by_columns(plan: &Node) -> Option<&Node> {
    match plan {
        Node::CustomScan(scan) if scan.custom_scan_tlist.is_empty() => scan.custom_plans.first(),
        _ => None,
    }
}

fn recursive_union<'q>(ancestors: &[&'q Node], scan: &WorkTableScan) -> SqlResult<&'q Node> {
    let is_it =
        |node: &&&Node| matches!(node, Node::RecursiveUnion(u) if u.wt_param == scan.wt_param);
    match ancestors.iter().rev().find(is_it) {
        Some(node) => Ok(node),
        None => internal(format!(
            "could not find RecursiveUnion for WorkTableScan with wtParam {}",
            scan.wt_param
        )),
    }
}

impl<'q> Space<'q> {
    /// `set_deparse_plan`: the same tables, looked at from a plan.
    pub fn at_plan(&self, plan: &'q Node, ancestors: Rc<Vec<&'q Node>>) -> SqlResult<Space<'q>> {
        // A part by columns gives what its plan gives, so its columns are of the plans under that one.
        if let Some(part) = by_columns(plan) {
            let mut space = self.at_plan(part, ancestors)?;
            if let Some(place) = &mut space.place {
                place.plan = plan;
            }
            return Ok(space);
        }
        let own = plan.plan();
        let outer = match plan {
            Node::Append(append) => append.appendplans.first(),
            Node::MergeAppend(append) => append.mergeplans.first(),
            _ => own.and_then(|plan| plan.lefttree.as_ref()),
        };
        let inner = match plan {
            Node::SubqueryScan(scan) => scan.subplan.as_ref(),
            Node::CteScan(scan) => {
                let place = usize::try_from(scan.cte_plan_id).ok().and_then(|n| n.checked_sub(1));
                place.and_then(|n| self.subplans.get(n))
            }
            Node::WorkTableScan(scan) => Some(recursive_union(&ancestors, scan)?),
            Node::ModifyTable(change) if change.operation == CmdType::CmdMerge => outer,
            // The rows of the changed table are those that the plan has.
            Node::ModifyTable(_) => Some(plan),
            _ => own.and_then(|plan| plan.righttree.as_ref()),
        };
        let inner_list = match plan {
            Node::ModifyTable(change) if change.operation == CmdType::CmdInsert => {
                &change.excl_rel_tlist
            }
            _ => targets(inner),
        };
        let index_list = match plan {
            Node::IndexOnlyScan(scan) => &scan.indextlist[..],
            Node::ForeignScan(scan) => &scan.fdw_scan_tlist,
            Node::CustomScan(scan) => &scan.custom_scan_tlist,
            _ => &[],
        };
        let (old_alias, new_alias) = match plan {
            Node::ModifyTable(change) => {
                (change.returning_old_alias.as_deref(), change.returning_new_alias.as_deref())
            }
            _ => (None, None),
        };
        let outer_list = targets(outer);
        let place = Place { plan, ancestors, outer, inner, outer_list, inner_list, index_list };
        Ok(Space { place: Some(place), old_alias, new_alias, ..self.clone() })
    }

    /// `push_child_plan`: from a plan under the one where it is.
    pub fn at_child(&self, child: Option<&'q Node>) -> SqlResult<Space<'q>> {
        let (Some(place), Some(child)) = (&self.place, child) else {
            return internal("a plan is missing");
        };
        let mut ancestors = place.ancestors.to_vec();
        ancestors.push(place.plan);
        ancestors.extend(by_columns(place.plan));
        self.at_plan(child, Rc::new(ancestors))
    }

    /// `push_ancestor_plan`: from the plan that is in this place of those over it.
    pub fn at_ancestor(&self, number: usize) -> SqlResult<Space<'q>> {
        match &self.place {
            Some(place) if number < place.ancestors.len() => {
                let over = Rc::new(place.ancestors[..number].to_vec());
                self.at_plan(place.ancestors[number], over)
            }
            _ => internal("a plan is missing"),
        }
    }
}

/// The tables of a plan with the names `EXPLAIN` gives them, to write its expressions.
struct Texts<'q> {
    names: Rc<Vec<Name>>,
    space: Space<'q>,
}

/// `select_rtable_names_for_explain` and `deparse_context_for_plan_tree`, for `Explaining::texts`.
pub fn plan_texts<'q>(
    s: &mut Session,
    plan: &'q PlannedStmt,
    used: &Bitmapset,
) -> SqlResult<Box<dyn PlanTexts + 'q>> {
    let names = Rc::new(table_names(s, &plan.rtable, &[], Some(used))?);
    let mut append_rels: Vec<Option<&'q AppendRelInfo>> = Vec::new();
    if !plan.append_relations.is_empty() {
        append_rels.resize(plan.rtable.len() + 1, None);
    }
    for node in &plan.append_relations {
        let Node::AppendRelInfo(info) = node else {
            return internal(format!("unrecognized node type: {}", node.tag()));
        };
        match append_rels.get_mut(info.child_relid as usize) {
            Some(slot) => *slot = Some(info),
            None => return internal("a child table is not in the plan"),
        }
    }
    let space = Space {
        rtable: &plan.rtable,
        names: names.clone(),
        columns: Rc::new(simple_columns(s, &plan.rtable)?),
        subplans: &plan.subplans,
        append_rels: Rc::new(append_rels),
        ..Space::default()
    };
    Ok(Box::new(Texts { names, space }))
}

fn write<'a>(
    space: &Space<'a>,
    s: &mut Session,
    place: PlanPlace<'a>,
    prefix: bool,
    write: impl FnOnce(&mut Writer<'a, '_>) -> SqlResult<()>,
) -> SqlResult<String> {
    let space = space.at_plan(place.plan, Rc::new(place.ancestors.to_vec()))?;
    let mut writer = Writer::new(s, vec![Rc::new(space)]);
    writer.at.prefix = prefix;
    write(&mut writer)?;
    Ok(writer.out)
}

impl PlanTexts for Texts<'_> {
    fn names(&self) -> &[Option<Rc<str>>] {
        &self.names
    }

    fn text<'a>(
        &'a self,
        s: &mut Session,
        place: PlanPlace<'a>,
        expr: &'a Node,
        style: PlanStyle,
    ) -> SqlResult<String> {
        write(&self.space, s, place, style.prefix, |w| w.expr(expr, style.show_implicit))
    }

    fn frame<'a>(
        &'a self,
        s: &mut Session,
        place: PlanPlace<'a>,
        window: &'a WindowAgg,
        prefix: bool,
    ) -> SqlResult<String> {
        let (start, end) = (&window.start_offset, &window.end_offset);
        write(&self.space, s, place, prefix, |w| w.frame(window.frame_options, start, end))
    }
}
