//! A walk over several spans of keys, in either direction and from any place.

use std::collections::VecDeque;

use teseladb_rel_core::SqlResult;
use teseladb_rel_core::services::Direction;

use crate::kv::{KvCursor, KvHandle, KvValue, ReadAt, ScanOpts, Span};

/// Where a walk is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Place {
    /// Before the first key.
    #[default]
    Start,
    /// At a key of a span.
    At(usize, Vec<u8>),
    /// After the last key.
    End,
}

/// The walk. The spans are apart from each other and in order.
pub struct Walk {
    kv: KvHandle,
    at: ReadAt,
    spans: Vec<Span>,
    place: Place,
    limit: u64,
    /// The cursor open, the span it reads and the direction it goes in.
    cursor: Option<(Box<dyn KvCursor>, usize, Direction)>,
}

impl Walk {
    /// A walk that starts at the end its direction needs.
    pub fn new(
        kv: KvHandle,
        at: ReadAt,
        spans: Vec<Span>,
        direction: Direction,
        limit: u64,
    ) -> Walk {
        let place = match direction {
            Direction::Forward => Place::Start,
            Direction::Backward => Place::End,
        };
        Walk { kv, at, spans, place, limit, cursor: None }
    }

    /// Goes on from a place.
    pub fn go_to(&mut self, place: Place) {
        self.place = place;
        self.cursor = None;
    }

    /// Where it is.
    pub fn place(&self) -> &Place {
        &self.place
    }

    /// What is left of a span from the place the walk is at.
    fn rest(&self, span: usize, direction: Direction) -> Span {
        let whole = self.spans[span].clone();
        match (&self.place, direction) {
            (Place::At(at, key), Direction::Forward) if *at == span => {
                let mut start = key.clone();
                start.push(0);
                Span { start, ..whole }
            }
            (Place::At(at, key), Direction::Backward) if *at == span => {
                Span { end: key.clone(), ..whole }
            }
            _ => whole,
        }
    }

    /// The span to read first in a direction.
    fn span(&self, direction: Direction) -> Option<usize> {
        match (&self.place, direction) {
            (Place::At(span, _), _) => Some(*span),
            (Place::Start, Direction::Forward) => Some(0),
            (Place::End, Direction::Backward) => self.spans.len().checked_sub(1),
            _ => None,
        }
    }

    /// What is left going forward from the place it is at, each span with its number.
    pub fn left(&self) -> VecDeque<(usize, Span)> {
        let first = self.span(Direction::Forward).unwrap_or(self.spans.len());
        (first..self.spans.len()).map(|i| (i, self.rest(i, Direction::Forward))).collect()
    }

    /// The next key in a direction with its value.
    pub fn next(&mut self, direction: Direction) -> SqlResult<Option<(Vec<u8>, KvValue)>> {
        let Some((at, key, value)) = self.step(direction)? else { return Ok(None) };
        self.place = Place::At(at, key.clone());
        Ok(Some((key, value)))
    }

    /// Reads up to so many keys in a direction, each with its place and its value.
    pub fn read(
        &mut self,
        direction: Direction,
        most: usize,
    ) -> SqlResult<Vec<(usize, Vec<u8>, KvValue)>> {
        let mut found = Vec::new();
        while found.len() < most {
            match self.step(direction)? {
                Some(entry) => found.push(entry),
                None => return Ok(found),
            }
        }
        if let Some((at, key, _)) = found.last() {
            self.place = Place::At(*at, key.clone());
        }
        Ok(found)
    }

    /// The next key with its span and its value. The place stays where it was, unless there are no more.
    fn step(&mut self, direction: Direction) -> SqlResult<Option<(usize, Vec<u8>, KvValue)>> {
        if self.cursor.as_ref().is_some_and(|(_, _, d)| *d != direction) {
            self.cursor = None;
        }
        let first = match &self.cursor {
            Some((_, span, _)) => Some(*span),
            None => self.span(direction),
        };
        let mut span = first.filter(|s| *s < self.spans.len());
        while let Some(at) = span {
            if self.cursor.is_none() {
                let opts = ScanOpts { direction, limit: self.limit };
                let rest = self.rest(at, direction);
                let cursor = self.kv.borrow_mut().scan(rest, self.at, opts)?;
                self.cursor = Some((cursor, at, direction));
            }
            let found = match &mut self.cursor {
                Some((cursor, ..)) => cursor.next()?,
                None => None,
            };
            if let Some((key, value)) = found {
                return Ok(Some((at, key, value)));
            }
            self.cursor = None;
            span = match direction {
                Direction::Forward => Some(at + 1).filter(|n| *n < self.spans.len()),
                Direction::Backward => at.checked_sub(1),
            };
        }
        self.place = match direction {
            Direction::Forward => Place::End,
            Direction::Backward => Place::Start,
        };
        Ok(None)
    }
}
