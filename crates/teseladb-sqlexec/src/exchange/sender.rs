//! The sender of an exchange.

use std::collections::{BTreeMap, VecDeque};

use teseladb_columns::array::{Array, ArrayRef, UInt32Array};
use teseladb_columns::compute::take_record_batch;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::row::{RowConverter, SortField};
use teseladb_hash::Keyed;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::float_semantics::normalize_floats;

use super::{BatchFrame, END_OF_SENDER, Partitioning};
use crate::spill::SpillCodec;

#[derive(Debug, Default)]
struct Outlet {
    credit: u64,
    /// The most credit the outlet held: the whole grant of its receiver, when nothing is in flight.
    whole: u64,
    queue: VecDeque<BatchFrame>,
    seq: BTreeMap<u32, u32>,
}

/// Whether `frame` may go now from an outlet of `credit` whose whole grant is `whole`: it fits the credit, or it is
/// one row larger than the whole credit and the outlet holds all of it (nothing in flight), as the receiver accepts
/// it.
fn may_send(credit: u64, whole: u64, frame: &BatchFrame) -> bool {
    let len = frame.bytes.len() as u64;
    len <= credit || (len > whole && credit >= whole && is_one_row(&frame.bytes))
}

/// Whether `bytes` (units of rows, each after its length in four bytes) hold exactly one unit.
pub(super) fn is_one_row(bytes: &[u8]) -> bool {
    row_len(bytes, 0).is_some_and(|len| 4 + len == bytes.len())
}

/// The length of the row whose length starts at `at`.
fn row_len(bytes: &[u8], at: usize) -> Option<usize> {
    let head = bytes.get(at..at + 4)?;
    Some(u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize)
}

/// Cuts `bytes` at the bounds of its units into runs of at most `max` bytes; a unit larger than `max` is a run of
/// its own.
fn cut_rows(bytes: Vec<u8>, max: usize) -> Vec<Vec<u8>> {
    if bytes.len() <= max {
        return vec![bytes];
    }
    let mut runs = Vec::new();
    let (mut start, mut at) = (0, 0);
    while let Some(len) = row_len(&bytes, at) {
        let end = at + 4 + len;
        if end - start > max && at > start {
            runs.push(bytes[start..at].to_vec());
            start = at;
        }
        at = end;
    }
    // The bytes are longer than `max` and a run ends only before a row: the last rows are always left.
    runs.push(bytes[start..].to_vec());
    runs
}

/// Sends the batches of a fragment or a stage to the partitions of the next stage.
#[derive(Debug)]
pub struct ExchangeSender {
    exchange: u32,
    sender: u32,
    attempt: u8,
    partitioning: Partitioning,
    codec: SpillCodec,
    keys: Option<RowConverter>,
    keyed: Keyed,
    outlets: Vec<Outlet>,
    next: usize,
    max_frame_bytes: usize,
}

impl ExchangeSender {
    /// The sender `sender`, at its attempt `attempt`, of the exchange `exchange` to `partitions` partitions, of
    /// batches with `schema`, hashing with the statement's `seed`.
    pub fn try_new(
        exchange: u32,
        sender: u32,
        attempt: u8,
        partitioning: Partitioning,
        partitions: usize,
        schema: SchemaRef,
        seed: u64,
    ) -> Result<Self> {
        let keys = match &partitioning {
            Partitioning::Hash { keys } | Partitioning::HashNullAware { keys } => {
                Some(RowConverter::new(
                    keys.iter()
                        .map(|&column| SortField::new(schema.field(column).data_type().clone()))
                        .collect(),
                )?)
            }
            _ => None,
        };
        let partitions = match partitioning {
            Partitioning::Gather => 1,
            _ => partitions.max(1),
        };
        Ok(Self {
            exchange,
            sender,
            attempt,
            partitioning,
            codec: SpillCodec::try_new(schema)?,
            keys,
            keyed: Keyed::new(seed),
            outlets: (0..partitions).map(|_| Outlet::default()).collect(),
            next: 0,
            max_frame_bytes: usize::MAX,
        })
    }

    /// Frames carry at most `bytes` of rows: a batch is cut at row bounds until each part fits, and a row larger
    /// than `bytes` goes alone (the port carries it in pieces).
    pub fn set_max_frame_bytes(&mut self, bytes: usize) {
        self.max_frame_bytes = bytes.max(1);
        self.size_units();
    }

    /// A batch goes as units of rows that are not cut: each is made to fit a frame, and the whole credit of every
    /// partition that granted any, so that a batch over the credit goes in frames the credit lets through one after
    /// another, as its rows did.
    fn size_units(&mut self) {
        let granted = self.outlets.iter().map(|outlet| outlet.whole).filter(|&whole| whole > 0);
        let credit = usize::try_from(granted.min().unwrap_or(u64::MAX)).unwrap_or(usize::MAX);
        self.codec.set_unit_bytes(credit.min(self.max_frame_bytes));
    }

    /// The receiver of `partition` grants `bytes`; a partition the sender does not have grants nothing. The credit
    /// comes from another node: it saturates rather than overflowing.
    pub fn grant(&mut self, partition: usize, bytes: u64) {
        if let Some(outlet) = self.outlets.get_mut(partition) {
            outlet.credit = outlet.credit.saturating_add(bytes);
            outlet.whole = outlet.whole.max(outlet.credit);
        }
        self.size_units();
    }

    fn frame(
        &mut self,
        partition: usize,
        chunk: u32,
        bytes: Vec<u8>,
        last_of_chunk: bool,
        last_of_sender: bool,
    ) {
        let outlet = &mut self.outlets[partition];
        let seq = outlet.seq.entry(chunk).or_insert(0);
        let frame = BatchFrame {
            exchange: self.exchange,
            sender: self.sender,
            attempt: self.attempt,
            chunk,
            seq: *seq,
            last_of_chunk,
            last_of_sender,
            bytes,
        };
        *seq += 1;
        outlet.queue.push_back(frame);
    }

    /// The frames of the rows `bytes` of `chunk` to `partition`, cut so each fits a frame and the whole credit of
    /// its partition. Over the whole credit only a unit of rows alone may go ([`may_send`]): a frame of several
    /// units larger than it would never leave, and with units of some hundred bytes and a credit of 512 a sender
    /// waited for ever (the simulator's `sql_exchange` workload). A partition that granted nothing yet takes each
    /// unit in a frame of its own, which whatever it grants lets through.
    fn rows(&mut self, partition: usize, chunk: u32, bytes: Vec<u8>) {
        let whole = usize::try_from(self.outlets[partition].whole).unwrap_or(usize::MAX);
        for run in cut_rows(bytes, whole.min(self.max_frame_bytes)) {
            self.frame(partition, chunk, run, false, false);
        }
    }

    /// The partition of each row of `batch`.
    fn partitions_of(&self, batch: &RecordBatch) -> Result<Vec<usize>> {
        let (Partitioning::Hash { keys } | Partitioning::HashNullAware { keys }, Some(converter)) =
            (&self.partitioning, &self.keys)
        else {
            return Ok(vec![0; batch.num_rows()]);
        };
        // A float key is normalized (`-0.0` is `0.0`): the two zeros SQL holds equal go to one partition.
        let columns: Vec<ArrayRef> =
            keys.iter().map(|&column| normalize_floats(batch.column(column))).collect();
        let rows = converter.convert_columns(&columns)?;
        let count = self.outlets.len() as u64;
        Ok(rows.iter().map(|row| (self.keyed.bytes(row.data()) % count) as usize).collect())
    }

    /// Adds the rows of `batch`, from chunk `chunk`, to the frames of their partitions. The batch is copied into
    /// bytes: what crosses the frontier is not the sender's memory.
    pub fn push(&mut self, chunk: u32, batch: &RecordBatch) -> Result<()> {
        for (partition, bytes) in self.encode(batch)? {
            self.rows(partition, chunk, bytes);
        }
        Ok(())
    }

    /// The rows of `batch` in the bytes each partition gets, without queuing them: what [`ExchangeSender::push`]
    /// queues. A piece read away from its fragment (FR-045) is encoded by a sender of the same partitioning,
    /// partitions and seed on the thread that read it, and its fragment queues the bytes with
    /// [`ExchangeSender::push_rows`].
    pub fn encode(&self, batch: &RecordBatch) -> Result<Vec<(usize, Vec<u8>)>> {
        if batch.num_rows() == 0 {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        match self.partitioning {
            Partitioning::Hash { .. } => {
                let partitions = self.partitions_of(batch)?;
                let mut rows: Vec<Vec<u32>> = vec![Vec::new(); self.outlets.len()];
                for (row, &partition) in partitions.iter().enumerate() {
                    rows[partition].push(row as u32);
                }
                out.extend(self.encode_rows(batch, rows)?);
            }
            Partitioning::HashNullAware { ref keys } => {
                let partitions = self.partitions_of(batch)?;
                let mut rows: Vec<Vec<u32>> = vec![Vec::new(); self.outlets.len()];
                for (row, &partition) in partitions.iter().enumerate() {
                    // A null key, and the batch's first row, go to every partition: each then knows whether the
                    // build side has a null key and whether it has a row at all.
                    let everywhere =
                        row == 0 || keys.iter().any(|&column| batch.column(column).is_null(row));
                    if everywhere {
                        for each in &mut rows {
                            each.push(row as u32);
                        }
                    } else {
                        rows[partition].push(row as u32);
                    }
                }
                out.extend(self.encode_rows(batch, rows)?);
            }
            Partitioning::To { partition } => {
                let mut bytes = Vec::new();
                self.codec.encode_into(batch, &mut bytes)?;
                out.push((partition.min(self.outlets.len() - 1), bytes));
            }
            Partitioning::Broadcast | Partitioning::Gather => {
                let mut bytes = Vec::new();
                self.codec.encode_into(batch, &mut bytes)?;
                let mut last = self.outlets.len() - 1;
                if cfg!(teseladb_bug = "sql_broadcast_to_one_partition")
                    && matches!(self.partitioning, Partitioning::Broadcast)
                {
                    // Faulty variant (025 FR-052, lane R7): a broadcast build side reaches only the first partition,
                    // whose marks and end still reach every one; the simulator's `sql-exchange` workload catches the
                    // rows the other partitions' joins miss.
                    last = 0;
                }
                for partition in 0..last {
                    out.push((partition, bytes.clone()));
                }
                out.push((last, bytes));
            }
        }
        Ok(out)
    }

    /// The rows `rows[p]` of `batch` encoded for each partition `p` that gets any.
    fn encode_rows(
        &self,
        batch: &RecordBatch,
        rows: Vec<Vec<u32>>,
    ) -> Result<Vec<(usize, Vec<u8>)>> {
        let mut out = Vec::new();
        for (partition, indices) in rows.into_iter().enumerate() {
            if indices.is_empty() {
                continue;
            }
            let part = take_record_batch(batch, &UInt32Array::from(indices))?;
            let mut bytes = Vec::new();
            self.codec.encode_into(&part, &mut bytes)?;
            out.push((partition, bytes));
        }
        Ok(out)
    }

    /// Queues `bytes`, rows of `chunk` for `partition` that [`ExchangeSender::encode`] gave; bytes for a partition
    /// the sender does not have are dropped.
    pub fn push_rows(&mut self, chunk: u32, partition: usize, bytes: Vec<u8>) {
        if partition < self.outlets.len() && !bytes.is_empty() {
            self.rows(partition, chunk, bytes);
        }
    }

    /// Chunk `chunk` ended: each partition that got rows of it gets its mark, which makes the chunk whole there. A
    /// partition that got none gets no frame: its receiver keeps nothing of a chunk without rows (every attempt sends
    /// the same rows), and the end of the sender ([`ExchangeSender::finish`]) still reaches every partition. A local
    /// exchange, whose rows all go to one partition, so sends nothing per batch to the others.
    pub fn end_chunk(&mut self, chunk: u32) {
        for partition in 0..self.outlets.len() {
            if !self.outlets[partition].seq.contains_key(&chunk) {
                continue;
            }
            // Faulty variant (025 FR-046, lane SIM1), only in the build of that variant: the last partition never gets
            // the mark of a chunk it got rows of; the simulator's `sql-exchange` workload finds its receiver short of
            // those rows.
            #[cfg(teseladb_bug = "sql_chunk_end_skipped")]
            if partition + 1 == self.outlets.len() {
                self.outlets[partition].seq.remove(&chunk);
                continue;
            }
            self.frame(partition, chunk, Vec::new(), true, false);
            // The chunk is closed on this outlet: its sequence is not needed any more.
            self.outlets[partition].seq.remove(&chunk);
        }
    }

    /// The sender ended: every partition gets its mark.
    pub fn finish(&mut self) {
        for partition in 0..self.outlets.len() {
            self.frame(partition, END_OF_SENDER, Vec::new(), false, true);
        }
    }

    /// The next frame the credit allows, with its partition; the partitions take turns.
    pub fn next_frame(&mut self) -> Option<(usize, BatchFrame)> {
        let count = self.outlets.len();
        for turn in 0..count {
            let partition = (self.next + turn) % count;
            let outlet = &mut self.outlets[partition];
            let (credit, whole) = (outlet.credit, outlet.whole);
            if let Some(frame) = outlet.queue.pop_front_if(|frame| may_send(credit, whole, frame)) {
                outlet.credit -= (frame.bytes.len() as u64).min(outlet.credit);
                // Faulty variant (025 T115), only in the build of that variant: the first batch of the second chunk
                // never leaves; the simulator's `sql-exchange` workload catches it.
                #[cfg(teseladb_bug = "sql_exchange_loses_batch")]
                if frame.chunk == 1 && frame.seq == 0 && !frame.bytes.is_empty() {
                    continue;
                }
                self.next = (partition + 1) % count;
                return Some((partition, frame));
            }
        }
        None
    }

    /// The frames with rows that wait for credit.
    pub fn waiting_frames(&self) -> usize {
        self.outlets
            .iter()
            .map(|outlet| outlet.queue.iter().filter(|frame| !frame.bytes.is_empty()).count())
            .sum()
    }

    /// Whether the sender may ask its fragment for another chunk: every partition has credit and none holds a batch
    /// that waits for it.
    pub fn wants_chunks(&self) -> bool {
        self.outlets.iter().all(|outlet| {
            outlet.credit > 0 && outlet.queue.iter().all(|frame| frame.bytes.is_empty())
        })
    }
}
