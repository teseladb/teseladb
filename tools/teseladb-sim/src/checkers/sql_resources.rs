//! The checker `sql_resources` (025 FR-025, FR-088): once the node of a statement's coordinator is lost and every
//! other node had its time to notice it, nothing of the statement still runs on a live node: no fragment's sender
//! (with its credit and the frames it waits to send) and no partition's receiver (with the batches and the state it
//! holds). The workload gathers what remains when the bound has passed; any of it is a violation.

/// The checker's name.
pub const CHECKER: &str = "sql_resources";

/// What a live node still holds of a statement whose coordinator was lost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held {
    /// A fragment's attempt still runs: its sender, its credit and the frames it waits to send.
    Sender {
        /// The sender's number in the statement.
        sender: u32,
        /// Its node.
        node: u32,
        /// Frames with rows it still waits to send.
        waiting: usize,
    },
    /// A partition of a keyed stage still runs: its receiver, its batches and its state.
    Partition {
        /// The partition's place.
        partition: usize,
        /// Its node.
        node: u32,
    },
}

/// Whether nothing is held: the detail of what is held otherwise.
pub fn check(held: &[Held]) -> Result<(), String> {
    match held.first() {
        None => Ok(()),
        Some(first) => Err(format!(
            "{} pieces of a statement whose coordinator was lost still run on live nodes after every node noticed \
             the loss, the first {first:?}",
            held.len()
        )),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn nothing_held_passes_and_anything_held_is_reported() {
        assert_eq!(check(&[]), Ok(()));
        let held = [Held::Partition { partition: 1, node: 2 }];
        assert!(check(&held).unwrap_err().starts_with("1 pieces"));
    }
}
