//! What each worker did of a node, which is kept apart until the rest of the node is written. Translated from
//! commands/explain.c of the reference (see NOTICE).

use teseladb_rel_nodes::instrument::NodeReport;

use super::format::{Output, Saved};
use super::node::Writer;

/// How much deeper a worker is than its node.
const DEPTH: usize = 2;

/// The texts of the workers of a node.
#[derive(Default)]
pub(super) struct Workers(Vec<Option<(String, Saved)>>);

impl Workers {
    /// `ExplainCreateWorkersState`.
    pub fn new(count: usize) -> Workers {
        Workers((0..count).map(|_| None).collect())
    }

    /// Writes them: `ExplainFlushWorkersState`.
    pub fn flush(self, out: &mut Output) {
        out.open("Workers", Some("Workers"), false);
        for (text, _) in self.0.into_iter().flatten() {
            out.open("Worker", None, true);
            out.push(&text);
            out.close("Worker", true);
        }
        out.close("Workers", false);
    }
}

impl Writer<'_> {
    /// Writes something of a worker: `ExplainOpenWorker` and `ExplainCloseWorker`. When the workers are hidden it goes with
    /// what the session did.
    fn worker(&mut self, n: usize, write: impl FnOnce(&mut Self)) {
        let Some(slot) = self.workers.as_mut().and_then(|w| w.0.get_mut(n)) else {
            write(self);
            return;
        };
        let started = slot.take();
        let main = std::mem::take(&mut self.out.text);
        if let Some((text, saved)) = started {
            self.out.text = text;
            self.out.restore(DEPTH, saved);
        } else {
            self.out.open_aside(None, DEPTH);
            if !self.out.is_text() {
                self.out.number("Worker Number", None, n);
            }
        }
        if self.out.is_text() {
            if self.out.text.is_empty() {
                self.out.indent_text();
                self.out.push(&format!("Worker {n}:  "));
            }
            self.out.indent += 1;
        }
        write(self);
        let saved = self.out.save(DEPTH);
        if self.out.is_text() {
            // A line without an end only has the name of the worker.
            let whole = self.out.text.rfind('\n').map_or(0, |i| i + 1);
            self.out.text.truncate(whole);
            self.out.indent -= 1;
        }
        let text = std::mem::replace(&mut self.out.text, main);
        if let Some(slot) = self.workers.as_mut().and_then(|w| w.0.get_mut(n)) {
            *slot = Some((text, saved));
        }
    }

    /// Writes something of each worker that has it.
    pub(super) fn each_worker(
        &mut self,
        did: &NodeReport,
        has: impl Fn(&NodeReport) -> bool,
        write: impl Fn(&mut Self, &NodeReport),
    ) {
        for (n, worker) in did.workers.iter().enumerate().filter(|(_, w)| has(w)) {
            self.worker(n, |this| write(this, worker));
        }
    }
}
