//! What changed in a span since a mark (032 `Kv::changes`).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_hlc::Hlc;
use teseladb_range::changed::Changed;
use teseladb_rel_core::SqlResult;
use teseladb_rel_store::kv::{Kept, KvChange, KvChanges, ReadAt, Span};

use super::found;
use crate::client::{self, Client, Mark};

/// The most keys it asks for at a time.
const PAGE: usize = 1_000;

/// A read of what changed: it asks for the next keys when it has given the ones it had.
pub struct Changes {
    client: Rc<RefCell<Client>>,
    mark: Rc<Mark>,
    at: ReadAt,
    since: Hlc,
    left: Option<Span>,
    ready: VecDeque<Changed>,
    /// The lowest mark of its pages; `None` when a range no longer had the history.
    upto: Option<Hlc>,
}

impl Changes {
    pub fn new(
        client: Rc<RefCell<Client>>,
        (mark, at): (Rc<Mark>, ReadAt),
        span: Span,
        since: Hlc,
    ) -> Changes {
        let left = Some(span).filter(|s| !s.is_empty());
        let upto = Some(mark.ts());
        Changes { client, mark, at, since, left, ready: VecDeque::new(), upto }
    }

    /// Asks for the next keys; `false` when the range no longer has the history.
    pub fn read(&mut self) -> SqlResult<bool> {
        let Some(span) = self.left.take() else { return Ok(true) };
        let mut client = self.client.borrow_mut();
        let ends = (span.start.as_slice(), span.end.as_slice());
        let order = Some(self.at.order);
        let Some((page, next)) = client.changed(&self.mark, order, ends, (self.since, PAGE))?
        else {
            self.upto = None;
            return Ok(false);
        };
        self.upto = self.upto.map(|upto| upto.min(page.upto));
        self.ready.extend(page.rows);
        self.left = next.map(|start| Span { start, end: span.end });
        Ok(true)
    }
}

impl KvChanges for Changes {
    fn next(&mut self) -> SqlResult<Option<KvChange>> {
        while self.ready.is_empty() && self.left.is_some() {
            self.read()?;
        }
        let Some(Changed { key, value, own }) = self.ready.pop_front() else { return Ok(None) };
        let value = value.map(|stored| client::value(&stored, None)).transpose()?.map(found);
        Ok(Some(KvChange { key, value, own }))
    }

    fn upto(&self) -> Option<Kept> {
        let from = self.upto.filter(|_| self.left.is_none() && self.ready.is_empty())?;
        Some(Kept { from, seen: self.mark.ts() })
    }
}
