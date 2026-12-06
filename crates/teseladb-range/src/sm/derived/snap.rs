//! The derived writes' state travels in the range's snapshot (026 FR-068, FR-069, 005
//! `range-commands.md`): the versions waiting for their order, those waiting to retire what they
//! replaced, the marks, the closed bound and the builds, as they stood at the snapshot's index.
//! The data that comes with a snapshot may be newer than its index (the exporter hands its newest
//! versions), so its local keys are not the state the entries after the index replay from; and
//! reading them may need a block that is not in memory, which a restore cannot wait for.

use teseladb_hlc::Hlc;
use teseladb_types::{DecodeError, Decoder, Encoder};

use super::{Derived, Track};

fn put_hlc(e: &mut Encoder, t: Hlc) {
    e.u64(t.physical).u32(t.logical);
}

fn get_hlc(d: &mut Decoder<'_>) -> Result<Hlc, DecodeError> {
    Ok(Hlc { physical: d.u64()?, logical: d.u32()? })
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl Derived {
    /// Whether the range has any derived state to carry.
    pub(in crate::sm) fn is_empty(&self) -> bool {
        self.pending.values().all(std::collections::BTreeMap::is_empty)
            && self.retiring.values().all(std::collections::BTreeMap::is_empty)
            && self.marks.is_empty()
            && self.closed_bound.is_none()
            && self.backfilled.is_empty()
    }

    /// Writes the state into a snapshot.
    pub(in crate::sm) fn put(&self, e: &mut Encoder) {
        let tracked: Vec<_> = self.tracked().collect();
        e.u32(count(tracked.len()));
        for (index, (version, document), track) in tracked {
            e.u64(index);
            put_hlc(e, *version);
            e.bytes(document).u32(track.next).u64(track.retired);
        }
        e.u32(count(self.marks.len()));
        for (index, mark) in &self.marks {
            e.u64(*index);
            put_hlc(e, *mark);
        }
        match self.closed_bound {
            Some(b) => {
                e.u8(1);
                put_hlc(e, b);
            }
            None => {
                e.u8(0);
            }
        }
        e.u32(count(self.backfilled.len()));
        for (index, definition) in &self.backfilled {
            e.u64(*index).u64(*definition);
        }
    }

    /// Reads the state [`Derived::put`] wrote, without the catalog.
    pub(in crate::sm) fn get(d: &mut Decoder<'_>) -> Result<Derived, DecodeError> {
        let mut out = Derived::default();
        for _ in 0..d.u32()? {
            let index = d.u64()?;
            let version = get_hlc(d)?;
            let document = d.bytes()?.to_vec();
            let track = Track { next: d.u32()?, retired: d.u64()? };
            out.note(index, (version, document), track);
        }
        for _ in 0..d.u32()? {
            let index = d.u64()?;
            out.marks.insert(index, get_hlc(d)?);
        }
        let at = d.position();
        out.closed_bound = match d.u8()? {
            0 => None,
            1 => Some(get_hlc(d)?),
            _ => return Err(DecodeError::InvalidValue { offset: at }),
        };
        for _ in 0..d.u32()? {
            let index = d.u64()?;
            out.backfilled.insert(index, d.u64()?);
        }
        Ok(out)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_state_reads_back_as_written() {
        let mut s = Derived::default();
        let at = |p| Hlc { physical: p, logical: 3 };
        s.note(1, (at(5), b"\x01b".to_vec()), Track { next: 2, retired: 9 });
        s.note(1, (at(6), b"\x01c".to_vec()), Track { next: super::super::RETIRING, retired: 4 });
        s.marks.insert(1, at(4));
        s.closed_bound = Some(at(7));
        s.backfilled.insert(1, 3);
        let mut e = Encoder::new();
        s.put(&mut e);
        let bytes = e.finish();
        let mut d = Decoder::new(&bytes);
        let back = Derived::get(&mut d).unwrap();
        assert_eq!(back.pending, s.pending);
        assert_eq!(back.retiring, s.retiring);
        assert!(!s.is_empty() && Derived::default().is_empty());
        assert_eq!((back.marks, back.closed_bound), (s.marks, s.closed_bound));
        assert_eq!(back.backfilled, s.backfilled);
    }
}
