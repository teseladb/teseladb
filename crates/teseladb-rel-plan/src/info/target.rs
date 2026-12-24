//! Translated from the types and the small functions of `PathTarget` in nodes/pathnodes.h and optimizer/util/tlist.c of the
//! reference (see NOTICE): the expressions a path gives.

use teseladb_rel_nodes::{Node, TargetEntry};

use crate::util::cost::QualCost;

/// What a path gives for each row: `PathTarget`.
#[derive(Clone, Debug, Default, PartialEq)]
#[allow(missing_docs)]
pub struct PathTarget {
    pub exprs: Vec<Node>,
    /// The `ressortgroupref` of each one, 0 for none; empty when none has it.
    pub sortgrouprefs: Vec<u32>,
    pub cost: QualCost,
    pub width: i32,
    /// Whether one of them can change without its row changing, once it was looked at.
    pub has_volatile_expr: Option<bool>,
}

impl PathTarget {
    /// `get_pathtarget_sortgroupref`.
    pub fn sortgroupref(&self, column: usize) -> u32 {
        self.sortgrouprefs.get(column).copied().unwrap_or(0)
    }

    /// `make_pathtarget_from_tlist`.
    pub fn from_tlist(tlist: &[Node]) -> PathTarget {
        let entries = tlist.iter().filter_map(entry);
        PathTarget {
            exprs: entries.clone().filter_map(|e| e.expr.clone()).collect(),
            sortgrouprefs: entries.map(|e| e.ressortgroupref).collect(),
            ..PathTarget::default()
        }
    }

    /// `make_tlist_from_pathtarget`.
    pub fn to_tlist(&self) -> Vec<Node> {
        let one = |(i, expr): (usize, &Node)| {
            TargetEntry {
                expr: Some(expr.clone()),
                resno: i as i16 + 1,
                ressortgroupref: self.sortgroupref(i),
                ..TargetEntry::default()
            }
            .into()
        };
        self.exprs.iter().enumerate().map(one).collect()
    }

    /// `add_column_to_pathtarget`.
    pub fn add(&mut self, expr: Node, sortgroupref: u32) {
        if sortgroupref != 0 || !self.sortgrouprefs.is_empty() {
            self.sortgrouprefs.resize(self.exprs.len(), 0);
            self.sortgrouprefs.push(sortgroupref);
        }
        self.exprs.push(expr);
        self.has_volatile_expr = self.has_volatile_expr.filter(|v| *v);
    }

    /// `add_new_column_to_pathtarget`: only if it is not there.
    pub fn add_new(&mut self, expr: Node) {
        if !self.exprs.contains(&expr) {
            self.add(expr, 0);
        }
    }

    /// `add_new_columns_to_pathtarget`.
    pub fn add_new_all(&mut self, exprs: Vec<Node>) {
        exprs.into_iter().for_each(|e| self.add_new(e));
    }
}

/// `makeTargetEntry`.
pub fn make_entry(expr: Node, resno: usize, name: Option<String>, junk: bool) -> TargetEntry {
    TargetEntry {
        expr: Some(expr),
        resno: resno as i16,
        resname: name,
        resjunk: junk,
        ..TargetEntry::default()
    }
}

/// The entry of a target list a node is.
pub fn entry(node: &Node) -> Option<&TargetEntry> {
    match node {
        Node::TargetEntry(e) => Some(e),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_column_added_twice_is_there_once_and_the_references_follow_their_columns() {
        let mut target = PathTarget::default();
        target.add(Node::Integer(1), 0);
        assert!(target.sortgrouprefs.is_empty());
        target.add(Node::Integer(2), 7);
        target.add_new_all(vec![Node::Integer(1), Node::Integer(3)]);
        assert_eq!(target.exprs.len(), 3);
        assert_eq!([0, 1, 2].map(|i| target.sortgroupref(i)), [0, 7, 0]);
        let back = PathTarget::from_tlist(&target.to_tlist());
        assert_eq!((back.exprs, back.sortgrouprefs), (target.exprs, target.sortgrouprefs));
    }
}
