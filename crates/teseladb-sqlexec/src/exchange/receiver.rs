//! The receiver of one partition of an exchange.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlplan::common::Result;

use super::{BatchFrame, CreditFrame, END_OF_SENDER};
use crate::error;
use crate::operator::IoResult;
use crate::spill::{ReadStep, SpillCodec, SpillReader};

/// The frames of one chunk from one attempt, while the chunk is not whole.
#[derive(Debug, Default)]
struct Partial {
    next_seq: u32,
    batches: Vec<RecordBatch>,
}

#[derive(Debug)]
enum Chunk {
    Building(BTreeMap<u8, Partial>),
    Taken,
}

/// Receives the frames of the senders of one partition and hands whole chunks to its stage.
#[derive(Debug)]
pub struct ExchangeReceiver {
    exchange: u32,
    senders: u32,
    credit: u64,
    codec: SpillCodec,
    /// The credit each sender has left, and the bytes it used that the receiver has not given back yet.
    granted: Vec<u64>,
    owed: Vec<u64>,
    chunks: BTreeMap<(u32, u32), Chunk>,
    ended: BTreeSet<u32>,
    ready: VecDeque<RecordBatch>,
    paused: bool,
}

impl ExchangeReceiver {
    /// The receiver of exchange `exchange` from `senders` senders, granting each `credit` bytes, of batches with
    /// `schema`.
    pub fn try_new(exchange: u32, senders: u32, credit: u64, schema: SchemaRef) -> Result<Self> {
        Ok(Self {
            exchange,
            senders,
            credit,
            codec: SpillCodec::try_new(schema)?,
            granted: vec![credit; senders as usize],
            owed: vec![0; senders as usize],
            chunks: BTreeMap::new(),
            ended: BTreeSet::new(),
            ready: VecDeque::new(),
            paused: false,
        })
    }

    /// The credit the receiver opens the exchange with, for each sender.
    pub fn initial_credit(&self) -> u64 {
        self.credit
    }

    /// The stage is over its memory limit and cannot spill faster: no credit goes back while `paused`.
    pub fn pause(&mut self, paused: bool) {
        self.paused = paused;
    }

    fn decode(&self, bytes: &[u8]) -> Result<Option<RecordBatch>> {
        if bytes.is_empty() {
            return Ok(None);
        }
        let mut reader = SpillReader::new(crate::operator::SpillFile(0), 1);
        // A frame holds whole rows: the reader of one chunk gives them all.
        let _ = reader.advance(&self.codec, None)?;
        match reader.advance(&self.codec, Some(IoResult::Bytes(bytes.to_vec())))? {
            ReadStep::Batch(batch) => Ok(batch),
            _ => Err(error::internal("a frame of an exchange does not hold whole rows")),
        }
    }

    /// Takes a frame.
    pub fn receive(&mut self, frame: BatchFrame) -> Result<()> {
        let sender = frame.sender as usize;
        if frame.exchange != self.exchange || sender >= self.granted.len() {
            return Err(error::internal(format!(
                "a frame of exchange {} from sender {} reached exchange {}",
                frame.exchange, frame.sender, self.exchange
            )));
        }
        let len = frame.bytes.len() as u64;
        if len > self.granted[sender] {
            return Err(error::internal(format!(
                "sender {} sent {len} bytes over the {} bytes of its credit",
                frame.sender, self.granted[sender]
            )));
        }
        self.granted[sender] -= len;
        // The batch is kept below, in memory, or dropped: either way its credit can go back.
        self.owed[sender] += len;
        if frame.chunk == END_OF_SENDER {
            if frame.last_of_sender {
                self.ended.insert(frame.sender);
            }
            return Ok(());
        }
        let decoded = self.decode(&frame.bytes)?;
        let state = self
            .chunks
            .entry((frame.sender, frame.chunk))
            .or_insert_with(|| Chunk::Building(BTreeMap::new()));
        let Chunk::Building(attempts) = state else {
            // The chunk was taken from another attempt: this frame is dropped.
            return Ok(());
        };
        let partial = attempts.entry(frame.attempt).or_default();
        if frame.seq != partial.next_seq {
            return Err(error::internal(format!(
                "frame {} of chunk {} of sender {} (attempt {}) came where frame {} was due",
                frame.seq, frame.chunk, frame.sender, frame.attempt, partial.next_seq
            )));
        }
        partial.next_seq += 1;
        partial.batches.extend(decoded);
        if frame.last_of_chunk {
            let whole =
                attempts.remove(&frame.attempt).map(|partial| partial.batches).unwrap_or_default();
            self.ready.extend(whole);
            *state = Chunk::Taken;
        }
        Ok(())
    }

    /// The credits to send back now.
    pub fn credits(&mut self) -> Vec<CreditFrame> {
        if self.paused {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (sender, owed) in self.owed.iter_mut().enumerate() {
            if *owed > 0 {
                let bytes = (*owed).min(u64::from(u32::MAX));
                *owed -= bytes;
                self.granted[sender] += bytes;
                out.push(CreditFrame {
                    exchange: self.exchange,
                    sender: sender as u32,
                    bytes: bytes as u32,
                });
            }
        }
        out
    }

    /// Attempt `attempt` of `sender` ended (`SqlEnd`): its chunks not whole are dropped.
    pub fn end_attempt(&mut self, sender: u32, attempt: u8) {
        for ((from, _), chunk) in self.chunks.iter_mut() {
            if *from == sender
                && let Chunk::Building(attempts) = chunk
            {
                attempts.remove(&attempt);
            }
        }
    }

    /// The next batch of a whole chunk, for the stage.
    pub fn take_batch(&mut self) -> Option<RecordBatch> {
        self.ready.pop_front()
    }

    /// Whether every sender ended and every batch was taken.
    pub fn is_finished(&self) -> bool {
        self.ended.len() == self.senders as usize && self.ready.is_empty()
    }
}
