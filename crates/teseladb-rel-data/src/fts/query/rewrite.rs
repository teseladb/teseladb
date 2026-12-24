//! Changes a part of a query for another one. Translated from utils/adt/tsquery_rewrite.c of the reference (see NOTICE).

use std::cmp::Ordering;

use teseladb_rel_core::ids::pg_type::TSQUERYOID;
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::{Node, Op, Query, value_or_empty};
use crate::fts::rows::each_batch;

/// The tree of a query whose parts can be looked for.
fn ready(s: &mut Session, value: &Datum) -> SqlResult<Option<Node>> {
    let tree = Query::new(value)?.tree(s)?;
    Ok(tree.map(|mut tree| {
        tree.flatten();
        tree.sort();
        tree
    }))
}

/// Which arguments of an operator are the ones looked for, if all of these are there. Both are in order.
fn matched(children: &[Node], wanted: &[Node]) -> Option<Vec<bool>> {
    let mut found = vec![false; children.len()];
    let mut wanted = wanted.iter().peekable();
    for (n, child) in children.iter().enumerate() {
        let Some(next) = wanted.peek() else { break };
        match child.order(next) {
            Ordering::Equal => {
                found[n] = true;
                wanted.next();
            }
            Ordering::Less => {}
            Ordering::Greater => return None,
        }
    }
    wanted.peek().is_none().then_some(found)
}

/// Changes a node, or some of its arguments, if it is what is looked for. `None` is nothing left.
fn replace(node: Node, part: &Node, by: Option<&Node>) -> Option<Node> {
    let kept = || by.map(|by| Node::Kept(Box::new(by.clone())));
    match (node, part) {
        (Node::Operand(a), Node::Operand(b)) if a.crc == b.crc && a.word == b.word => kept(),
        (
            Node::Operator { op, distance, mut children },
            Node::Operator { op: part_op, children: wanted, .. },
        ) if op == *part_op => {
            if children.len() > wanted.len() {
                if let Some(found) = matched(&children, wanted) {
                    let mut found = found.into_iter();
                    children.retain(|_| !found.next().unwrap_or(false));
                    children.extend(kept());
                    let mut node = Node::Operator { op, distance, children };
                    node.sort();
                    return Some(node);
                }
            } else {
                let whole = Node::Operator { op, distance, children };
                return if whole.order(part).is_eq() { kept() } else { Some(whole) };
            }
            Some(Node::Operator { op, distance, children })
        }
        (node, _) => Some(node),
    }
}

/// Changes a part of a query everywhere.
fn substitute(
    s: &mut Session,
    node: Node,
    part: &Node,
    by: Option<&Node>,
) -> SqlResult<Option<Node>> {
    s.check_stack()?;
    s.check()?;
    let (op, distance, children) = match replace(node, part, by) {
        Some(Node::Operator { op, distance, children }) => (op, distance, children),
        done => return Ok(done),
    };
    let mut left = Vec::with_capacity(children.len());
    for child in children {
        left.extend(substitute(s, child, part, by)?);
    }
    Ok(match left.len() {
        0 => None,
        1 if op != Op::Not => left.pop(),
        _ => Some(Node::Operator { op, distance, children: left }),
    })
}

/// Lets what took the place of something be looked at again.
fn release(node: Node) -> Node {
    match node {
        Node::Kept(node) => release(*node),
        Node::Operator { op, distance, children } => {
            Node::Operator { op, distance, children: children.into_iter().map(release).collect() }
        }
        node => node,
    }
}

fn finished(tree: Option<Node>) -> SqlResult<Option<Datum>> {
    let tree = tree.map(|tree| {
        let mut tree = release(tree);
        tree.unflatten();
        tree
    });
    value_or_empty(tree.as_ref()).map(Some)
}

fn rewrite(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (Some(tree), Some(part)) = (ready(s, call.arg(0)?)?, ready(s, call.arg(1)?)?) else {
        return Ok(Some(call.arg(0)?.clone()));
    };
    let by = Query::new(call.arg(2)?)?.tree(s)?;
    finished(substitute(s, tree, &part, by.as_ref())?)
}

fn rewrite_query(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut tree = ready(s, call.arg(0)?)?;
    if tree.is_none() {
        return Ok(Some(call.arg(0)?.clone()));
    }
    each_batch(s, call.arg_str(1)?, &mut |s, result| {
        let types = result.desc.attributes.iter().map(|a| a.type_oid);
        if !types.eq([TSQUERYOID, TSQUERYOID]) {
            let message = "ts_rewrite query must return two tsquery columns";
            return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
        }
        for row in &result.rows {
            let [Some(part), Some(by)] = &row.0[..] else { continue };
            let Some(part) = ready(s, part)? else { continue };
            let by = Query::new(by)?.tree(s)?;
            let Some(now) = tree.take() else { break };
            tree = substitute(s, now, &part, by.as_ref())?.map(|tree| {
                let mut tree = release(tree);
                tree.flatten();
                tree.sort();
                tree
            });
        }
        Ok(tree.is_some())
    })?;
    finished(tree)
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    table.add(&[("tsquery_rewrite", rewrite), ("tsquery_rewrite_query", rewrite_query)]);
}
