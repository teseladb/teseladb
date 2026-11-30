//! The sender of an exchange.

use std::collections::{BTreeMap, VecDeque};

use teseladb_columns::array::{ArrayRef, UInt32Array};
use teseladb_columns::compute::take_record_batch;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::row::{RowConverter, SortField};
use teseladb_hash::Keyed;
use teseladb_sqlplan::common::Result;

use super::{BatchFrame, END_OF_SENDER, Partitioning};
use crate::spill::SpillCodec;

#[derive(Debug, Default)]
struct Outlet {
    credit: u64,
    queue: VecDeque<BatchFrame>,
    seq: BTreeMap<u32, u32>,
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
            Partitioning::Hash { keys } => Some(RowConverter::new(
                keys.iter()
                    .map(|&column| SortField::new(schema.field(column).data_type().clone()))
                    .collect(),
            )?),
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
        })
    }

    /// The receiver of `partition` grants `bytes`.
    pub fn grant(&mut self, partition: usize, bytes: u64) {
        if let Some(outlet) = self.outlets.get_mut(partition) {
            outlet.credit += bytes;
        }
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

    /// The partition of each row of `batch`.
    fn partitions_of(&self, batch: &RecordBatch) -> Result<Vec<usize>> {
        let (Partitioning::Hash { keys }, Some(converter)) = (&self.partitioning, &self.keys)
        else {
            return Ok(vec![0; batch.num_rows()]);
        };
        let columns: Vec<ArrayRef> =
            keys.iter().map(|&column| batch.column(column).clone()).collect();
        let rows = converter.convert_columns(&columns)?;
        let count = self.outlets.len() as u64;
        Ok(rows.iter().map(|row| (self.keyed.bytes(row.data()) % count) as usize).collect())
    }

    /// Adds the rows of `batch`, from chunk `chunk`, to the frames of their partitions. The batch is copied into
    /// bytes: what crosses the frontier is not the sender's memory.
    pub fn push(&mut self, chunk: u32, batch: &RecordBatch) -> Result<()> {
        if batch.num_rows() == 0 {
            return Ok(());
        }
        match self.partitioning {
            Partitioning::Hash { .. } => {
                let partitions = self.partitions_of(batch)?;
                let mut rows: Vec<Vec<u32>> = vec![Vec::new(); self.outlets.len()];
                for (row, &partition) in partitions.iter().enumerate() {
                    rows[partition].push(row as u32);
                }
                for (partition, indices) in rows.into_iter().enumerate() {
                    if indices.is_empty() {
                        continue;
                    }
                    let part = take_record_batch(batch, &UInt32Array::from(indices))?;
                    let mut bytes = Vec::new();
                    self.codec.encode_into(&part, &mut bytes)?;
                    self.frame(partition, chunk, bytes, false, false);
                }
            }
            Partitioning::Broadcast | Partitioning::Gather => {
                let mut bytes = Vec::new();
                self.codec.encode_into(batch, &mut bytes)?;
                for partition in 0..self.outlets.len() {
                    self.frame(partition, chunk, bytes.clone(), false, false);
                }
            }
        }
        Ok(())
    }

    /// Chunk `chunk` ended: every partition gets its mark, also those that got no row of it.
    pub fn end_chunk(&mut self, chunk: u32) {
        for partition in 0..self.outlets.len() {
            self.frame(partition, chunk, Vec::new(), true, false);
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
            let fits =
                outlet.queue.front().is_some_and(|frame| frame.bytes.len() as u64 <= outlet.credit);
            if fits && let Some(frame) = outlet.queue.pop_front() {
                outlet.credit -= frame.bytes.len() as u64;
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
