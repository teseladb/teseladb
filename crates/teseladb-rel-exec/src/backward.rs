//! Whether a plan can give its rows from the last one to the first. Translated from executor/execAmi.c of the reference (see
//! NOTICE).

use teseladb_rel_catalog::access_method::index_reads_backward;
use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::Node;

/// `CUSTOMPATH_SUPPORT_BACKWARD_SCAN`.
const CUSTOM_READS_BACKWARD: u32 = 1;

/// Whether the rows of a plan can be read backward (`ExecSupportsBackwardScan`).
pub fn reads_backward(s: &mut Session, node: &Node) -> SqlResult<bool> {
    let Some(plan) = node.plan() else { return Ok(false) };
    if plan.parallel_aware {
        return Ok(false);
    }
    let below = |s: &mut Session, child: &Option<Node>| match child {
        Some(child) => reads_backward(s, child),
        None => Ok(false),
    };
    match node {
        Node::ResultPlan(_) | Node::LockRows(_) | Node::Limit(_) => below(s, &plan.lefttree),
        Node::SubqueryScan(n) => below(s, &n.subplan),
        Node::Append(n) => {
            if n.nasyncplans > 0 {
                return Ok(false);
            }
            for child in &n.appendplans {
                if !reads_backward(s, child)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        Node::IndexScan(n) => index_reads_backward(s, n.indexid),
        Node::IndexOnlyScan(n) => index_reads_backward(s, n.indexid),
        Node::CustomScan(n) => Ok(n.flags & CUSTOM_READS_BACKWARD != 0),
        Node::SeqScan(_)
        | Node::TidScan(_)
        | Node::TidRangeScan(_)
        | Node::FunctionScan(_)
        | Node::ValuesScan(_)
        | Node::CteScan(_)
        | Node::Material(_)
        | Node::Sort(_) => Ok(true),
        _ => Ok(false),
    }
}
