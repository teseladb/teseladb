//! The exchange between stages (025 FR-036, FR-046, FR-047, FR-055, `contracts/exchange-frames.md`), as two state
//! machines without I/O: the sender of a fragment or a stage and the receiver of one partition of the next stage.
//! Whoever drives them carries their frames, between cores by the engine's queues and between nodes by the port
//! between nodes.
//!
//! - A batch crosses the frontier as bytes and the receiver builds it again in its own memory: no batch is freed
//!   on a shard that did not reserve it. The bytes are units of rows, each after its length: the buffers of the
//!   columns of a run of rows as they are (`crate::spill`), which the receiver checks as it builds its arrays. A unit
//!   is not cut: the sender makes them to fit a frame, and where these lines say a row they mean a unit.
//! - The sender sends to the partition of the hash of the key, with the statement's seed, to every partition
//!   (broadcast) or to the coordinator (gather). It sends no byte over the credit its receiver granted; a batch over
//!   the credit waits in it, and while one waits it asks its fragment for no more chunks.
//! - The receiver gives back the credit of a batch when it keeps it, and none while its stage is over its memory
//!   limit. Bytes over the credit end the statement.
//! - A chunk reaches the stage only once whole; the receiver takes each chunk once, from the attempt that completes
//!   it first, and drops the rest; the sequence of the frames of a chunk is consecutive, and a gap ends the statement.

mod receiver;
mod sender;

pub use receiver::{ExchangeReceiver, MAX_EMPTY_OPENINGS};
pub use sender::ExchangeSender;

/// The number of the chunk of the frame that says a sender ended.
pub const END_OF_SENDER: u32 = u32::MAX;

/// The attempts of a sender, numbered from 1: the coordinator runs a fragment at most this many times. A frame of
/// attempt 0 or of a higher one ends the statement: each attempt starts with the whole credit, so an attempt number
/// the coordinator never ran would let a sender go past the credit its receiver granted.
pub const MAX_ATTEMPTS: u8 = 3;

/// How a sender spreads its rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Partitioning {
    /// To the partition of the hash of these columns.
    Hash {
        /// The columns of the key.
        keys: Vec<usize>,
    },
    /// The build side of a null-aware anti join (`NOT IN`) spread by key: each row to the partition of the hash of
    /// these columns, except a row with a null key and the first row of every batch, which go to every partition.
    /// So every partition sees a null key when any sender has one and some row when any sender has one, and agrees
    /// with the others on the two facts `NOT IN` needs of the whole build side; a copy of a build row in another
    /// partition than its key's meets no probe row of its key there, so an anti join gives the same rows.
    HashNullAware {
        /// The columns of the key.
        keys: Vec<usize>,
    },
    /// To every partition.
    Broadcast,
    /// To the one partition, the coordinator.
    Gather,
    /// Every row to the partition `partition` of all of them, which still get the marks of its chunks and its end:
    /// the probe side of a join with a broadcast build side, to the partition on its own core.
    To {
        /// The partition, by its place.
        partition: usize,
    },
}

/// A batch of an exchange: the frame `SqlBatch` without its header of the port. Its rows are bytes of its own, as
/// a sender writes them, or bytes that whoever carries the frame keeps (`B`): a receiver reads them where they
/// are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchFrame<B = Vec<u8>> {
    /// The exchange.
    pub exchange: u32,
    /// The sender.
    pub sender: u32,
    /// The attempt of the sender, from 1.
    pub attempt: u8,
    /// The chunk the rows come from, or [`END_OF_SENDER`].
    pub chunk: u32,
    /// The place of the frame among those of its chunk to its partition, from 0.
    pub seq: u32,
    /// The last frame of its chunk to its partition.
    pub last_of_chunk: bool,
    /// The last frame of its sender to its partition.
    pub last_of_sender: bool,
    /// The rows, as whole units of them, each with its length; empty for a mark.
    pub bytes: B,
}

impl<B> BatchFrame<B> {
    /// The same frame with `bytes` as its rows.
    pub fn with_bytes<C>(self, bytes: C) -> BatchFrame<C> {
        BatchFrame {
            exchange: self.exchange,
            sender: self.sender,
            attempt: self.attempt,
            chunk: self.chunk,
            seq: self.seq,
            last_of_chunk: self.last_of_chunk,
            last_of_sender: self.last_of_sender,
            bytes,
        }
    }
}

/// The credit a receiver grants a sender: the frame `SqlCredit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CreditFrame {
    /// The exchange.
    pub exchange: u32,
    /// The sender.
    pub sender: u32,
    /// The attempt of the sender it is for: each attempt has its own credit, so the bytes of an attempt that was
    /// replaced never count for the next.
    pub attempt: u8,
    /// The bytes granted.
    pub bytes: u32,
}
