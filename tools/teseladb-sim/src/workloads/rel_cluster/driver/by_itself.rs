//! What the sessions of a node do in the place of the leader of a range when it is of their node, as those of the server
//! always try: they read rows from what it publishes (033 FR-016), and write and lock what may stay in its memory
//! (033 FR-021).

use std::sync::Arc;

use teseladb_range::ack::WriteConcern;
use teseladb_range::host::{Reply, TxnOp};
use teseladb_range::rows::RowOp;
use teseladb_range::view::RangeView;
use teseladb_range::view::rows::Rows;
use teseladb_range::view::writes::{Asks, Looked};
use teseladb_rel_txn::port::{Ask, Page, Read};
use teseladb_types::Nanos;

use super::{ALARM, Asker, ByThemselves, Driver};
use crate::world::{Event, World};

/// How often a session tries: the leader gets some of what could be done without it too.
const BY_ITSELF: f64 = 0.8;
/// How long goes by at most, in microseconds, between what a session reads of some keys and what it changes in them: the
/// core of their range does meanwhile whatever it has to do.
const BETWEEN_US: u64 = 400;
/// How often it goes on with the next thing that happens in the cluster, before the leader is told of it.
const AT_ONCE: f64 = 0.5;

/// A request that a session does by itself, once it has read its keys.
pub(super) struct Holding {
    /// When it goes on.
    at: Nanos,
    view: Arc<RangeView>,
    looked: Looked,
    /// The wall clock of its node when it began.
    wall_ms: u64,
    ask: Ask,
    wc: WriteConcern,
    pub(super) asker: Asker,
}

impl ByThemselves {
    fn leave(&mut self, why: Asks) {
        *self.asked.entry(why.label()).or_default() += 1;
    }
}

impl<P: Send + 'static, R: Send + 'static> Driver<P, R> {
    /// The first rows of an interval, `limit` at most, if a session of a node may read them by itself.
    pub(super) fn read_here(
        &mut self,
        w: &mut World,
        node: u32,
        (start, end): (&[u8], &[u8]),
        read: &Read,
        (limit, backward): (usize, bool),
    ) -> Option<Page> {
        // One that looks for what is newer than its mark needs the leader.
        let looks_ahead = read.uncertain_to.is_some_and(|to| to > read.ts);
        if looks_ahead || !w.rng.chance(BY_ITSELF) {
            return None;
        }
        let (g, now) = (self.group(start), w.local(node));
        let rows = Rows { span: (start, end), at: read.ts, view: &read.view, limit, backward };
        let host = self.hosts.get_mut(&node)?;
        let page = host.views().rows(g, self.caches.entry(node).or_default(), &rows, || now)?;
        host.read_outside(g, now);
        self.by_themselves.reads += 1;
        Some(page)
    }

    /// Sends a request of a session to the leader of its range, or begins to do it in its place.
    pub(super) fn send_or_hold(&mut self, w: &mut World, ask: Ask, wc: WriteConcern, asker: Asker) {
        let Some((view, looked)) = self.look(w, &ask, asker.node) else {
            return self.send(w, ask, wc, asker);
        };
        let latest = w.now() + Nanos::from_micros(w.rng.range(0, BETWEEN_US));
        w.schedule(latest, Event::Client { client: ALARM });
        let at = if w.rng.chance(AT_ONCE) { w.now() } else { latest };
        let wall_ms = self.time(w, asker.node).physical;
        self.holding.push(Holding { at, view, looked, wall_ms, ask, wc, asker });
    }

    fn look(&mut self, w: &mut World, ask: &Ask, node: u32) -> Option<(Arc<RangeView>, Looked)> {
        let op = match &ask.op {
            TxnOp::Rows(op) if matches!(**op, RowOp::Write { .. } | RowOp::Lock { .. }) => op,
            _ => return None,
        };
        let view = self.hosts.get(&node).and_then(|h| h.views().get(self.group(&ask.at)));
        let cache = self.caches.entry(node).or_default();
        let looked = view.ok_or(Asks::NoView).and_then(|view| {
            let looked = view.look(cache, op)?;
            Ok((view, looked))
        });
        let looked = looked.map_err(|why| self.by_themselves.leave(why)).ok()?;
        w.rng.chance(BY_ITSELF).then_some(looked)
    }

    /// Goes on with what the sessions do by themselves. What cannot be so goes to the leader.
    pub(super) fn hold(&mut self, w: &mut World) {
        let now = w.now();
        let (due, later) = std::mem::take(&mut self.holding).into_iter().partition(|h| h.at <= now);
        self.holding = later;
        for Holding { view, looked, wall_ms, ask, wc, asker, .. } in due {
            let (g, here) = (self.group(&ask.at), w.local(asker.node));
            let reply = match &ask.op {
                TxnOp::Rows(op) => view.take(op, looked, || here, wall_ms),
                _ => Err(Asks::Logged),
            };
            let reply = match reply {
                Ok(reply) => reply,
                Err(why) => {
                    self.by_themselves.leave(why);
                    self.send(w, ask, wc, asker);
                    continue;
                }
            };
            if let Some(host) = self.hosts.get_mut(&asker.node) {
                host.read_outside(g, here);
            }
            self.by_themselves.writes += 1;
            self.ready.push_back((asker, Ok(Reply::Rows(Box::new(reply)))));
            self.cut_off(w, g);
        }
    }
}
