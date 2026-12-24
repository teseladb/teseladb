//! When each transaction committed, while `track_commit_timestamp` is on (`commit_ts.c` of the reference). Each one leaves a
//! key with its number, whose mark is the one it committed at: it is there if and only if it did.

use teseladb_hlc::Hlc;
use teseladb_keys::rel::TableSpace;
use teseladb_range::push::Known;
use teseladb_range::rows::LockMode;
use teseladb_rel_core::SqlResult;

use super::ids::txn_id;
use super::write::{Put, Wants};
use super::{Client, Waits};

/// The part of the stamps among those of the table 0, which no table has.
const STAMPS: u32 = 0xFFFF_FFF9;

/// The key of the stamp of a transaction.
pub fn key(xid: u64) -> Vec<u8> {
    let mut key = TableSpace { database: 0, table: 0 }.part(STAMPS);
    key.extend_from_slice(&xid.to_be_bytes());
    key
}

impl Client {
    /// Leaves the stamp of its commit, with where the change comes from; one without a number leaves none.
    pub fn stamp(&mut self, origin: u16) -> SqlResult<()> {
        let Some(xid) = self.own.map(|o| o.xid).filter(|xid| *xid != 0) else { return Ok(()) };
        let value = Some(origin.to_be_bytes().to_vec());
        let put = Put { key: key(xid), value, wants: Wants::Any, mode: LockMode::Update };
        // Nobody reads it in a transaction that has to be before or after this one.
        let wrote = self.wrote;
        self.write(&[put], &[], Waits::default())?;
        self.wrote = wrote;
        Ok(())
    }

    /// When a transaction committed and where its change came from; `None` if it did not, or left no stamp.
    pub fn stamp_of(&mut self, xid: u64) -> SqlResult<Option<(Hlc, u16)>> {
        let (keys, _) = self.peek((&key(xid), &key(xid + 1)), 1)?;
        let Some(found) = keys.into_iter().next() else { return Ok(None) };
        let (at, stored) = match (found.committed, found.writing) {
            (Some((at, Some(stored))), _) => (at, stored),
            // It committed and nobody has released the key yet.
            (_, Some((_, values))) => {
                let Known::Committed(at) = self.state_of(txn_id(xid))? else { return Ok(None) };
                match values.into_iter().next_back() {
                    Some((_, Some(stored))) => (at, stored),
                    _ => return Ok(None),
                }
            }
            _ => return Ok(None),
        };
        let origin = super::read::value(&stored, None)?.bytes;
        Ok(Some((at, origin.first_chunk().map_or(0, |b| u16::from_be_bytes(*b)))))
    }
}
