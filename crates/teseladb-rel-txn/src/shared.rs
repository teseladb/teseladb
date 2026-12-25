//! What the workers of a parallel query need to read as the transaction that started them does: its snapshot, what it wrote
//! and what it undid (`SerializeTransactionState` and `SerializeSnapshot` of the reference). They write nothing.

use teseladb_hlc::Hlc;
use teseladb_range::rows::Undone;
use teseladb_rel_core::commands::{Commands, Run};
use teseladb_rel_core::services::Isolation;
use teseladb_types::{DecodeError, Decoder, Encoder};

use crate::locks::{Object, codec};

/// A transaction for those that read for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shared {
    /// Its number, 0 if it has none.
    pub xid: u64,
    /// The mark it reads at.
    pub at: Hlc,
    /// The order below which it sees what it wrote.
    pub order: u32,
    /// What it undid.
    pub undone: Undone,
    /// Whether every statement reads at the same mark.
    pub keeps_mark: bool,
    /// Its locks: they do not stop those that read for it.
    pub tables: Vec<(Object, u8)>,
    /// The commands of what it wrote.
    pub commands: Commands,
}

impl Shared {
    /// Its bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        e.u64(self.xid).u64(self.at.physical).u32(self.at.logical).u32(self.order);
        e.u8(u8::from(self.keeps_mark)).var(self.undone.len() as u64);
        for (from, to) in &self.undone {
            e.u32(*from).u32(*to);
        }
        codec::put(&mut e, &self.tables);
        let (current, from, ended) = self.commands.parts();
        e.u32(current).u32(from).var(ended.len() as u64);
        for run in ended {
            e.u32(run.order).u32(run.command).u32(run.last);
        }
        e.finish()
    }

    /// The one of some bytes.
    ///
    /// # Errors
    ///
    /// They are not whole.
    pub fn decode(bytes: &[u8]) -> Result<Shared, DecodeError> {
        let d = &mut Decoder::new(bytes);
        let (xid, at, order) = (d.u64()?, Hlc { physical: d.u64()?, logical: d.u32()? }, d.u32()?);
        let keeps_mark = d.u8()? != 0;
        let mut undone = Undone::new();
        for _ in 0..d.var()? {
            undone.push((d.u32()?, d.u32()?));
        }
        let tables = codec::read(d)?;
        let (current, from) = (d.u32()?, d.u32()?);
        let mut ended = Vec::new();
        for _ in 0..d.var()? {
            ended.push(Run { order: d.u32()?, command: d.u32()?, last: d.u32()? });
        }
        let commands = Commands::of(xid, current, from, ended);
        Ok(Shared { xid, at, order, undone, keeps_mark, tables, commands })
    }

    /// The level of isolation of those that read for it.
    pub fn isolation(&self) -> Isolation {
        if self.keeps_mark { Isolation::RepeatableRead } else { Isolation::ReadCommitted }
    }
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::Oid;

    use super::*;

    #[test]
    fn it_is_read_back_whole_or_not_at_all() {
        let shared = Shared {
            xid: 700,
            at: Hlc { physical: 1_800_000_000_000, logical: 3 },
            order: 9,
            undone: vec![(2, 4), (6, 7)],
            keeps_mark: true,
            tables: vec![(Object::Relation { database: Oid(5), relation: Oid(30_000) }, 8)],
            commands: Commands::of(700, 3, 9, vec![Run { order: 1, command: 0, last: 2 }]),
        };
        let bytes = shared.encode();
        assert_eq!(Shared::decode(&bytes), Ok(shared));
        for cut in 0..bytes.len() {
            assert!(Shared::decode(&bytes[..cut]).is_err(), "{cut}");
        }
    }
}
