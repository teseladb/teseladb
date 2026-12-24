//! Reads of several spans outside a transaction sent together (010 T053): each span's read goes to
//! the range that holds it at once and the answers are awaited after, so the reads take one round
//! instead of one round each. A command that reads several ranges at its own mark sends them so
//! too, each read at that mark (005 FR-044). A span that more than one range holds, a read at a
//! mark the client gave or with a read preference, and a read that does not come back with rows
//! (an intent, a range that moved, a leader that changed) go on their own with every rule of
//! [`Backend::scan`](teseladb_wire::commands::Backend::scan), backward as
//! [`Backend::scan_back`](teseladb_wire::commands::Backend::scan_back).

use std::sync::Arc;
use std::time::Instant;
use teseladb_io::engine::answer as mpsc;

use teseladb_io::engine::CoreInput;
use teseladb_range::host::RangeError;
use teseladb_range::read::ReadConcern;
use teseladb_router::read_pref::{Mode, ReadPreference};
use teseladb_types::NodeId;
use teseladb_wire::commands::{Rows, Span};
use teseladb_wire::error::CommandError;

use super::{ServerBackend, scan_req};
use crate::data::{DataReply, DataReq};
use crate::data_wire::{RemoteReply, RemoteReq};
use crate::logic::NodeMsg;

/// The answer of one span of [`ServerBackend::scan_together`].
enum Answer {
    /// Read on this thread.
    Ready(Rows),
    /// Sent to its core, whose answer comes on the channel.
    Sent(mpsc::Receiver<Result<DataReply, RangeError>>),
    /// Read on its own after the others.
    Alone,
}

impl ServerBackend {
    /// Whether the reads of this command go to the leaders at the latest mark, which a read of
    /// several spans sends together.
    pub(super) fn plain_reads(&self) -> bool {
        self.read_mark.is_none() && self.read_pref.as_ref().is_none_or(|p| p.mode == Mode::Primary)
    }

    /// Sends the read of each span that one range holds to that range, then waits for every
    /// answer: the rows of each span, `None` for one that goes again on its own.
    fn scan_together(&mut self, spans: &[Span], concern: ReadConcern) -> Vec<Option<Rows>> {
        let until = self.until();
        let prefer = (self.read_pref.clone(), self.h.node, self.h.routes.tags());
        let at = self.own_at();
        let mut waiting = Vec::with_capacity(spans.len());
        for s in spans {
            // On this thread when the span's range published a view that serves it (005
            // FR-028); the others go to their cores. A read backward ends at the span's start.
            let whole = if s.backward { &s.start } else { &s.end };
            if let Some((stop, rows)) =
                self.scan_outside_at((&s.start, &s.end), (s.limit, s.backward), concern, at)
                && stop == *whole
            {
                waiting.push(Answer::Ready(rows));
                continue;
            }
            waiting.push(self.send_scan(s, &prefer, concern).map_or(Answer::Alone, Answer::Sent));
        }
        waiting
            .into_iter()
            .map(|a| match a {
                Answer::Ready(rows) => Some(rows),
                Answer::Alone => None,
                Answer::Sent(rx) => {
                    match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                        Ok(Ok(DataReply::Remote(RemoteReply::Rows(rows)))) => Some(rows),
                        _ => None,
                    }
                }
            })
            .collect()
    }

    /// Sends the read of span `s` to the range that holds it whole; `None` when no one range
    /// does or its core cannot take it.
    fn send_scan(
        &self,
        s: &Span,
        prefer: &(Option<ReadPreference>, NodeId, Arc<crate::routes::NodeTags>),
        concern: ReadConcern,
    ) -> Option<mpsc::Receiver<Result<DataReply, RangeError>>> {
        let entry = self.h.routes.lookup(&s.start)?;
        let within = entry.end.is_empty() || s.end.as_slice() <= entry.end.as_slice();
        let limit = u32::try_from(s.limit).ok().filter(|_| within)?;
        let span = (s.start.clone(), s.end.clone(), limit);
        let led_here = self
            .h
            .views
            .get(usize::from(entry.core))
            .is_some_and(|views| views.get(entry.group).is_some());
        let req = match self.own_at() {
            // A range another node leads: the read at the mark goes to that leader, which this
            // node's core forwards it to. Asked of this node's replica, it waited for a closed
            // mark to cover a mark of now (005 FR-044; 62,490 such scans on the node of the
            // clients in a pass of the load on three nodes, 002 `k2`).
            Some(at) if !led_here => RemoteReq::ReadWith {
                key: span.0,
                scan: Some((span.1, limit)),
                backward: s.backward,
                at: Some(at),
                concern,
                view: teseladb_range::push::TxnView::default(),
                uncertain_to: None,
            },
            // At the command's own mark, on the leader, as the scan of a SQL statement at its mark
            // (025 T074b): the cores read the spans of every partition at once, where this thread
            // read them from their views one after the other (005 FR-044: an aggregation by an
            // index of the one-node load took 4.10 ms where it took 3.02 without the mark, pass
            // xf3).
            Some(at) => RemoteReq::FollowerScan {
                start: span.0,
                end: span.1,
                limit,
                max_stale_ms: None,
                nodes: vec![(self.h.node, true)],
                backward: s.backward,
                at: Some(at),
            },
            None => scan_req(prefer, &entry, span, (concern, s.backward)),
        };
        let (tx, rx) = mpsc::channel();
        let msg = NodeMsg::Data(DataReq::Remote(entry.group, req), tx);
        self.cores.get(usize::from(entry.core))?.send(CoreInput::App(self.to_core(msg))).ok()?;
        Some(rx)
    }

    /// [`Backend::scan_spans`](teseladb_wire::commands::Backend::scan_spans): the spans
    /// together, each in its direction, and on its own each one without rows.
    pub(super) fn spans_together(
        &mut self,
        spans: &[Span],
        concern: ReadConcern,
    ) -> Result<Vec<Rows>, CommandError> {
        let together = self.plain_reads() || self.own_at().is_some();
        if !together || spans.len() < 2 {
            return spans.iter().map(|s| self.span_alone(s, concern)).collect();
        }
        let answers = self.scan_together(spans, concern);
        spans
            .iter()
            .zip(answers)
            .map(|(s, rows)| match rows {
                Some(rows) => Ok(rows),
                None => self.span_alone(s, concern),
            })
            .collect()
    }

    /// The stored rows of span `s` read on its own, in its direction.
    fn span_alone(&mut self, s: &Span, concern: ReadConcern) -> Result<Rows, CommandError> {
        match s.backward {
            true => self.scan_back_stored(&s.start, &s.end, s.limit, concern),
            false => self.scan_stored(&s.start, &s.end, s.limit, concern),
        }
    }

    /// The documents of a collection from the counts of the ranges of `[start, end)` (007
    /// FR-039), asked of every range at once and added up (H-004 of the native tests: one
    /// round instead of one round each); `None` when a range does not answer with exact counts,
    /// its core cannot take the request or its leader moved, and the count goes range by range.
    pub(super) fn doc_count_together(
        &self,
        (tenant, collection): (u32, u32),
        (start, end): (&[u8], &[u8]),
    ) -> Option<u64> {
        let until = self.until();
        let mut waiting = Vec::new();
        let mut from = start.to_vec();
        loop {
            let entry = self.h.routes.lookup(&from)?;
            let (tx, rx) = mpsc::channel();
            let span = crate::routes::count_span(self.h.routes.spanned_counts(), &entry);
            let req = RemoteReq::DocCount { tenant, collection, span };
            let msg = NodeMsg::Data(DataReq::Remote(entry.group, req), tx);
            self.cores
                .get(usize::from(entry.core))?
                .send(CoreInput::App(self.to_core(msg)))
                .ok()?;
            waiting.push(rx);
            if entry.end.is_empty() || entry.end.as_slice() >= end {
                break;
            }
            from = entry.end;
        }
        let mut total = 0u64;
        for rx in waiting {
            match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Ok(DataReply::Remote(RemoteReply::DocCount { n: Some(n) }))) => {
                    total = total.saturating_add(n);
                }
                _ => return None,
            }
        }
        Some(total)
    }
}
