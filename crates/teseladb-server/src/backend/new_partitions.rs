//! How many partitions the collections a node creates are spread over (003 FR-012, D-186).

use teseladb_keys::partition::MAX_PARTITIONS;

/// The variable that sets the partitions of the collections a node creates, for a diagnosis
/// run: a collection spread over fewer partitions has its reads by an index go to fewer ranges
/// and a write of several documents wait for fewer of them, and its aggregations fold fewer
/// ranges at once.
pub const NEW_PARTITIONS_ENV: &str = "TESELADB_NEW_PARTITIONS";

/// The partitions of a collection a node of `cores` cores creates: as many as its cores, or the
/// whole number from 1 to [`MAX_PARTITIONS`] that `env`, the value of [`NEW_PARTITIONS_ENV`],
/// gives.
#[must_use]
pub fn partitions_of_new(env: Option<&str>, cores: u8) -> u8 {
    env.and_then(|v| v.trim().parse::<u8>().ok())
        .filter(|n| (1..=MAX_PARTITIONS).contains(n))
        .unwrap_or(cores.clamp(1, MAX_PARTITIONS))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_new_collection_has_a_partition_for_each_core_unless_a_run_says_how_many() {
        assert_eq!(partitions_of_new(None, 8), 8);
        assert_eq!(partitions_of_new(Some(" 2 "), 8), 2);
        assert_eq!(partitions_of_new(Some("1"), 8), 1);
        // A node of more cores than a collection may have partitions, or of none known.
        assert_eq!(partitions_of_new(None, u8::MAX), MAX_PARTITIONS);
        assert_eq!(partitions_of_new(None, 0), 1);
        // What is no whole number in its bounds leaves the node's own.
        let past = (u16::from(MAX_PARTITIONS) + 1).to_string();
        for bad in ["x", "0", "-1", "", past.as_str()] {
            assert_eq!(partitions_of_new(Some(bad), 8), 8, "{bad}");
        }
    }
}
