//! The rows of `VALUES`. Translated from executor/nodeValuesscan.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Attribute, Row, Session, SqlError, SqlResult, TupleDesc};
use teseladb_rel_nodes::{Bitmapset, Node, ValuesScan};

use super::ExecNode;
use super::scan::{Rows, ScanNode};
use crate::expr::{Context, Env, Projection};
use crate::rows::step;
use crate::state::{EState, Slot};
use crate::typing::describe;

enum Line {
    /// A row of constants.
    Constant(Slot),
    /// Its expressions are compiled when the row is read, since most are read once.
    Expressions(Vec<Node>),
}

struct Lines {
    lines: Vec<Line>,
    at: usize,
}

impl Rows for Lines {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        let Some(at) = step(&mut self.at, self.lines.len(), direction) else { return Ok(None) };
        match &self.lines[at] {
            Line::Constant(slot) => Ok(Some(slot.clone())),
            Line::Expressions(list) => {
                let list: Vec<_> = list.iter().collect();
                let mut row = Projection::of(s, &Env::new(es), &list)?;
                row.row(s, &Context::new(es)).map(|row| Some(Slot::new(row)))
            }
        }
    }

    fn rescan(&mut self, _: &mut Session, _: &Rc<EState>, _: &Bitmapset) -> SqlResult<()> {
        self.at = 0;
        Ok(())
    }
}

fn line(node: &Node) -> SqlResult<&[Node]> {
    match node {
        Node::List(list) => Ok(list),
        other => Err(SqlError::internal(format!("a row of VALUES is a {}", other.tag()))),
    }
}

pub(super) fn values(
    s: &mut Session,
    es: &Rc<EState>,
    n: &ValuesScan,
) -> SqlResult<Box<dyn ExecNode>> {
    let mut attributes = Vec::new();
    for node in n.values_lists.first().map_or(Ok(&[][..]), line)? {
        let t = describe(s, node)?;
        attributes.push(Attribute::new("", t.oid, t.modifier, t.collation));
    }
    let mut lines = Vec::with_capacity(n.values_lists.len());
    for list in &n.values_lists {
        let list = line(list)?;
        let constant = |n: &Node| match n {
            Node::Const(c) => Some(c.constvalue.clone()),
            _ => None,
        };
        lines.push(match list.iter().map(constant).collect::<Option<Vec<_>>>() {
            Some(row) => Line::Constant(Slot::new(Row(row))),
            None => Line::Expressions(list.to_vec()),
        });
    }
    let desc = Rc::new(TupleDesc::new(attributes));
    Ok(Box::new(ScanNode::new(s, es, &n.scan, desc, Lines { lines, at: 0 })?))
}
