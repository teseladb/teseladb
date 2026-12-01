//! How a coordinator opens a cut of keyed stages (025 FR-043, FR-055): the order its stages and leaves open in, and
//! the partitions it opens again on when a node that ran some fell.

/// The numbers of a keyed stage of a cut: its partitions, the exchange they send through, and what feeds each of
/// its inputs, with the input's exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shape {
    /// The number of its first partition.
    pub first_partition: u32,
    /// How many partitions it has.
    pub partitions: u32,
    /// The exchange its partitions send through.
    pub out: u32,
    /// Each input: the exchange that brings it and what sends through it.
    pub inputs: Vec<(u32, Feed)>,
}

/// What sends through an input of a keyed stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Feed {
    /// The fragments of a leaf, numbered from `first`.
    Leaf {
        /// The number of its first fragment.
        first: u32,
        /// How many fragments it has.
        senders: u32,
    },
    /// The partitions of another keyed stage.
    Stage(Shape),
}

/// One opening of a numbered cut: the partitions of a stage, or the fragments of a leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenStep {
    /// The partitions of the stage numbered from `first`.
    Partitions {
        /// The number of its first partition.
        first: u32,
        /// How many partitions it has.
        count: u32,
    },
    /// The fragments of a leaf numbered from `first`, sending through `exchange`.
    Leaves {
        /// The number of its first fragment.
        first: u32,
        /// How many fragments it has.
        count: u32,
        /// The exchange they send through.
        exchange: u32,
    },
}

/// The order a cut opens in, from its last stage down: each stage's partitions, then, input by input, what sends to
/// them (a lower stage in the same order, or a leaf's fragments). A receiver is open before any of its senders, so
/// their first frames do not wait on its node for it (a node keeps only a bounded number of early frames of a
/// statement, and drops the others).
pub fn opening_order(shape: &Shape) -> Vec<OpenStep> {
    let mut steps = Vec::new();
    push_order(shape, &mut steps);
    steps
}

fn push_order(shape: &Shape, steps: &mut Vec<OpenStep>) {
    let partitions = OpenStep::Partitions { first: shape.first_partition, count: shape.partitions };
    // Faulty variant (025 FR-043, lane SIM1): a stage opens after the stages and leaves that send to it, whose first
    // frames then reach its node before it listens; the simulator's `sql-exchange` workload finds them held there.
    let bottom_up = cfg!(teseladb_bug = "sql_open_bottom_up");
    if !bottom_up {
        steps.push(partitions);
    }
    for (exchange, feed) in &shape.inputs {
        match feed {
            Feed::Stage(below) => push_order(below, steps),
            Feed::Leaf { first, senders } => {
                steps.push(OpenStep::Leaves { first: *first, count: *senders, exchange: *exchange })
            }
        }
    }
    if bottom_up {
        steps.push(partitions);
    }
}

/// `partitions` with each one on a node `gone` says moved to a partition left, in turn: as many partitions as before,
/// so the cut keeps its shape and every sender hashes over as many destinations. `None` when none is left.
pub fn moved_partitions(
    partitions: &[(u32, u32)],
    gone: impl Fn(u32) -> bool,
) -> Option<Vec<(u32, u32)>> {
    let left: Vec<(u32, u32)> =
        partitions.iter().copied().filter(|&(node, _)| !gone(node)).collect();
    if left.is_empty() {
        return None;
    }
    let mut next = 0;
    Some(
        partitions
            .iter()
            .map(|&partition| {
                if !gone(partition.0) {
                    return partition;
                }
                let moved = left[next % left.len()];
                next += 1;
                moved
            })
            .collect(),
    )
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_three_level_cut_opens_each_stage_before_the_stages_and_leaves_that_send_to_it() {
        let bottom = Shape {
            first_partition: 2,
            partitions: 2,
            out: 2,
            inputs: vec![(3, Feed::Leaf { first: 0, senders: 2 })],
        };
        let middle = Shape {
            first_partition: 6,
            partitions: 2,
            out: 1,
            inputs: vec![(2, Feed::Stage(bottom)), (4, Feed::Leaf { first: 4, senders: 2 })],
        };
        let top = Shape {
            first_partition: 10,
            partitions: 2,
            out: 0,
            inputs: vec![(1, Feed::Stage(middle)), (5, Feed::Leaf { first: 8, senders: 2 })],
        };
        assert_eq!(
            opening_order(&top),
            vec![
                OpenStep::Partitions { first: 10, count: 2 },
                OpenStep::Partitions { first: 6, count: 2 },
                OpenStep::Partitions { first: 2, count: 2 },
                OpenStep::Leaves { first: 0, count: 2, exchange: 3 },
                OpenStep::Leaves { first: 4, count: 2, exchange: 4 },
                OpenStep::Leaves { first: 8, count: 2, exchange: 5 },
            ]
        );
    }

    #[test]
    fn the_partitions_of_a_node_gone_move_in_turn_to_those_left() {
        let partitions = [(0, 0), (1, 0), (2, 0), (1, 1)];
        assert_eq!(
            moved_partitions(&partitions, |node| node == 1),
            Some(vec![(0, 0), (0, 0), (2, 0), (2, 0)])
        );
        assert_eq!(moved_partitions(&partitions, |_| false), Some(partitions.to_vec()));
        assert_eq!(moved_partitions(&partitions, |_| true), None);
    }
}
