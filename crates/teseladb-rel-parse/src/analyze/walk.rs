//! Translated from query_tree_walker and query_tree_mutator of nodes/nodeFuncs.c of the reference (see NOTICE). It goes
//! through a tree knowing how many queries are around each node, with the parts of a query in the order of the reference,
//! which decides the first error found.

use teseladb_rel_nodes::{Flow, Node, Query, Visit, Visitor, VisitorMut};

/// What to do after a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Go on with what it holds.
    Into,
    /// Go on after it.
    Over,
    /// End.
    Stop,
}

struct Look<'a> {
    level: u32,
    see: &'a mut dyn FnMut(&Node, u32) -> Step,
}

impl Visitor for Look<'_> {
    fn node(&mut self, node: &Node) -> Flow {
        match (self.see)(node, self.level) {
            Step::Into => node.visit_children(self),
            Step::Over => Flow::Continue(()),
            Step::Stop => Flow::Break(()),
        }
    }

    fn enter_query(&mut self, query: &Query) -> std::ops::ControlFlow<(), bool> {
        self.level += 1;
        let flow = parts(query, self);
        self.level -= 1;
        flow?;
        std::ops::ControlFlow::Continue(false)
    }
}

fn parts(q: &Query, v: &mut dyn Visitor) -> Flow {
    q.target_list.visit(v)?;
    q.with_check_options.visit(v)?;
    q.on_conflict.visit(v)?;
    q.merge_action_list.visit(v)?;
    q.merge_join_condition.visit(v)?;
    q.returning_list.visit(v)?;
    q.jointree.visit(v)?;
    q.set_operations.visit(v)?;
    q.having_qual.visit(v)?;
    q.limit_offset.visit(v)?;
    q.limit_count.visit(v)?;
    q.group_clause.visit(v)?;
    q.window_clause.visit(v)?;
    q.sort_clause.visit(v)?;
    q.distinct_clause.visit(v)?;
    q.cte_list.visit(v)?;
    q.rtable.visit(v)
}

/// Goes through a tree. `see` gets each node and how many queries are around it inside the tree. Whether it was stopped.
pub fn look(tree: &impl Visit, see: &mut dyn FnMut(&Node, u32) -> Step) -> bool {
    tree.visit(&mut Look { level: 0, see }).is_break()
}

/// The same over what a query holds, without counting it.
pub fn look_query(query: &Query, see: &mut dyn FnMut(&Node, u32) -> Step) -> bool {
    parts(query, &mut Look { level: 0, see }).is_break()
}

struct Change<'a> {
    level: u32,
    change: &'a mut dyn FnMut(&mut Node, u32) -> Step,
}

impl VisitorMut for Change<'_> {
    fn node(&mut self, node: &mut Node) -> Flow {
        match (self.change)(node, self.level) {
            Step::Into => node.visit_children_mut(self),
            Step::Over => Flow::Continue(()),
            Step::Stop => Flow::Break(()),
        }
    }

    fn enter_query(&mut self, query: &mut Query) -> std::ops::ControlFlow<(), bool> {
        self.level += 1;
        let flow = parts_mut(query, self);
        self.level -= 1;
        flow?;
        std::ops::ControlFlow::Continue(false)
    }
}

/// The parts of a query, in the order of the reference.
pub(crate) fn parts_mut(q: &mut Query, v: &mut dyn VisitorMut) -> Flow {
    q.target_list.visit_mut(v)?;
    q.with_check_options.visit_mut(v)?;
    q.on_conflict.visit_mut(v)?;
    q.merge_action_list.visit_mut(v)?;
    q.merge_join_condition.visit_mut(v)?;
    q.returning_list.visit_mut(v)?;
    q.jointree.visit_mut(v)?;
    q.set_operations.visit_mut(v)?;
    q.having_qual.visit_mut(v)?;
    q.limit_offset.visit_mut(v)?;
    q.limit_count.visit_mut(v)?;
    q.group_clause.visit_mut(v)?;
    q.window_clause.visit_mut(v)?;
    q.sort_clause.visit_mut(v)?;
    q.distinct_clause.visit_mut(v)?;
    q.cte_list.visit_mut(v)?;
    q.rtable.visit_mut(v)
}

/// Goes through a tree to change its nodes in their place.
pub fn change(tree: &mut impl Visit, change: &mut dyn FnMut(&mut Node, u32) -> Step) -> bool {
    tree.visit_mut(&mut Change { level: 0, change }).is_break()
}

/// The same over what a query holds, without counting it.
pub fn change_query(query: &mut Query, change: &mut dyn FnMut(&mut Node, u32) -> Step) -> bool {
    parts_mut(query, &mut Change { level: 0, change }).is_break()
}

/// Whether an expression uses a column of a query around it: 0 is the one it is in.
pub fn contain_vars_of_level(tree: &impl Visit, up: u32) -> bool {
    look(tree, &mut |node, level| match node {
        Node::Var(v) if v.varlevelsup == up + level => Step::Stop,
        Node::Var(_) => Step::Over,
        Node::CurrentOfExpr(_) if up + level == 0 => Step::Stop,
        Node::PlaceHolderVar(v) if v.phlevelsup == up + level => Step::Stop,
        _ => Step::Into,
    })
}

/// Where the first column of a query around it that an expression uses was written, or -1.
pub fn locate_var_of_level(tree: &impl Visit, up: u32) -> i32 {
    let mut found = -1;
    look(tree, &mut |node, level| match node {
        Node::Var(v) if v.varlevelsup == up + level && v.location >= 0 => {
            found = v.location;
            Step::Stop
        }
        Node::Var(_) | Node::CurrentOfExpr(_) => Step::Over,
        _ => Step::Into,
    });
    found
}

/// Whether an expression has an aggregate of a query around it, or a `GROUPING` of it.
pub fn contain_aggs_of_level(tree: &impl Visit, up: u32) -> bool {
    look(tree, &mut |node, level| match node {
        Node::Aggref(a) if a.agglevelsup == up + level => Step::Stop,
        Node::GroupingFunc(g) if g.agglevelsup == up + level => Step::Stop,
        _ => Step::Into,
    })
}

/// Where the first of those aggregates was written, or -1.
pub fn locate_agg_of_level(tree: &impl Visit, up: u32) -> i32 {
    let mut found = -1;
    look(tree, &mut |node, level| {
        let (own, location) = match node {
            Node::Aggref(a) => (a.agglevelsup, a.location),
            Node::GroupingFunc(g) => (g.agglevelsup, g.location),
            _ => return Step::Into,
        };
        if own != up + level || location < 0 {
            return Step::Into;
        }
        found = location;
        Step::Stop
    });
    found
}

/// Whether an expression has a window function, not counting the queries inside it.
pub fn contain_window_functions(tree: &impl Visit) -> bool {
    look(tree, &mut |node, _| match node {
        Node::WindowFunc(_) => Step::Stop,
        Node::Query(_) => Step::Over,
        _ => Step::Into,
    })
}

/// Where the first of them was written, or -1.
pub fn locate_window_function(tree: &impl Visit) -> i32 {
    let mut found = -1;
    look(tree, &mut |node, _| match node {
        Node::WindowFunc(w) if w.location >= 0 => {
            found = w.location;
            Step::Stop
        }
        Node::Query(_) => Step::Over,
        _ => Step::Into,
    });
    found
}
