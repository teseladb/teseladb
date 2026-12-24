//! Takes the stop words, or what an index cannot look for, out of a query. Translated from utils/adt/tsquery_cleanup.c of the
//! reference (see NOTICE).

use super::{Node, Op};

/// What is left of a query without the negations, which an index takes as true; `None` if any text can match.
pub fn without_negations(node: Node) -> Option<Node> {
    let Node::Operator { op, distance, children } = node else { return Some(node) };
    if op == Op::Not {
        return None;
    }
    let count = children.len();
    let mut left: Vec<Node> = children.into_iter().filter_map(without_negations).collect();
    if left.len() == count {
        return Some(Node::Operator { op, distance, children: left });
    }
    if op == Op::Or { None } else { left.pop() }
}

/// What a phrase around an expression has to add to its distance at each side.
#[derive(Clone, Copy, Default)]
struct Gap {
    left: i32,
    right: i32,
}

impl Gap {
    fn both(distance: i32) -> Gap {
        Gap { left: distance, right: distance }
    }
}

/// What is left of a query without its stop words. The distance of the phrases counts the ones that went away.
pub fn without_stops(node: Node) -> Option<Node> {
    clean(node).0
}

fn clean(node: Node) -> (Option<Node>, Gap) {
    let (op, distance, mut children) = match node {
        Node::Operand(_) => return (Some(node), Gap::default()),
        Node::Stop | Node::Kept(_) => return (None, Gap::default()),
        Node::Operator { op, distance, children } => (op, distance, children),
    };
    let left = if op == Op::Not { None } else { children.pop().map(clean) };
    let Some((right, right_gap)) = children.pop().map(clean) else { return (None, Gap::default()) };
    let Some((left, left_gap)) = left else {
        // A negation is as wide as what it denies.
        let whole = right.map(|r| Node::Operator { op, distance, children: vec![r] });
        return (whole, right_gap);
    };
    let phrase = op == Op::Phrase;
    let width = if phrase { i32::from(distance) } else { 0 };
    match (left, right) {
        // Both sides of a gap that has nothing left are the same, and only one counts.
        (None, None) if phrase => (None, Gap::both(left_gap.left + width + right_gap.left)),
        (None, None) => (None, Gap::both(left_gap.left.max(right_gap.left))),
        (None, right) if phrase => {
            (right, Gap { left: left_gap.left + width + right_gap.left, right: right_gap.right })
        }
        (None, right) => (right, right_gap),
        (left, None) if phrase => {
            (left, Gap { left: left_gap.left, right: left_gap.right + width + right_gap.right })
        }
        (left, None) => (left, left_gap),
        (Some(left), Some(right)) => {
            let (mut distance, mut gap) = (distance, Gap::default());
            if phrase {
                distance = distance.wrapping_add((left_gap.right + right_gap.left) as i16);
                gap = Gap { left: left_gap.left, right: right_gap.right };
            }
            (Some(Node::Operator { op, distance, children: vec![right, left] }), gap)
        }
    }
}
