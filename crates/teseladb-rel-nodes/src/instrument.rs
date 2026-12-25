//! What a plan did when it ran, for `EXPLAIN ANALYZE`. The planner (034) sets [`Measure`] in its slot before
//! `Pipeline::execute`, runs the plan and reads [`Report`] with `Execution::report` once it finished. Translated from
//! executor/instrument.h and executor/instrument_node.h of the reference (see NOTICE).

use teseladb_rel_core::usage::Usage;
use teseladb_rel_core::{HashMap, Oid};

/// What to measure in the next plan, in a slot. `Pipeline::execute` takes it, so that what the plan runs is not measured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Measure {
    /// Whether to count at all.
    pub on: bool,
    /// Whether to take the time.
    pub time: bool,
    /// Whether to count the blocks and the records of the log.
    pub usage: bool,
}

/// What a plan did.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// Its nodes by their `plan_node_id`. The ones left out before running are not here.
    pub nodes: HashMap<i32, NodeReport>,
    /// The triggers that ran.
    pub triggers: Vec<TriggerReport>,
}

/// What a node did. The times are microseconds and all the numbers are of all the times it ran.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NodeReport {
    /// How many times it ran; 0 when it never did.
    pub loops: u64,
    /// The rows it gave.
    pub rows: u64,
    /// The time until the first row.
    pub startup: u64,
    /// The time until the last one.
    pub total: u64,
    /// What it and its children read and wrote.
    pub usage: Usage,
    /// What is of its kind. When there were workers, `second` and `searches` are of all and the detail of the session alone.
    pub facts: Facts,
    /// What each worker did, by its number; empty when none ran the node. It is already in the numbers above.
    pub workers: Vec<NodeReport>,
}

/// What a node knows of itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// The rows its conditions left out: those of the scan or of the join, and the others.
    pub filtered: [u64; 2],
    /// Another count of rows: the ones read from the table by a scan of an index alone, and those whose key was there.
    pub second: u64,
    /// How many times an index was searched.
    pub searches: u64,
    /// The plans of an `Append` or the tables of a `ModifyTable` that were not left out before running, by their place.
    /// None of a `ModifyTable` when all were, though it opens the first one.
    pub kept: Option<Vec<usize>>,
    /// What only some nodes have.
    pub detail: Detail,
}

/// What is of a kind of node. The sizes are bytes.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Detail {
    /// Nothing.
    #[default]
    None,
    /// A sort that ended.
    Sort(SortReport),
    /// The groups sorted by all the columns, and those by the ones that were not in order.
    IncrementalSort(SortGroups, SortGroups),
    /// The table of a join.
    Hash(HashReport),
    /// The rows kept for some parameters.
    Memoize(MemoizeReport),
    /// The groups kept in a table.
    Agg(AggReport),
    /// The rows kept to be read again.
    Storage(Space),
    /// The blocks of the table read by a bitmap: exactly some rows of them, and whole.
    Blocks(u64, u64),
    /// The workers a `Gather` or a `GatherMerge` had.
    Launched(u64),
    /// The rows a `MERGE` added, changed and deleted.
    Merge(u64, u64, u64),
}

/// How much something took, and whether it was in a file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Space {
    /// Whether it went to a file.
    pub on_disk: bool,
    /// The bytes.
    pub bytes: u64,
}

/// How rows were sorted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SortMethod {
    /// Only the first rows were kept.
    TopN,
    /// In memory.
    Quick,
    /// In a file, read in order from it.
    External,
    /// In several parts of a file, merged as they were read.
    ExternalMerge,
}

impl SortMethod {
    /// Its name.
    pub fn name(self) -> &'static str {
        match self {
            SortMethod::TopN => "top-N heapsort",
            SortMethod::Quick => "quicksort",
            SortMethod::External => "external sort",
            SortMethod::ExternalMerge => "external merge",
        }
    }
}

/// A sort.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortReport {
    /// How.
    pub method: SortMethod,
    /// What it took.
    pub space: Space,
}

/// Several sorts of the same kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SortGroups {
    /// How many.
    pub count: u64,
    /// The ways they were sorted, without repetitions and in their order.
    pub methods: Vec<SortMethod>,
    /// The most memory one took and that of all.
    pub memory: (u64, u64),
    /// The same in files.
    pub disk: (u64, u64),
}

impl SortGroups {
    /// Adds a sort.
    pub fn add(&mut self, sort: SortReport) {
        self.count += 1;
        if let Err(at) = self.methods.binary_search(&sort.method) {
            self.methods.insert(at, sort.method);
        }
        let of = if sort.space.on_disk { &mut self.disk } else { &mut self.memory };
        *of = (of.0.max(sort.space.bytes), of.1 + sort.space.bytes);
    }
}

/// The table of a join.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HashReport {
    /// The buckets.
    pub buckets: u64,
    /// The buckets it was made with.
    pub first_buckets: u64,
    /// The batches.
    pub batches: u64,
    /// The batches it was made with.
    pub first_batches: u64,
    /// The most memory it took.
    pub peak: u64,
}

impl HashReport {
    /// The greatest numbers of two tables.
    #[must_use]
    pub fn most(self, other: HashReport) -> HashReport {
        HashReport {
            buckets: self.buckets.max(other.buckets),
            first_buckets: self.first_buckets.max(other.first_buckets),
            batches: self.batches.max(other.batches),
            first_batches: self.first_batches.max(other.first_batches),
            peak: self.peak.max(other.peak),
        }
    }
}

/// The rows kept for some parameters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoizeReport {
    /// The times the rows were there.
    pub hits: u64,
    /// The times they were not.
    pub misses: u64,
    /// The entries taken out to make room.
    pub evictions: u64,
    /// How many times the rows of an entry did not fit.
    pub overflows: u64,
    /// The most memory it took.
    pub peak: u64,
}

/// The groups kept in a table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AggReport {
    /// The parts the planner thought the rows would need; 0 when they fit.
    pub planned: u64,
    /// How many times the table was filled.
    pub batches: u64,
    /// The most memory it took.
    pub peak: u64,
    /// The most bytes its files had.
    pub disk: u64,
}

/// What a trigger did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggerReport {
    /// Its table.
    pub relation: Oid,
    /// Its name.
    pub name: String,
    /// Its constraint, if it is of one.
    pub constraint: Oid,
    /// How long it took.
    pub time: u64,
    /// How many times it ran.
    pub calls: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sorts_of_a_kind_are_added() {
        let sort = |method, on_disk, bytes| SortReport { method, space: Space { on_disk, bytes } };
        let mut groups = SortGroups::default();
        groups.add(sort(SortMethod::Quick, false, 5));
        groups.add(sort(SortMethod::TopN, false, 7));
        groups.add(sort(SortMethod::Quick, false, 3));
        groups.add(sort(SortMethod::ExternalMerge, true, 9));
        let methods = vec![SortMethod::TopN, SortMethod::Quick, SortMethod::ExternalMerge];
        assert_eq!(groups, SortGroups { count: 4, methods, memory: (7, 15), disk: (9, 9) });
    }
}
