//! What a leaf fragment or a partition of a keyed stage counted, as it tells its coordinator in the counters of its
//! `SqlEnd` (025 FR-039, contract `exchange-frames.md`): for each of its operators, numbered as it built them
//! ([`crate::driver::Node::counted_each`]), the rows and batches it gave, its steps, its time, the bytes it spilled
//! and the blocks its zone maps ruled out; and the most memory the fragment held at once.
//!
//! The counters are a field of their own in the frame, with their version in their first byte. Empty counters are
//! those of a node that counts nothing (one older than this format): the coordinator takes the fragment's end and
//! shows no counters for it. Counters of a version this node does not know, or that do not read whole, are taken
//! the same way: an older coordinator never fails a statement over a newer peer's counters.

use crate::driver::OperatorStats;

/// The version of the counters this node writes: 2 adds the archived files each operator ruled out (025 FR-067)
/// after the six counts of version 1, which this node still reads.
pub const COUNTERS_VERSION: u8 = 2;

/// The counters of version 1: six counts an operator, without the files ruled out.
const COUNTERS_VERSION_SIX: u8 = 1;

/// The most operators the counters of one fragment carry: a fragment runs a chain of five at most and a partition
/// one; more is not counters this node wrote.
pub const MOST_OPERATORS: usize = 64;

/// The counters a fragment or a partition sends its coordinator.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteCounters {
    /// What each of its operators did, by its number, summed over the pieces it read.
    pub operators: Vec<OperatorStats>,
    /// The most bytes its memory account held at once.
    pub memory_peak: u64,
}

impl RemoteCounters {
    /// Adds what the operators of one piece did, by their number.
    pub fn add(&mut self, operators: &[OperatorStats]) {
        if self.operators.len() < operators.len() {
            self.operators.resize(operators.len(), OperatorStats::default());
        }
        for (sum, done) in self.operators.iter_mut().zip(operators) {
            *sum = sum.plus(done);
        }
    }

    /// Keeps `bytes` as the peak of its memory when it is above the one kept.
    pub fn held(&mut self, bytes: u64) {
        self.memory_peak = self.memory_peak.max(bytes);
    }

    /// The counters as the bytes of `SqlEnd`: the version, the number of operators, the six counts of each operator
    /// and the peak of memory, each a varint.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(2 + self.operators.len() * 8 + 4);
        out.push(COUNTERS_VERSION);
        varint(&mut out, self.operators.len() as u64);
        for op in &self.operators {
            for value in [
                op.rows,
                op.batches,
                op.steps,
                op.time_micros,
                op.spilled_bytes,
                op.blocks_pruned,
                op.files_pruned,
            ] {
                varint(&mut out, value);
            }
        }
        varint(&mut out, self.memory_peak);
        out
    }

    /// The counters of the bytes of a `SqlEnd`; `None` when there are none (an older peer), when their version is
    /// not this node's or when they do not read whole.
    pub fn decode(bytes: &[u8]) -> Option<RemoteCounters> {
        let (&version, mut rest) = bytes.split_first()?;
        let counts = match version {
            COUNTERS_VERSION => 7,
            COUNTERS_VERSION_SIX => 6,
            _ => return None,
        };
        let operators = usize::try_from(read_varint(&mut rest)?).ok()?;
        if operators > MOST_OPERATORS {
            return None;
        }
        let mut out = RemoteCounters { operators: Vec::with_capacity(operators), memory_peak: 0 };
        for _ in 0..operators {
            let mut values = [0_u64; 7];
            for value in values.iter_mut().take(counts) {
                *value = read_varint(&mut rest)?;
            }
            let [rows, batches, steps, time_micros, spilled_bytes, blocks_pruned, files_pruned] =
                values;
            out.operators.push(OperatorStats {
                rows,
                batches,
                steps,
                time_micros,
                spilled_bytes,
                blocks_pruned,
                files_pruned,
            });
        }
        out.memory_peak = read_varint(&mut rest)?;
        rest.is_empty().then_some(out)
    }
}

/// Appends `value` as a varint: seven bits a byte, the lowest first, the high bit set on every byte but the last.
fn varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// Reads a varint from the front of `bytes`; `None` when it does not end or passes 64 bits.
fn read_varint(bytes: &mut &[u8]) -> Option<u64> {
    let mut value: u64 = 0;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = bytes.split_first()?;
        *bytes = rest;
        let part = u64::from(byte & 0x7f);
        if shift == 63 && part > 1 {
            return None;
        }
        value |= part << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn some() -> RemoteCounters {
        RemoteCounters {
            operators: vec![
                OperatorStats {
                    rows: 3_000,
                    batches: 3,
                    steps: 9,
                    time_micros: 1_234,
                    spilled_bytes: 0,
                    blocks_pruned: 2,
                    files_pruned: 3,
                },
                OperatorStats {
                    rows: u64::MAX,
                    batches: 1,
                    steps: 1 << 40,
                    time_micros: 0,
                    spilled_bytes: 65_536,
                    blocks_pruned: 0,
                    files_pruned: 0,
                },
            ],
            memory_peak: 1 << 33,
        }
    }

    #[test]
    fn counters_read_back_as_they_were_written() {
        let counters = some();
        assert_eq!(RemoteCounters::decode(&counters.encode()), Some(counters));
        let none = RemoteCounters::default();
        assert_eq!(RemoteCounters::decode(&none.encode()), Some(none));
    }

    #[test]
    fn counters_of_the_version_before_the_files_read_back_without_them() {
        let mut counters = some();
        for op in &mut counters.operators {
            op.files_pruned = 0;
        }
        let mut six = vec![COUNTERS_VERSION_SIX];
        varint(&mut six, counters.operators.len() as u64);
        for op in &counters.operators {
            for value in
                [op.rows, op.batches, op.steps, op.time_micros, op.spilled_bytes, op.blocks_pruned]
            {
                varint(&mut six, value);
            }
        }
        varint(&mut six, counters.memory_peak);
        assert_eq!(RemoteCounters::decode(&six), Some(counters));
    }

    #[test]
    fn the_empty_counters_of_an_older_peer_are_none() {
        assert_eq!(RemoteCounters::decode(&[]), None);
    }

    #[test]
    fn counters_of_another_version_or_cut_short_or_with_bytes_left_are_none() {
        let mut bytes = some().encode();
        bytes[0] = COUNTERS_VERSION + 1;
        assert_eq!(RemoteCounters::decode(&bytes), None);
        let whole = some().encode();
        assert_eq!(RemoteCounters::decode(&whole[..whole.len() - 1]), None);
        let mut longer = whole.clone();
        longer.push(0);
        assert_eq!(RemoteCounters::decode(&longer), None);
        // More operators than a fragment runs.
        assert_eq!(RemoteCounters::decode(&[COUNTERS_VERSION, 0x7f]), None);
    }

    #[test]
    fn the_counters_of_pieces_add_up_by_operator_and_the_peak_is_the_highest() {
        let piece = |rows| OperatorStats { rows, batches: 1, steps: 2, ..OperatorStats::default() };
        let mut counters = RemoteCounters::default();
        counters.add(&[piece(10), piece(4)]);
        counters.add(&[piece(5)]);
        counters.held(700);
        counters.held(300);
        assert_eq!(counters.operators.len(), 2);
        assert_eq!(counters.operators[0].rows, 15);
        assert_eq!(counters.operators[0].steps, 4);
        assert_eq!(counters.operators[1].rows, 4);
        assert_eq!(counters.memory_peak, 700);
    }
}
