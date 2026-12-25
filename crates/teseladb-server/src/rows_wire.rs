//! The bytes of the scans of rows of SQL that do not give them one by one (032 FR-008, FR-013), between the node that asks
//! and the leader of the range.

use std::sync::Arc;

use teseladb_hlc::Hlc;
use teseladb_lsm::Columns;
use teseladb_range::changed::Since;
use teseladb_range::host::{ReadSpec, RowsScan};
use teseladb_range::push::{Passed, Piece, TxnView};
use teseladb_range::pushdown::Program;
use teseladb_range::read::ReadConcern;
use teseladb_types::{DecodeError, Decoder, Encoder, GroupId};

use crate::data_wire::{get_hlc, get_row_view, get_view, put_hlc, put_row_view, put_view};

/// A scan in key order of an interval of a range, at a mark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanRows {
    /// The first key.
    pub start: Vec<u8>,
    /// The first key out.
    pub end: Vec<u8>,
    /// The most rows it looks at.
    pub limit: u32,
    /// The mark.
    pub at: Hlc,
    /// What the reader knows about transactions.
    pub view: TxnView,
    /// The end of its uncertainty window (008 FR-008; `None`: none).
    pub uncertain_to: Option<Hlc>,
    /// What it gives.
    pub how: RowsScan,
}

impl ScanRows {
    pub(crate) fn encode(&self, e: &mut Encoder) {
        e.bytes(&self.start).bytes(&self.end).u32(self.limit);
        put_hlc(e, self.at);
        put_view(e, &self.view);
        put_row_view(e, &self.view.rows);
        e.bool(self.uncertain_to.is_some());
        if let Some(to) = self.uncertain_to {
            put_hlc(e, to);
        }
        match &self.how {
            RowsScan::Columns => {
                e.u8(0);
            }
            RowsScan::Program { program, bytes, .. } => {
                e.u8(1).var(*bytes as u64);
                program.encode(e);
            }
            RowsScan::Changed { since } => {
                e.u8(2);
                put_hlc(e, since.all);
                put_hlc(e, since.own);
            }
            RowsScan::Keys(keys) => {
                e.u8(3).var(keys.len() as u64);
                keys.iter().for_each(|key| {
                    e.bytes(key);
                });
            }
        }
    }

    pub(crate) fn decode(d: &mut Decoder<'_>) -> Result<ScanRows, DecodeError> {
        let (start, end, limit) = (d.bytes()?.to_vec(), d.bytes()?.to_vec(), d.u32()?);
        let at = get_hlc(d)?;
        let view = get_view(d)?;
        let view = TxnView { rows: get_row_view(d)?, ..view };
        let uncertain_to = if d.bool()? { Some(get_hlc(d)?) } else { None };
        let offset = d.position();
        let how =
            match d.u8()? {
                0 => RowsScan::Columns,
                1 => {
                    let bytes = usize::try_from(d.var()?).unwrap_or(usize::MAX);
                    RowsScan::program(Arc::new(Program::decode(d)?), bytes)
                }
                2 => RowsScan::Changed { since: Since { all: get_hlc(d)?, own: get_hlc(d)? } },
                // A count past the bytes that are left ends at the first key that is missing.
                3 => RowsScan::Keys(
                    (0..d.var()?)
                        .map(|_| Ok(d.bytes()?.to_vec()))
                        .collect::<Result<_, DecodeError>>()?,
                ),
                _ => return Err(DecodeError::InvalidValue { offset }),
            };
        Ok(ScanRows { start, end, limit, at, view, uncertain_to, how })
    }

    /// The scan as the host of a range reads it.
    pub(crate) fn spec(self, g: GroupId) -> (ReadSpec, RowsScan) {
        let limit = usize::try_from(self.limit).unwrap_or(usize::MAX);
        let spec = ReadSpec {
            g,
            key: self.start,
            scan: Some((self.end, limit)),
            backward: false,
            at: Some(self.at),
            concern: ReadConcern::Majority,
            view: self.view,
            uncertain_to: self.uncertain_to,
        };
        (spec, self.how)
    }
}

const ROW: u8 = 0;
const COLUMNS: u8 = 1;
const PASSED: u8 = 2;

/// Writes the pieces of a scan of rows. Those of documents, which no scan of rows gives, count as passed.
pub(crate) fn put_pieces(e: &mut Encoder, pieces: &[Piece]) {
    e.var(pieces.len() as u64);
    for piece in pieces {
        match piece {
            Piece::Row((key, (kind, value))) => {
                e.u8(ROW).bytes(key).u8(*kind).bytes(value);
            }
            Piece::Columns(columns) => match columns.block() {
                Some((block, rows)) => {
                    e.u8(COLUMNS).bytes(&columns.last).bytes(block);
                    e.var(rows.start as u64).var(rows.end as u64);
                }
                None => {
                    e.u8(PASSED).bytes(&columns.last).var(columns.docs as u64);
                }
            },
            Piece::Passed(passed) => {
                e.u8(PASSED).bytes(&passed.last).var(passed.docs as u64);
            }
        }
    }
}

/// Reads the pieces of a scan of rows.
pub(crate) fn get_pieces(d: &mut Decoder<'_>) -> Result<Vec<Piece>, DecodeError> {
    let count = |d: &mut Decoder<'_>| -> Result<usize, DecodeError> {
        let offset = d.position();
        usize::try_from(d.var()?).map_err(|_| DecodeError::InvalidValue { offset })
    };
    let mut pieces = Vec::new();
    // Every piece takes a byte at least, so a count past the bytes that are left ends at the first one that is missing.
    for _ in 0..d.var()? {
        let offset = d.position();
        let bad = DecodeError::InvalidValue { offset };
        pieces.push(match d.u8()? {
            ROW => Piece::Row((d.bytes()?.to_vec(), (d.u8()?, d.bytes()?.to_vec()))),
            COLUMNS => {
                let (last, block) = (d.bytes()?.to_vec(), d.bytes()?.to_vec());
                let rows = count(d)?..count(d)?;
                Piece::Columns(Columns::of_block(last, block, rows).ok_or(bad)?)
            }
            PASSED => Piece::Passed(Passed { last: d.bytes()?.to_vec(), docs: count(d)? }),
            _ => return Err(bad),
        });
    }
    Ok(pieces)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::data_wire::{RemoteReply, RemoteReq, decode_reply, encode_reply};
    use teseladb_keys::rel::TableSpace;
    use teseladb_keys::rel::row::{Cell, Head, Kind, write};
    use teseladb_lsm::columns::typed::RowsBuilder;
    use teseladb_range::changed::{Changed, ChangedPage};
    use teseladb_range::intents::TxnId;
    use teseladb_range::pushdown::{Call, Output, Page, State};

    #[test]
    fn a_scan_of_rows_and_its_answers_go_to_another_node_and_back() {
        let program = Program {
            kinds: vec![Kind::InKey, Kind::Int4],
            filter: None,
            output: Output::Groups { by: vec![1], calls: vec![Call::Rows] },
        };
        let mut view = TxnView { own: Some(TxnId(4)), ..TxnView::default() };
        view.rows.below = Some(3);
        let mark = Hlc { physical: 9, logical: 1 };
        let program = RowsScan::program(Arc::new(program), 1 << 20);
        let keys = RowsScan::Keys(Arc::from([vec![1], vec![1, 0]]));
        for how in [RowsScan::Columns, program, RowsScan::Changed { since: mark.into() }, keys] {
            for uncertain_to in [None, Some(mark)] {
                let request = RemoteReq::ScanRows(Box::new(ScanRows {
                    start: vec![1],
                    end: vec![2],
                    limit: 7,
                    at: mark,
                    view: view.clone(),
                    uncertain_to,
                    how: how.clone(),
                }));
                let bytes = request.encode();
                assert_eq!(RemoteReq::decode(&bytes), Ok(request));
                for cut in 0..bytes.len() {
                    assert!(RemoteReq::decode(&bytes[..cut]).is_err(), "{cut}");
                }
            }
        }
        let table = TableSpace { database: 5, table: 16_384 };
        let mut block = RowsBuilder::new(table, 0, vec![Kind::Int4]);
        for i in 0..5_u8 {
            let cells = [Cell::Fixed(&[i, 0, 0, 0])];
            let row = write(Head { xid: 3, number: 1 }, &[Kind::Int4], &cells).unwrap();
            assert!(block.add(&table.row(&[i]), &[&[i; 16][..], &row].concat()));
        }
        let block = block.finish().unwrap();
        let pieces = vec![
            Piece::Row((vec![1], (1, vec![2, 3]))),
            Piece::Columns(Columns::of_block(table.row(&[3]), block, 1..4).unwrap()),
            Piece::Passed(Passed { last: vec![9], docs: 4 }),
        ];
        let page = Page {
            rows: vec![(vec![1], vec![2], true)],
            groups: vec![(vec![None], vec![State::Count(3)])],
            next: Some(vec![7]),
        };
        let changed = |key, value, own| Changed { key, value, own };
        let rows = vec![changed(vec![1], Some(vec![2]), true), changed(vec![3], None, false)];
        let changed = ChangedPage { rows, next: Some(vec![4]), upto: mark };
        let changed = [Some(changed), None].map(RemoteReply::RowsChanged);
        let others = [RemoteReply::Pieces(pieces), RemoteReply::RowsWorked(page)];
        for reply in others.into_iter().chain(changed) {
            let reply = Ok(reply);
            let bytes = encode_reply(&reply);
            assert_eq!(decode_reply(&bytes), Ok(reply));
            for cut in 0..bytes.len() {
                assert!(decode_reply(&bytes[..cut]).is_err(), "{cut}");
            }
        }
    }
}
