//! How many partitions the collections a node creates are spread over (003 FR-012, D-186).

use teseladb_keys::partition::MAX_PARTITIONS;

/// The variable that sets the partitions of the collections a node creates, for a diagnosis
/// run: a collection spread over fewer partitions has its reads by an index go to fewer ranges
/// and a write of several documents wait for fewer of them, and its aggregations fold fewer
/// ranges at once.
pub const NEW_PARTITIONS_ENV: &str = "TESELADB_NEW_PARTITIONS";

/// The cores of a node of `cores` that hold data ranges (007 FR-004): a node of eight or more
/// keeps its core 0 for Group 0 and the device log's writer.
#[must_use]
pub fn data_cores(cores: u8) -> u8 {
    let first = teseladb_meta::bootstrap::first_data_core(u16::from(cores));
    cores.saturating_sub(u8::try_from(first).unwrap_or(0))
}

/// The partitions of a collection a node of `cores` cores creates: as many as its cores with
/// data ranges, each partition's range on a core of its own, or the whole number from 1 to
/// [`MAX_PARTITIONS`] that `env`, the value of [`NEW_PARTITIONS_ENV`], gives. With a partition
/// for every core, a node of eight cores put two ranges of each collection on one of its seven
/// cores with data (002 run cal1-t).
#[must_use]
pub fn partitions_of_new(env: Option<&str>, cores: u8) -> u8 {
    env.and_then(|v| v.trim().parse::<u8>().ok())
        .filter(|n| (1..=MAX_PARTITIONS).contains(n))
        .unwrap_or(data_cores(cores).clamp(1, MAX_PARTITIONS))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_new_collection_has_a_partition_for_each_core_with_data_unless_a_run_says_how_many() {
        // A node of eight cores keeps core 0 without data ranges; a smaller one uses them all.
        assert_eq!(partitions_of_new(None, 8), 7);
        assert_eq!(partitions_of_new(None, 16), 15);
        assert_eq!(partitions_of_new(None, 4), 4);
        assert_eq!(partitions_of_new(Some(" 2 "), 8), 2);
        assert_eq!(partitions_of_new(Some("8"), 8), 8);
        assert_eq!(partitions_of_new(Some("1"), 8), 1);
        // A node of more cores than a collection may have partitions, or of none known.
        assert_eq!(partitions_of_new(None, u8::MAX), MAX_PARTITIONS);
        assert_eq!(partitions_of_new(None, 0), 1);
        // What is no whole number in its bounds leaves the node's own.
        let past = (u16::from(MAX_PARTITIONS) + 1).to_string();
        for bad in ["x", "0", "-1", "", past.as_str()] {
            assert_eq!(partitions_of_new(Some(bad), 8), 7, "{bad}");
        }
    }
}
