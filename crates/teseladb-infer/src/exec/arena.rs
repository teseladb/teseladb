// Origin: 6856f5b46b1b9ea03489780a150e69b9a1bfb13524dd70bdbefd6488718299ac
// Origin: 5c7cbb4459beb7db57eb38ff022b94e656cce407fa6287493c28e93ebb1ed6f5
// Origin: 63d7a9e13ae02d81e90d31c2ac76a38fec95c6911075f8166e114d0ad70b132c
// Origin: d3ceb5ee85b7e51179ee3c271efb38a87bbe80d836f971655fec8abcc86dbde7
//! The memory of an inference thread (026 FR-123, `contracts/graph-runtime.md`, «Ejecución»), from the original's
//! arena (`bfc_arena.cc`), its statistics (`allocator_stats.h`) and its allocator over a memory pattern
//! (`tensor_allocator_with_mem_pattern.h`).
//!
//! Each inference thread has its arena: `--inference-memory-bytes` split between the threads ([`Arena::for_thread`]).
//! Its jobs run one after another and reserve every value and every temporary buffer of a kernel from it
//! ([`Arena::memory`]), and give each one back when it dies, so that the arena is idle between two jobs
//! ([`Arena::is_idle`]). A reservation past the limit fails and leaves the arena as it was, as the original's
//! `Available memory of … is smaller than requested bytes of …`.
//!
//! The original's arena also places the buffers in regions it takes from the system and splits and merges them (bins,
//! chunks, growth and shrinking); here a buffer is the tensor's own allocation, and the arena counts its bytes against
//! the limit, which is what bounds the memory of the node. The pattern of a batch is checked against the limit before
//! the first node runs ([`Arena::fits`]), as the original's allocator over a pattern reserves it in one block.

use crate::tensor::{JobMemory, TensorError};

/// The original's `AllocatorStats`, for the memory of a thread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AllocatorStats {
    /// Reservations of one byte or more.
    pub num_allocs: u64,
    /// Bytes reserved now.
    pub bytes_in_use: usize,
    /// The most bytes reserved at once.
    pub max_bytes_in_use: usize,
    /// The largest reservation.
    pub max_alloc_size: usize,
    /// The limit of the arena.
    pub bytes_limit: usize,
}

/// The memory of an inference thread.
#[derive(Debug)]
pub struct Arena {
    memory: JobMemory,
}

impl Arena {
    /// An arena of `limit` bytes.
    #[must_use]
    pub fn new(limit: usize) -> Arena {
        Arena { memory: JobMemory::new(limit) }
    }

    /// The arena of one of `threads` inference threads that share `total` bytes (`--inference-memory-bytes`) in
    /// equal parts; one thread for 0.
    #[must_use]
    pub fn for_thread(total: usize, threads: usize) -> Arena {
        Arena::new(total / threads.max(1))
    }

    /// The memory the jobs of the thread reserve their values and buffers from.
    pub fn memory(&mut self) -> &mut JobMemory {
        &mut self.memory
    }

    /// Whether `bytes` fit in what is left, without reserving them.
    ///
    /// # Errors
    ///
    /// [`TensorError::OutOfMemory`] when they do not.
    pub fn fits(&self, bytes: usize) -> Result<(), TensorError> {
        self.memory.check(bytes)
    }

    /// Bytes left.
    #[must_use]
    pub fn available(&self) -> usize {
        self.memory.available()
    }

    /// The statistics of the arena.
    #[must_use]
    pub fn stats(&self) -> AllocatorStats {
        AllocatorStats {
            num_allocs: self.memory.allocations(),
            bytes_in_use: self.memory.used(),
            max_bytes_in_use: self.memory.peak(),
            max_alloc_size: self.memory.largest(),
            bytes_limit: self.memory.limit(),
        }
    }

    /// Whether nothing is reserved: the state of the arena between two jobs.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.memory.used() == 0
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
#[path = "arena_tests.rs"]
mod tests;
