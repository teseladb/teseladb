//! What a session has read and written since it started. Whoever reads or writes adds to it, and whoever wants to know what a
//! statement did takes the difference between before and after.

/// The counters, in a slot of the session. The times are microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// The blocks of the tables.
    pub shared: BlockUsage,
    /// The blocks of the temporary tables.
    pub local: BlockUsage,
    /// The blocks of the files of a statement.
    pub temporary: BlockUsage,
    /// The records of the log.
    pub log_records: u64,
    /// The whole blocks in the log.
    pub log_images: u64,
    /// The bytes of the log.
    pub log_bytes: u64,
    /// How many times a write waited because the buffers of the log were full.
    pub log_full: u64,
}

/// The blocks of a kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlockUsage {
    /// Those found in memory.
    pub hit: u64,
    /// Those read.
    pub read: u64,
    /// Those changed.
    pub dirtied: u64,
    /// Those written.
    pub written: u64,
    /// How long the reads took.
    pub read_time: u64,
    /// How long the writes took.
    pub write_time: u64,
}

impl BlockUsage {
    fn with(self, other: BlockUsage, op: fn(u64, u64) -> u64) -> BlockUsage {
        BlockUsage {
            hit: op(self.hit, other.hit),
            read: op(self.read, other.read),
            dirtied: op(self.dirtied, other.dirtied),
            written: op(self.written, other.written),
            read_time: op(self.read_time, other.read_time),
            write_time: op(self.write_time, other.write_time),
        }
    }
}

impl Usage {
    fn with(self, other: Usage, op: fn(u64, u64) -> u64) -> Usage {
        Usage {
            shared: self.shared.with(other.shared, op),
            local: self.local.with(other.local, op),
            temporary: self.temporary.with(other.temporary, op),
            log_records: op(self.log_records, other.log_records),
            log_images: op(self.log_images, other.log_images),
            log_bytes: op(self.log_bytes, other.log_bytes),
            log_full: op(self.log_full, other.log_full),
        }
    }

    /// Both together.
    #[must_use]
    pub fn plus(self, other: Usage) -> Usage {
        self.with(other, u64::wrapping_add)
    }

    /// What was done since an earlier moment.
    #[must_use]
    pub fn since(self, before: Usage) -> Usage {
        self.with(before, u64::wrapping_sub)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_difference_is_what_was_added() {
        let some =
            |n| BlockUsage { hit: n, read: n + 1, read_time: 2 * n, ..BlockUsage::default() };
        let before = Usage { shared: some(3), log_bytes: 10, ..Usage::default() };
        let more = Usage { shared: some(5), temporary: some(1), log_full: 2, ..Usage::default() };
        assert_eq!(before.plus(more).since(before), more);
    }
}
