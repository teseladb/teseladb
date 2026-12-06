//! The memory of an inference thread (026 FR-123): a stub until T276.

use crate::tensor::JobMemory;

/// Statistics of an arena.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AllocatorStats {
    /// Reservations.
    pub num_allocs: u64,
    /// Bytes in use.
    pub bytes_in_use: usize,
    /// The most bytes in use.
    pub max_bytes_in_use: usize,
    /// The largest reservation.
    pub max_alloc_size: usize,
    /// The limit.
    pub bytes_limit: usize,
}

/// The memory of an inference thread.
pub struct Arena {
    memory: JobMemory,
}

impl Arena {
    /// An arena of `limit` bytes.
    #[must_use]
    pub fn new(limit: usize) -> Arena {
        Arena { memory: JobMemory::new(limit) }
    }

    /// The arena of one of `threads` threads.
    #[must_use]
    pub fn for_thread(_total: usize, _threads: usize) -> Arena {
        Arena::new(0)
    }

    /// The memory jobs reserve from.
    pub fn memory(&mut self) -> &mut JobMemory {
        &mut self.memory
    }

    /// Statistics.
    #[must_use]
    pub fn stats(&self) -> AllocatorStats {
        AllocatorStats::default()
    }

    /// Whether nothing is reserved.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        false
    }
}

#[cfg(test)]
#[path = "arena_tests.rs"]
mod tests;
