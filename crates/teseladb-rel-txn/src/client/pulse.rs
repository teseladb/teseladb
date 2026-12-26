//! What says that a transaction goes on, whatever its client does (033 FR-004). The client is lent for as long as it waits,
//! so what its record has to hear is kept apart from it, and the cluster it is of says it.

use std::cell::{Cell, Ref, RefCell};
use std::rc::{Rc, Weak};

use teseladb_hlc::Hlc;
use teseladb_range::host::{RangeError, Reply};
use teseladb_range::intents::{TxnId, TxnStatus};
use teseladb_range::rows::Undone;
use teseladb_range::rows::record::RecordChange;
use teseladb_txn::record::{HEARTBEAT_EVERY_MS, Spans};

use super::change_of;
use crate::port::Ask;

/// What a transaction says of itself.
#[derive(Default)]
struct Said {
    /// Without one there is nothing to say.
    txn: Option<TxnId>,
    /// Whether it has a record. One that commits with one entry needs none: only one that takes long makes it here.
    is_recorded: bool,
    /// It is about to commit: it makes no record here any more.
    is_held: bool,
    /// When its record last heard of it.
    beat: Option<Hlc>,
    /// The keys with something of its own.
    spans: Spans,
    /// What it undid, as the last change of its record that was sent says: the record puts it in the place of what it had,
    /// and one that said less would bring back what was undone.
    undone: Undone,
    /// The attempt to end a prepared transaction that it is.
    attempt: Option<u32>,
}

/// The pulse of a transaction.
#[derive(Default)]
pub struct Pulse {
    said: RefCell<Said>,
    /// Whether what it says is on its way.
    is_sent: Cell<bool>,
    /// Whether a cluster keeps it.
    is_kept: Cell<bool>,
}

impl Pulse {
    /// The transaction has a record, or is about to.
    pub(super) fn begin(&self, txn: TxnId, now: Hlc, attempt: Option<u32>) {
        let mut said = self.said.borrow_mut();
        (said.txn, said.beat, said.attempt) = (Some(txn), Some(now), attempt);
    }

    /// What makes its record.
    pub(super) fn first(&self) -> RecordChange {
        RecordChange::Begin { read_ts: self.said.borrow().beat.unwrap_or_default() }
    }

    /// It has a record.
    pub(super) fn recorded(&self) {
        self.said.borrow_mut().is_recorded = true;
    }

    /// Whether it has a record.
    pub(super) fn is_recorded(&self) -> bool {
        self.said.borrow().is_recorded
    }

    /// Its client is about to commit it: without a record it says nothing from here on.
    pub(super) fn hold(&self) {
        self.said.borrow_mut().is_held = true;
    }

    /// There is nothing to say from here on.
    pub(super) fn end(&self) {
        self.said.borrow_mut().txn = None;
    }

    /// The keys with something of its own.
    pub(super) fn spans(&self) -> Ref<'_, Spans> {
        Ref::map(self.said.borrow(), |said| &said.spans)
    }

    /// Adds a key, before anything is sent to it.
    pub(super) fn touch(&self, key: &[u8]) {
        self.said.borrow_mut().spans.add(key);
    }

    /// A change of its record that says this of what it undid is about to go.
    pub(super) fn undid(&self, undone: &Undone) {
        self.said.borrow_mut().undone.clone_from(undone);
    }

    /// Whether its record has to hear of it at a time.
    pub(super) fn is_due(&self, now: Hlc) -> bool {
        let said = self.said.borrow();
        let since = |beat: Hlc| now.physical >= beat.physical.saturating_add(HEARTBEAT_EVERY_MS);
        let is_held = said.is_held && !said.is_recorded;
        !self.is_sent.get() && !is_held && said.txn.is_some() && said.beat.is_none_or(since)
    }

    /// Whether what it says is on its way. A late one would undo what the client says next of what it undid.
    pub(super) fn is_sent(&self) -> bool {
        self.is_sent.get()
    }

    /// What its record has to hear at a time, if it is time. Whoever sends it tells [`Pulse::heard`] once it is answered or
    /// no range will do it any more, and not before.
    fn due(&self, now: Hlc) -> Option<Ask> {
        if !self.is_due(now) {
            return None;
        }
        let said = self.said.borrow();
        let spans = said.spans.intervals();
        let change = match said.attempt {
            Some(number) => RecordChange::Attempting { number, spans },
            None if !said.is_recorded => self.first(),
            None => RecordChange::Heartbeat { spans, undone: said.undone.clone() },
        };
        let ask = change_of(said.txn?, change);
        self.is_sent.set(true);
        Some(ask)
    }

    /// What came of what was sent at a time. That another one ended it the client finds out by itself.
    pub fn heard(&self, sent: Hlc, answer: &Result<Reply, RangeError>) {
        self.is_sent.set(false);
        let Ok(Reply::Record(record)) = answer else { return };
        let mut said = self.said.borrow_mut();
        if said.txn != Some(record.txn) || record.status != TxnStatus::Pending {
            return;
        }
        // One that it just made has nothing of its keys: the next one says them, and is due already.
        if std::mem::replace(&mut said.is_recorded, true) {
            said.beat = Some(sent);
        }
    }

    /// Its record took something at a time.
    pub(super) fn beat(&self, at: Hlc) {
        self.said.borrow_mut().beat = Some(at);
    }
}

/// The pulses of the transactions of some clients, for the cluster they are of.
#[derive(Default)]
pub struct Pulses(RefCell<Vec<Weak<Pulse>>>);

impl Pulses {
    /// Keeps the pulse of a transaction for as long as its client does.
    pub fn keep(&self, pulse: &Rc<Pulse>) {
        if !pulse.is_kept.replace(true) {
            self.0.borrow_mut().push(Rc::downgrade(pulse));
        }
    }

    /// What the records have to hear at a time, of the transactions for which it is time. What came of each one goes to
    /// [`Pulse::heard`].
    pub fn due(&self, now: Hlc) -> Vec<(Rc<Pulse>, Ask)> {
        let mut kept = self.0.borrow_mut();
        kept.retain(|p| p.strong_count() > 0);
        let pulses = kept.iter().filter_map(Weak::upgrade);
        pulses.filter_map(|p| p.due(now).map(|ask| (p, ask))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_range::host::TxnOp;
    use teseladb_range::intents::{ABANDONED_AFTER_MS, Push, TxnRecord, push_txn};
    use teseladb_range::rows::RowOp;

    fn at(physical: u64) -> Hlc {
        Hlc { physical, logical: 0 }
    }

    /// The record of a transaction that has said nothing for some milliseconds, once somebody asked.
    fn record(silent: u64) -> TxnRecord {
        let push = Push::AbortIfAbandoned { intent_ts: at(1) };
        push_txn(None, TxnId(7), push, at(1 + silent)).unwrap()
    }

    fn change(ask: Ask) -> RecordChange {
        let TxnOp::Rows(op) = ask.op else { panic!("{ask:?}") };
        let RowOp::Record { op, .. } = *op else { panic!("{op:?}") };
        op
    }

    #[test]
    fn it_says_that_it_goes_on_only_when_it_is_time_and_until_its_record_hears_it() {
        let pulse = Pulse::default();
        assert!(pulse.due(at(9_000)).is_none(), "there is no transaction");
        pulse.begin(TxnId(7), at(1_000), None);
        pulse.recorded();
        let due = 1_000 + HEARTBEAT_EVERY_MS;
        assert!(pulse.due(at(due - 1)).is_none());
        assert!(pulse.due(at(due)).is_some());
        assert!(pulse.due(at(due)).is_none(), "one at a time");
        pulse.heard(at(due), &Err(RangeError::Timeout));
        assert!(pulse.due(at(due)).is_some());
        // Its record says that it was undone.
        pulse.heard(at(due), &Ok(Reply::Record(record(ABANDONED_AFTER_MS + 1))));
        assert!(pulse.due(at(due)).is_some());
        pulse.heard(at(due), &Ok(Reply::Record(record(0))));
        assert!(pulse.due(at(due)).is_none());
        pulse.end();
        assert!(pulse.due(at(due * 9)).is_none());
    }

    #[test]
    fn what_it_says_first_makes_its_record_and_the_next_names_its_keys() {
        let pulse = Pulse::default();
        pulse.begin(TxnId(7), at(1_000), None);
        pulse.touch(b"a");
        let now = at(1_000 + HEARTBEAT_EVERY_MS);
        assert_eq!(change(pulse.due(now).unwrap()), RecordChange::Begin { read_ts: at(1_000) });
        pulse.heard(now, &Err(RangeError::Timeout));
        assert!(!pulse.is_recorded());
        assert_eq!(change(pulse.due(now).unwrap()), RecordChange::Begin { read_ts: at(1_000) });
        pulse.heard(now, &Ok(Reply::Record(record(0))));
        assert!(pulse.is_recorded());
        let spans = vec![(b"a".to_vec(), b"a\0".to_vec())];
        let keys = RecordChange::Heartbeat { spans, undone: vec![] };
        assert_eq!(change(pulse.due(now).unwrap()), keys);
    }

    #[test]
    fn one_about_to_commit_says_nothing_unless_it_has_a_record() {
        let pulse = Pulse::default();
        pulse.begin(TxnId(7), at(0), None);
        pulse.hold();
        assert!(pulse.due(at(9_000)).is_none());
        pulse.recorded();
        assert!(pulse.due(at(9_000)).is_some());
    }

    #[test]
    fn it_says_what_the_client_said_last() {
        let pulse = Pulse::default();
        pulse.begin(TxnId(7), at(0), None);
        pulse.recorded();
        pulse.touch(b"a");
        pulse.undid(&vec![(2, 3)]);
        let spans = vec![(b"a".to_vec(), b"a\0".to_vec())];
        let said = change(pulse.due(at(5_000)).unwrap());
        assert_eq!(said, RecordChange::Heartbeat { spans: spans.clone(), undone: vec![(2, 3)] });
        pulse.heard(at(5_000), &Err(RangeError::Timeout));
        pulse.begin(TxnId(7), at(0), Some(4));
        let said = change(pulse.due(at(5_000)).unwrap());
        assert_eq!(said, RecordChange::Attempting { number: 4, spans });
    }
}
