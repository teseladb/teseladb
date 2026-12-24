//! The groups of an aggregation that do not fit in memory: their rows go to files by their hash, to be read again one file
//! at a time. Translated from executor/nodeAgg.c and lib/hyperloglog.c of the reference (see NOTICE).

use teseladb_rel_core::{Session, SqlResult};

use super::table::murmur;
use crate::rows::{Reader, RowFile, hash_mem};
use crate::state::{Slot, SlotData};

/// The bytes read and written at a time.
const BLOCK: usize = 8192;
/// How many more partitions than the memory would need, and the limits of their number.
const PARTITION_FACTOR: f64 = 1.5;
const MIN_PARTITIONS: f64 = 4.0;
const MAX_PARTITIONS: f64 = 1024.0;
/// The bits of a hash that say its register.
const REGISTER_BITS: u32 = 5;
const REGISTERS: usize = 1 << REGISTER_BITS;
/// The constant of the estimate for 32 registers.
const ALPHA: f64 = 0.697;

/// How much an aggregation can keep.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub memory: usize,
    pub groups: u64,
    /// The parts the rows are expected to need; 0 when they fit.
    pub partitions: u64,
}

impl Limits {
    /// The limits for about `groups` groups of `entry` bytes, of whose hash some bits were used.
    pub fn new(s: &Session, entry: f64, groups: f64, used_bits: u32) -> Limits {
        let limit = hash_mem(s);
        if groups * entry <= limit as f64 {
            let groups = (limit as f64 / entry) as u64;
            return Limits { memory: limit, groups, partitions: 0 };
        }
        let partitions = 1 << partition_bits(s, groups, entry, used_bits);
        let files = BLOCK + BLOCK * partitions;
        let memory = if limit > 4 * files { limit - files } else { (limit as f64 * 0.75) as usize };
        let fits = (memory as f64 / entry) as u64;
        let groups = if memory as f64 > entry { fits } else { 1 };
        Limits { memory, groups, partitions: partitions as u64 }
    }
}

/// The bits of the number of partitions.
fn partition_bits(s: &Session, groups: f64, entry: f64, used_bits: u32) -> u32 {
    let limit = hash_mem(s) as f64;
    let most = (limit * 0.25 - BLOCK as f64) / BLOCK as f64;
    let wanted = 1.0 + PARTITION_FACTOR * groups * entry / limit;
    let count = wanted.min(most).clamp(MIN_PARTITIONS, MAX_PARTITIONS) as u32;
    let bits = count.next_power_of_two().trailing_zeros();
    if bits + used_bits >= 32 { 32 - used_bits } else { bits }
}

/// About how many different hashes there are.
#[derive(Clone)]
struct Cardinality([u8; REGISTERS]);

impl Cardinality {
    fn add(&mut self, hash: u32) {
        let rest = hash << REGISTER_BITS;
        let count = (rest.leading_zeros() + 1).min(33 - REGISTER_BITS) as u8;
        let register = &mut self.0[(hash >> (32 - REGISTER_BITS)) as usize];
        *register = count.max(*register);
    }

    fn estimate(&self) -> f64 {
        const ALL: f64 = 4_294_967_296.0;
        let count = REGISTERS as f64;
        let sum: f64 = self.0.iter().map(|r| 0.5f64.powi(i32::from(*r))).sum();
        let result = ALPHA * count * count / sum;
        if result <= 2.5 * count {
            let zeros = self.0.iter().filter(|r| **r == 0).count();
            if zeros > 0 { count * (count / zeros as f64).ln() } else { result }
        } else if result > ALL / 30.0 {
            -ALL * (1.0 - result / ALL).ln()
        } else {
            result
        }
    }
}

struct Partition {
    file: RowFile,
    rows: u64,
    groups: Cardinality,
}

/// The files rows go to, by the next bits of their hash.
pub(crate) struct GroupSpill {
    partitions: Vec<Partition>,
    used_bits: u32,
}

/// The rows of a file, whose groups are the ones of no other.
pub(crate) struct Batch {
    /// Which of the tables of the aggregation they are for.
    pub set: usize,
    pub used_bits: u32,
    /// About how many groups they have.
    pub groups: f64,
    file: RowFile,
    reader: Reader,
}

impl GroupSpill {
    pub fn new(s: &mut Session, used_bits: u32, groups: f64, entry: f64) -> SqlResult<GroupSpill> {
        let bits = partition_bits(s, groups, entry, used_bits);
        let mut partitions = Vec::with_capacity(1 << bits);
        for _ in 0..1usize << bits {
            let file = RowFile::new(s, BLOCK)?;
            partitions.push(Partition { file, rows: 0, groups: Cardinality([0; REGISTERS]) });
        }
        Ok(GroupSpill { partitions, used_bits: used_bits + bits })
    }

    pub fn push(&mut self, s: &mut Session, hash: u32, row: &SlotData) -> SqlResult<()> {
        let bits = self.partitions.len().trailing_zeros();
        let shift = 32 - self.used_bits;
        let number = (u64::from(hash) >> shift) as usize & ((1 << bits) - 1);
        let partition = &mut self.partitions[number];
        partition.rows += 1;
        // The bits all the hashes of the partition share would make the estimate worse.
        partition.groups.add(murmur(hash.wrapping_add(0x9e37_79b9)));
        partition.file.push(s, hash, row)
    }

    /// Ends the files and adds those with rows to the list.
    pub fn finish(self, s: &mut Session, set: usize, batches: &mut Vec<Batch>) -> SqlResult<()> {
        for mut partition in self.partitions {
            if partition.rows > 0 {
                partition.file.finish(s)?;
                let (groups, reader) = (partition.groups.estimate(), Reader::default());
                let used_bits = self.used_bits;
                batches.push(Batch { set, used_bits, groups, file: partition.file, reader });
            }
        }
        Ok(())
    }
}

impl Batch {
    pub fn bytes(&self) -> u64 {
        self.file.bytes()
    }

    pub fn next(&mut self, s: &mut Session) -> SqlResult<Option<(u32, Slot)>> {
        self.file.read(s, &mut self.reader)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_estimate_is_near() {
        for count in [1u32, 10, 100, 5000, 200_000] {
            let mut groups = Cardinality([0; REGISTERS]);
            for n in (0..count).chain(0..count) {
                groups.add(murmur(n.wrapping_add(1)));
            }
            let estimate = groups.estimate();
            let count = f64::from(count);
            assert!((count * 0.5..count * 1.6).contains(&estimate), "{count} as {estimate}");
        }
    }
}
