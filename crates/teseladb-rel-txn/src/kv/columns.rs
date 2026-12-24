//! The scans that do not bring the rows one by one: whole blocks by their columns (032 FR-013), or what a program makes of
//! them (032 FR-008).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_range::push::Piece;
use teseladb_range::pushdown::{Page, Program, Room};
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_store::kv::{KvPages, KvPiece, KvPieces, ReadAt, Span};

use super::found;
use crate::client::{self, Client, Mark};

/// The most rows it asks for at a time, besides those of the last block.
const PAGE: usize = 4_096;
/// The most a program does before it answers: a range serves others in between.
const ROOM: Room = Room { looked: 16_384, bytes: 1 << 20 };

/// A scan by columns: it asks for the next rows when it has given the ones it had.
pub struct Pieces {
    client: Rc<RefCell<Client>>,
    mark: Rc<Mark>,
    at: ReadAt,
    left: Option<Span>,
    ready: VecDeque<Piece>,
}

impl Pieces {
    pub fn new(client: Rc<RefCell<Client>>, mark: Rc<Mark>, at: ReadAt, span: Span) -> Pieces {
        let left = Some(span).filter(|s| !s.is_empty());
        Pieces { client, mark, at, left, ready: VecDeque::new() }
    }

    /// Reads the next rows of what is left; `false` when the range only gives them one by one.
    pub fn read(&mut self) -> SqlResult<bool> {
        let Some(span) = self.left.take() else { return Ok(true) };
        let mut client = self.client.borrow_mut();
        let ends = (span.start.as_slice(), span.end.as_slice());
        let order = Some(self.at.order);
        let Some((pieces, next)) = client.scan_columns(&self.mark, order, ends, PAGE)? else {
            self.left = Some(span);
            return Ok(false);
        };
        self.ready.extend(pieces);
        self.left = next.map(|start| Span { start, end: span.end });
        Ok(true)
    }
}

impl KvPieces for Pieces {
    fn next(&mut self) -> SqlResult<Option<KvPiece>> {
        loop {
            match self.ready.pop_front() {
                Some(Piece::Row((key, (_, stored)))) => {
                    let value = found(client::value(&stored, None)?);
                    return Ok(Some(KvPiece::Row(key, value)));
                }
                Some(Piece::Columns(columns)) => return Ok(Some(KvPiece::Columns(columns))),
                // Nothing was left out of a scan without a program.
                Some(Piece::Passed(_)) => {}
                None if self.left.is_none() => return Ok(None),
                None if self.read()? => {}
                None => {
                    return Err(SqlError::internal("a range does not give its rows by columns"));
                }
            }
        }
    }
}

/// What a program makes of a span.
pub struct Worked {
    client: Rc<RefCell<Client>>,
    mark: Rc<Mark>,
    at: ReadAt,
    program: Rc<Program>,
    left: Option<Span>,
    ready: Option<Page>,
}

impl Worked {
    pub fn new(
        client: Rc<RefCell<Client>>,
        (mark, at): (Rc<Mark>, ReadAt),
        span: Span,
        program: &Rc<Program>,
    ) -> Worked {
        let left = Some(span).filter(|s| !s.is_empty());
        Worked { client, mark, at, program: program.clone(), left, ready: None }
    }

    /// Asks for the next page; `false` when the ranges do not do it.
    pub fn read(&mut self) -> SqlResult<bool> {
        let Some(span) = self.left.take() else { return Ok(true) };
        let mut client = self.client.borrow_mut();
        let ends = (span.start.as_slice(), span.end.as_slice());
        let how = (&*self.program, ROOM);
        let Some(page) = client.pushdown(&self.mark, Some(self.at.order), ends, how)? else {
            return Ok(false);
        };
        self.left = page.next.clone().map(|start| Span { start, end: span.end });
        self.ready = Some(page);
        Ok(true)
    }
}

impl KvPages for Worked {
    fn next(&mut self) -> SqlResult<Option<Page>> {
        if self.ready.is_none() && !self.read()? {
            return Err(SqlError::internal("a range stopped working on its rows"));
        }
        Ok(self.ready.take())
    }
}
