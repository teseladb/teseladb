//! The weights of the loaded models and their loads in progress (026 FR-014, FR-018), as rows of two system tables of the
//! ranges that replicate as any other key:
//!
//! - `03 · 0 · EMBEDDING_WEIGHTS · sha256 · offset` has the bytes of the portion of a file that starts at an offset. A
//!   backup copies this table with the records of the transactions (039 FR-006);
//! - `03 · 0 · EMBEDDING_LOADS · sha256` has what came of a file whose load has not ended, which no backup copies.
//!
//! Each write is a transaction of one phase of a range. The rows of a file are removed page by page, and a removal that was
//! cut goes on the next time it is asked.

use crate::error::{CommandError, INTERNAL_ERROR};
use teseladb_hlc::Hlc;
use teseladb_keys::space::{EMBEDDING_LOADS, EMBEDDING_WEIGHTS, KeyBuilder};
use teseladb_range::host::TxnOp;
use teseladb_range::intents::{IntentOp, TxnId};
use teseladb_range::read::ReadConcern;
use teseladb_types::{DecodeError, Decoder, Encoder};

use crate::data_wire::{RemoteReply, RemoteReq};
use crate::node_client::{NodeClient, range_failed};

/// The type of the values of the two tables.
const PLAIN: u8 = 1;
/// The most rows of a page: with portions of 4 MiB, 16 MiB at once.
const PAGE: u32 = 4;
/// The most loads in progress that a list reads.
const MOST_LOADS: usize = 1_024;

/// The SHA-256 of a model file, which names it.
pub type Sha = [u8; 32];

/// A load in progress.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Load {
    /// The name of the model.
    pub name: String,
    /// The SHA-256 of the whole file.
    pub sha256: Sha,
    /// Its length.
    pub total: u64,
    /// Where the next portion starts.
    pub next: u64,
    /// The memory the model declares.
    pub memory: u64,
    /// When its last portion came, in milliseconds of the wall clock.
    pub last_ms: u64,
}

impl Load {
    fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        e.str(&self.name).u64(self.total).u64(self.next).u64(self.memory);
        e.u64(self.last_ms);
        e.finish()
    }

    fn decode(sha256: Sha, bytes: &[u8]) -> Result<Load, DecodeError> {
        let mut d = Decoder::new(bytes);
        let name = d.str()?.to_owned();
        let (total, next, memory, last_ms) = (d.u64()?, d.u64()?, d.u64()?, d.u64()?);
        d.finish()?;
        Ok(Load { name, sha256, total, next, memory, last_ms })
    }
}

fn weight_key(sha: &Sha, offset: u64) -> Vec<u8> {
    let row = [sha.as_slice(), &offset.to_be_bytes()].concat();
    KeyBuilder::system(0, EMBEDDING_WEIGHTS, &row).as_bytes().to_vec()
}

fn load_key(sha: &[u8]) -> Vec<u8> {
    KeyBuilder::system(0, EMBEDDING_LOADS, sha).as_bytes().to_vec()
}

/// The interval of every portion of a file.
fn weights_of(sha: &Sha) -> (Vec<u8>, Vec<u8>) {
    (weight_key(sha, 0), [weight_key(sha, u64::MAX).as_slice(), &[0]].concat())
}

fn wrong(what: &str) -> CommandError {
    CommandError::new(INTERNAL_ERROR, format!("{what} came wrong from its range"))
}

/// The rows of the two tables, through the ranges that have them.
pub struct ModelStore<'a>(pub &'a mut NodeClient);

impl ModelStore<'_> {
    fn write(&mut self, key: Vec<u8>, op: IntentOp) -> Result<(), CommandError> {
        let txn = TxnId((u128::from(self.0.random()) << 64) | u128::from(self.0.random()));
        // Above what this node saw, so that the last writer of a key wins.
        let read_ts: Hlc = self.0.handle().clock.0.peek();
        let writes = vec![(key.clone(), op)];
        let op = TxnOp::OnePhase { txn, read_ts, writes, session: None };
        let request = self.0.transaction(op);
        match self.0.ask_at(&key, &request).map_err(|e| range_failed(&e))? {
            RemoteReply::Intents { ts } | RemoteReply::IntentsApplied { ts } => {
                // What this node reads from now on is above the write.
                self.0.handle().clock.0.update(ts);
                Ok(())
            }
            _ => Err(wrong("a write of a model")),
        }
    }

    fn read(&mut self, key: Vec<u8>) -> Result<Option<Vec<u8>>, CommandError> {
        let request = RemoteReq::Read { key: key.clone(), at: None };
        match self.0.ask_at(&key, &request).map_err(|e| range_failed(&e))? {
            RemoteReply::Value { value, .. } => Ok(value.map(|(_, bytes)| bytes)),
            _ => Err(wrong("a row of a model")),
        }
    }

    /// The first rows of an interval, a page of them.
    fn page(&mut self, start: &[u8], end: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        let request = RemoteReq::Scan {
            start: start.to_vec(),
            end: end.to_vec(),
            limit: PAGE,
            concern: ReadConcern::Linearizable,
            backward: false,
        };
        match self.0.ask_at(start, &request).map_err(|e| range_failed(&e))? {
            RemoteReply::Rows(rows) => Ok(rows),
            _ => Err(wrong("the rows of a model")),
        }
    }

    /// Writes a portion.
    ///
    /// # Errors
    ///
    /// Its range did not take it.
    pub fn put_portion(&mut self, sha: &Sha, offset: u64, data: &[u8]) -> Result<(), CommandError> {
        let value = IntentOp::Put { value_type: PLAIN, value: data.to_vec() };
        self.write(weight_key(sha, offset), value)
    }

    /// The bytes of the portion that starts at an offset, if it came.
    ///
    /// # Errors
    ///
    /// Its range did not answer.
    pub fn portion(&mut self, sha: &Sha, offset: u64) -> Result<Option<Vec<u8>>, CommandError> {
        self.read(weight_key(sha, offset))
    }

    /// Writes how a load goes.
    ///
    /// # Errors
    ///
    /// Its range did not take it.
    pub fn put_load(&mut self, load: &Load) -> Result<(), CommandError> {
        let value = IntentOp::Put { value_type: PLAIN, value: load.encode() };
        self.write(load_key(&load.sha256), value)
    }

    /// The load of a file, if one is in progress.
    ///
    /// # Errors
    ///
    /// Its range did not answer.
    pub fn load(&mut self, sha: &Sha) -> Result<Option<Load>, CommandError> {
        let found = self.read(load_key(sha))?;
        found.map(|b| Load::decode(*sha, &b).map_err(|_| wrong("a load"))).transpose()
    }

    /// The loads in progress.
    ///
    /// # Errors
    ///
    /// Their range did not answer.
    pub fn loads(&mut self) -> Result<Vec<Load>, CommandError> {
        let first = load_key(b"");
        let (mut start, end) = (first.clone(), load_key(&[0xff; 33]));
        let mut loads = Vec::new();
        while loads.len() < MOST_LOADS {
            let rows = self.page(&start, &end)?;
            let Some((last, _)) = rows.last() else { break };
            start = [last.as_slice(), &[0]].concat();
            for (key, value) in &rows {
                let sha = key.get(first.len()..).and_then(|sha| Sha::try_from(sha).ok());
                let sha = sha.ok_or_else(|| wrong("the key of a load"))?;
                loads.push(Load::decode(sha, value).map_err(|_| wrong("a load"))?);
            }
        }
        Ok(loads)
    }

    /// A load ended, and its portions stay.
    ///
    /// # Errors
    ///
    /// Its range did not take it.
    pub fn end_load(&mut self, sha: &Sha) -> Result<(), CommandError> {
        self.write(load_key(sha), IntentOp::Delete)
    }

    /// Removes the portions of a file and its load. The load goes last, so that one that was cut is found again.
    ///
    /// # Errors
    ///
    /// A range did not take it.
    pub fn forget(&mut self, sha: &Sha) -> Result<(), CommandError> {
        let (mut start, end) = weights_of(sha);
        loop {
            let rows = self.page(&start, &end)?;
            let Some((last, _)) = rows.last() else { break };
            start = [last.as_slice(), &[0]].concat();
            for (key, _) in rows {
                self.write(key, IntentOp::Delete)?;
            }
        }
        self.end_load(sha)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_load_is_read_as_it_was_written() {
        let load = Load {
            name: "acme/m".to_owned(),
            sha256: [3; 32],
            total: 10,
            next: 4,
            memory: 10,
            last_ms: 77,
        };
        let bytes = load.encode();
        assert_eq!(Load::decode([3; 32], &bytes), Ok(load));
        assert!(Load::decode([3; 32], &bytes[..bytes.len() - 1]).is_err(), "cut short");
        assert!(Load::decode([3; 32], &[bytes.as_slice(), &[0]].concat()).is_err(), "with more");
    }

    #[test]
    fn a_backup_copies_the_portions_and_not_the_loads() {
        let copied = |key: &[u8]| key < crate::backup::WEIGHTS.as_slice();
        let (start, end) = weights_of(&[0xff; 32]);
        assert!(copied(&start) && copied(&end));
        assert!(!copied(&load_key(&[0; 32])));
    }

    #[test]
    fn the_portions_of_a_file_are_in_the_order_of_their_offsets_and_apart_from_those_of_others() {
        let (start, end) = weights_of(&[7; 32]);
        let keys = [0, 1, 256, u64::MAX].map(|offset| weight_key(&[7; 32], offset));
        assert!(keys.is_sorted());
        assert!(keys.iter().all(|k| (&start..&end).contains(&k)));
        assert!(!(&start..&end).contains(&&weight_key(&[8; 32], 0)));
        assert!(!(&start..&end).contains(&&weight_key(&[6; 32], u64::MAX)));
    }
}
