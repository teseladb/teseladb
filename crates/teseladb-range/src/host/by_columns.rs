//! The scans of rows of SQL that do not give them one by one: by columns, whole blocks at a time (032 FR-013), or what a
//! program makes of them (032 FR-008), or only some of them, by their keys.

use std::rc::Rc;
use std::sync::Arc;

use super::Reply;
use crate::changed::Since;
use crate::push::{Piece, ScanState};
use crate::pushdown::{Output, Page, Program};

/// How a scan gives the rows it reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowsScan {
    /// Whole blocks as their columns, and the rows that are not in one of those by themselves.
    Columns,
    /// What a program makes of them.
    Program {
        /// The program.
        program: Arc<Program>,
        /// About how many bytes it may give.
        bytes: usize,
        /// Whether it reads the rows themselves also where it could do with the columns.
        one_by_one: bool,
    },
    /// Those that changed since a mark, all of them since the first one: its answer is [`Reply::Changed`].
    Changed {
        /// The mark.
        since: Since,
    },
    /// Those of some keys of the interval, each after the one before, and none of the others.
    Keys(Arc<[Vec<u8>]>),
}

/// The values of some keys, each in its place, from what a [`RowsScan::Keys`] of them gave.
#[must_use]
pub fn values_of(keys: &[Vec<u8>], pieces: Vec<Piece>) -> Vec<Option<Vec<u8>>> {
    let mut rows = pieces.into_iter().peekable();
    let mut value = |key: &Vec<u8>| match rows
        .next_if(|piece| matches!(piece, Piece::Row((k, _)) if k == key))?
    {
        Piece::Row((_, (_, value))) => Some(value),
        Piece::Columns(_) | Piece::Passed(_) => None,
    };
    keys.iter().map(&mut value).collect()
}

/// The first key after another.
fn after(mut key: Vec<u8>) -> Vec<u8> {
    key.push(0);
    key
}

/// Where a scan of at most `limit` rows goes on after what it gave; `None` when it was all.
#[must_use]
pub fn next_key(pieces: &[Piece], limit: usize) -> Option<Vec<u8>> {
    let given = |piece: &Piece| match piece {
        Piece::Row(_) => 1,
        Piece::Columns(columns) => columns.docs,
        Piece::Passed(passed) => passed.docs,
    };
    let last = pieces.last().filter(|_| pieces.iter().map(given).sum::<usize>() >= limit)?;
    Some(after(match last {
        Piece::Row((key, _)) => key.clone(),
        Piece::Columns(columns) => columns.last.clone(),
        Piece::Passed(passed) => passed.last.clone(),
    }))
}

/// What a program makes of what a scan of at most `limit` rows read; `None` when it needs the rows of a block.
fn work(program: &Program, pieces: Vec<Piece>, limit: usize, bytes: usize) -> Option<Page> {
    let end = next_key(&pieces, limit);
    let mut work = program.start();
    let mut last = None;
    for piece in pieces {
        // It always goes on by one at least.
        if last.is_some() && work.held() >= bytes {
            return Some(work.finish(last.map(after)));
        }
        last = Some(match piece {
            Piece::Row((key, (_, value))) => {
                work.row(&key, &value);
                key
            }
            Piece::Columns(columns) => {
                if !work.columns(&columns.rows()?) {
                    return None;
                }
                columns.last
            }
            Piece::Passed(passed) => passed.last,
        });
    }
    Some(work.finish(end))
}

impl RowsScan {
    /// The work of a program that gives about so many bytes at most.
    #[must_use]
    pub fn program(program: Arc<Program>, bytes: usize) -> RowsScan {
        RowsScan::Program { program, bytes, one_by_one: false }
    }

    /// The scan as it reads for this.
    pub(super) fn open(&self, scan: ScanState) -> ScanState {
        let RowsScan::Program { program, one_by_one, .. } = self else { return scan.with_rows() };
        let wants = program.clone();
        let scan = scan.with_keep(Rc::new(move |value| wants.wants(value)));
        match program.output {
            Output::Groups { .. } if !one_by_one => scan.with_rows(),
            _ => scan,
        }
    }

    /// The answer of a scan of at most `limit` rows from what it read; `None` when it has to read again, one by one.
    pub(super) fn answer(&mut self, pieces: Vec<Piece>, limit: usize) -> Option<Reply> {
        let RowsScan::Program { program, bytes, one_by_one } = self else {
            return Some(Reply::Pieces(pieces));
        };
        let page = work(program, pieces, limit, *bytes);
        *one_by_one |= page.is_none();
        page.map(Reply::Pushed)
    }
}
