//! The receiver of one partition of an exchange.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlplan::common::Result;

use super::sender::is_one_row;
use super::{BatchFrame, CreditFrame, END_OF_SENDER, MAX_ATTEMPTS};
use crate::error;
use crate::operator::IoResult;
use crate::spill::{ReadStep, SpillCodec, SpillReader};

/// The chunks one sender may open with a frame without rows that does not also close it (a frame of a chunk whose
/// first rows come next, which no sender of this exchange writes: its marks close the chunks they open). Such frames
/// cost no credit, so without this bound a sender could grow the table of chunks frame by frame.
pub const MAX_EMPTY_OPENINGS: u32 = 1 << 16;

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
    /// The first sender's number: the senders are `first_sender..first_sender + senders`.
    first_sender: u32,
    senders: u32,
    credit: u64,
    codec: SpillCodec,
    /// The credit each attempt of each sender has left, and the bytes it used that the receiver has not given back
    /// yet. Every attempt starts with the whole credit.
    granted: BTreeMap<(u32, u8), u64>,
    owed: BTreeMap<(u32, u8), u64>,
    /// Attempts that ended: their credit does not come back.
    ended_attempts: BTreeSet<(u32, u8)>,
    chunks: BTreeMap<(u32, u32), Chunk>,
    /// The chunks each sender opened with a frame without rows ([`MAX_EMPTY_OPENINGS`]).
    empty_opened: BTreeMap<u32, u32>,
    /// The senders that ended, with the attempt that ended them.
    ended: BTreeMap<u32, u8>,
    ready: VecDeque<RecordBatch>,
    paused: bool,
}

impl ExchangeReceiver {
    /// The receiver of exchange `exchange` from `senders` senders, granting each `credit` bytes, of batches with
    /// `schema`.
    pub fn try_new(exchange: u32, senders: u32, credit: u64, schema: SchemaRef) -> Result<Self> {
        Ok(Self {
            exchange,
            first_sender: 0,
            senders,
            credit,
            codec: SpillCodec::try_new(schema)?,
            granted: BTreeMap::new(),
            owed: BTreeMap::new(),
            ended_attempts: BTreeSet::new(),
            chunks: BTreeMap::new(),
            empty_opened: BTreeMap::new(),
            ended: BTreeMap::new(),
            ready: VecDeque::new(),
            paused: false,
        })
    }

    /// The same receiver whose senders are numbered from `first`: the leaf fragments of a statement are numbered
    /// across its exchanges, and a sender's number is its fragment's.
    pub fn with_first_sender(mut self, first: u32) -> Self {
        self.first_sender = first;
        self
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
        // The bytes come from another node: each row is checked before the row decoders, which take it as theirs.
        self.codec.check_rows(bytes)?;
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
        let known = frame.sender.checked_sub(self.first_sender).is_some_and(|i| i < self.senders);
        if frame.exchange != self.exchange || !known {
            return Err(error::internal(format!(
                "a frame of exchange {} from sender {} reached exchange {}",
                frame.exchange, frame.sender, self.exchange
            )));
        }
        if frame.attempt == 0 || frame.attempt > MAX_ATTEMPTS {
            return Err(error::internal(format!(
                "a frame of sender {} names attempt {}, outside 1 to {MAX_ATTEMPTS}",
                frame.sender, frame.attempt
            )));
        }
        let ledger = (frame.sender, frame.attempt);
        if self.ended_attempts.contains(&ledger) {
            // A late frame of an attempt that was replaced: the next attempt sends its rows again.
            return Ok(());
        }
        if self.ended.get(&frame.sender) == Some(&frame.attempt) {
            // The attempt that said its sender ended sends nothing after that: a duplicated or reordered frame.
            return Err(error::internal(format!(
                "a frame of sender {} (attempt {}) came after its end",
                frame.sender, frame.attempt
            )));
        }
        let len = frame.bytes.len() as u64;
        let granted = self.granted.entry(ledger).or_insert(self.credit);
        // One row larger than the whole credit comes when the sender holds all of it, and takes all of it.
        let whole_row = len > self.credit && *granted == self.credit && is_one_row(&frame.bytes);
        if len > *granted && !whole_row {
            return Err(error::internal(format!(
                "sender {} (attempt {}) sent {len} bytes over the {} bytes of its credit",
                frame.sender, frame.attempt, granted
            )));
        }
        let used = len.min(*granted);
        *granted -= used;
        // The batch is kept below, in memory, or dropped: either way its credit can go back.
        *self.owed.entry(ledger).or_insert(0) += used;
        if frame.chunk == END_OF_SENDER {
            if !frame.last_of_sender {
                return Err(error::internal(format!(
                    "sender {} (attempt {}) marked the end of its chunks without ending",
                    frame.sender, frame.attempt
                )));
            }
            // Every chunk of the attempt ended before its sender did: a chunk it left half sent lost its last
            // frames, and its rows would be missing without a word.
            let attempt = frame.attempt;
            let half_sent = |chunk: &Chunk| match chunk {
                Chunk::Building(attempts) => attempts.contains_key(&attempt),
                Chunk::Taken => false,
            };
            let half = self
                .chunks
                .range((frame.sender, 0)..=(frame.sender, u32::MAX))
                .find(|(_, chunk)| half_sent(chunk));
            if let Some((&(_, chunk), _)) = half {
                return Err(error::internal(format!(
                    "sender {} (attempt {}) ended with chunk {chunk} not whole",
                    frame.sender, frame.attempt
                )));
            }
            self.ended.insert(frame.sender, frame.attempt);
            return Ok(());
        }
        let decoded = self.decode(&frame.bytes)?;
        let key = (frame.sender, frame.chunk);
        if decoded.is_none() && !self.chunks.contains_key(&key) {
            if frame.seq == 0 && frame.last_of_chunk {
                // A chunk with no row for this partition: there is nothing to keep, and every attempt reads the same
                // rows, so no attempt has rows of it for this partition either.
                return Ok(());
            }
            // A frame without rows opens a chunk: such frames cost no credit, so they count against a bound.
            let opened = self.empty_opened.entry(frame.sender).or_insert(0);
            if *opened >= MAX_EMPTY_OPENINGS {
                return Err(error::internal(format!(
                    "sender {} opened {MAX_EMPTY_OPENINGS} chunks with frames without rows",
                    frame.sender
                )));
            }
            *opened += 1;
        }
        let state = self.chunks.entry(key).or_insert_with(|| Chunk::Building(BTreeMap::new()));
        if cfg!(teseladb_bug = "sql_chunk_applied_twice") && matches!(state, Chunk::Taken) {
            // Faulty variant (025 T115): a chunk already taken from one attempt is built again from the next one,
            // so its rows come twice after a retry; the simulator's `sql-exchange` workload catches it.
            *state = Chunk::Building(BTreeMap::new());
        }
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
        // Faulty variant (025 T115): the receiver never gives back the credit of what it took, and its senders stall
        // once they spent the first; the simulator's `sql-exchange` workload catches it.
        if self.paused || cfg!(teseladb_bug = "sql_receiver_ignores_credit") {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (&(sender, attempt), owed) in self.owed.iter_mut() {
            if *owed > 0 && !self.ended_attempts.contains(&(sender, attempt)) {
                let bytes = (*owed).min(u64::from(u32::MAX));
                *owed -= bytes;
                *self.granted.entry((sender, attempt)).or_insert(0) += bytes;
                out.push(CreditFrame {
                    exchange: self.exchange,
                    sender,
                    attempt,
                    bytes: bytes as u32,
                });
            }
        }
        out
    }

    /// The coordinator ended the attempts of `sender` this receiver saw (`SqlEnd` of a fragment that runs again):
    /// their chunks not whole are dropped, their credit does not come back, and the next attempt gets the whole
    /// credit, with the frame that grants it.
    pub fn next_attempt(&mut self, sender: u32) -> CreditFrame {
        let seen: Vec<u8> = self
            .granted
            .keys()
            .chain(self.ended_attempts.iter())
            .filter(|(from, _)| *from == sender)
            .map(|&(_, attempt)| attempt)
            .collect();
        let last = seen.into_iter().max().unwrap_or(1);
        for attempt in 1..=last {
            self.end_attempt(sender, attempt);
        }
        let next = last.saturating_add(1);
        self.granted.insert((sender, next), self.credit);
        CreditFrame {
            exchange: self.exchange,
            sender,
            attempt: next,
            bytes: self.credit.min(u64::from(u32::MAX)) as u32,
        }
    }

    /// Attempt `attempt` of `sender` ended (`SqlEnd`): its chunks not whole are dropped and its credit does not come
    /// back.
    pub fn end_attempt(&mut self, sender: u32, attempt: u8) {
        self.ended_attempts.insert((sender, attempt));
        self.owed.remove(&(sender, attempt));
        for ((from, _), chunk) in self.chunks.iter_mut() {
            if *from == sender
                && let Chunk::Building(attempts) = chunk
            {
                attempts.remove(&attempt);
            }
        }
    }

    /// The chunks the receiver keeps (being built, or taken from one attempt).
    pub fn chunks_held(&self) -> usize {
        self.chunks.len()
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
