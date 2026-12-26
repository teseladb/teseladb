//! The cluster as a session of the relational layer sees it: everything it needs, it asks the simulator.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use teseladb_hlc::Hlc;
use teseladb_range::changed::{ChangedPage, Since};
use teseladb_range::host::{RangeError, Reply};
use teseladb_range::push::TxnView;
use teseladb_range::pushdown::{self, Program, Room};
use teseladb_rel_catalog::lease::Notices;
use teseladb_rel_core::{Oid, SqlError, SqlResult, states};
use teseladb_rel_session::node::{Activity, Answer as PeerAnswer, Ask as PeerAsk, Peers};
use teseladb_rel_session::stat::table::Counted;
use teseladb_rel_txn::deadlock::{SessionView, Wait};
use teseladb_rel_txn::locks::Object;
use teseladb_rel_txn::locks::node::{Blocked, NodeAsk, Owner};
use teseladb_rel_txn::port::{Ask, Cluster, Held, Page, Pieces, Read, Then};
use teseladb_rel_txn::snapshot::Exported;
use teseladb_rel_txn::xid::snapshot::PgSnapshot;

use crate::sql_session::{Closed, Link};

/// The most rows of a page of what is taken away.
const PAGE: usize = 500;
/// How long to wait for a range that does not answer, in milliseconds.
const PAUSE_MS: u64 = 20;

/// What a session asks.
pub enum Question<R> {
    /// Its next plan, after what it tells of the last one.
    Next(R),
    /// From here on the transaction may commit.
    Ending,
    Now,
    /// A mark, once its node may give them.
    Mark,
    Reach(Hlc),
    Send(Vec<Ask>),
    Soon(Vec<Ask>),
    PostAfter(Ask, Then),
    Post(Vec<Ask>),
    Get(Vec<Vec<u8>>, Read),
    Scan(Vec<u8>, Vec<u8>, Read, usize, bool),
    /// The rows of an interval that changed since a mark.
    Changed(Vec<u8>, Vec<u8>, Read, Since, usize),
    /// A number for its transaction, and whether others see that it has it.
    AssignXid {
        shown: bool,
    },
    EndXid(u64, Hlc),
    LeaveXid,
    RunningAt(Hlc),
    NextXid,
    Lock(NodeAsk, bool),
    Unlock(NodeAsk, bool),
    Locks,
    /// To take away what some keys have, outside any transaction.
    Erase(Vec<Vec<u8>>),
    /// Of every node that is alive, or something to tell them.
    Peers(Box<PeerAsk>),
    /// What the node was told of the changes of the schema of a database.
    Changes(Oid),
    /// What the session tells of itself.
    Note(Box<Activity>),
    Waiting(Option<Wait>),
    Sessions,
    Sleep(u64),
}

/// What it is answered.
pub enum Answered<P> {
    Done,
    Plan(P),
    Now(Hlc),
    Sent(Vec<Result<Reply, RangeError>>),
    Values(Result<Vec<Option<Vec<u8>>>, RangeError>),
    Page(Result<Page, RangeError>),
    Changed(Result<Option<ChangedPage>, RangeError>),
    Xid(u64),
    Snapshot(PgSnapshot),
    Blocked(Vec<Blocked>),
    Locks(Vec<(Object, Owner, u8)>),
    Sessions(Vec<SessionView>),
    Peers(Vec<PeerAnswer>),
    Changes(Notices),
}

/// Who a session is.
#[derive(Clone, Copy, Debug)]
pub struct Who {
    /// Its number, which no other has.
    pub session: u64,
    /// That of its backend.
    pub backend: i32,
    /// The place it takes, which was of others before it.
    pub seat: usize,
}

/// The cluster as a session sees it.
pub struct Remote<P, R> {
    link: Rc<Link<Question<R>, Answered<P>>>,
    pub who: Who,
    /// Whether it is of the session a core has besides that of its client, which nobody sees.
    is_aside: bool,
    range_ends: Vec<Vec<u8>>,
    uncertain_ms: u64,
    last: Rc<Cell<Hlc>>,
    /// Whether that is now: time goes by only while the session waits for something.
    is_now: Rc<Cell<bool>>,
    activity: RefCell<Activity>,
}

/// The number of the other session of a core, by that of its client.
pub fn aside(session: u64) -> u64 {
    session | 1 << 63
}

fn closed() -> SqlError {
    SqlError::new(states::ADMIN_SHUTDOWN, "the node is gone")
}

/// Asks and takes the answer of its kind.
macro_rules! ask {
    ($me:expr, $question:expr, $answer:ident) => {
        match $me.ask_link($question) {
            Ok(Answered::$answer(answer)) => Ok(answer),
            _ => Err(closed()),
        }
    };
}

impl<P, R> Remote<P, R> {
    pub fn new(
        link: Link<Question<R>, Answered<P>>,
        who: Who,
        range_ends: Vec<Vec<u8>>,
        uncertain_ms: u64,
    ) -> Remote<P, R> {
        let last = Rc::new(Cell::new(Hlc { physical: 0, logical: 0 }));
        let activity = Activity { backend: who.backend, ..Activity::default() };
        let activity = RefCell::new(activity);
        let (link, is_now, is_aside) = (Rc::new(link), Rc::default(), false);
        Remote { link, who, is_aside, range_ends, uncertain_ms, last, is_now, activity }
    }

    /// The cluster for the other session of the core. It has its own locks, and its transactions are not those of the client.
    pub fn aside(&self) -> Remote<P, R> {
        Remote {
            link: self.link.clone(),
            who: Who { session: aside(self.who.session), ..self.who },
            is_aside: true,
            range_ends: self.range_ends.clone(),
            uncertain_ms: self.uncertain_ms,
            last: self.last.clone(),
            is_now: self.is_now.clone(),
            activity: RefCell::default(),
        }
    }

    fn ask_link(&self, question: Question<R>) -> Result<Answered<P>, Closed> {
        if !matches!(question, Question::Now | Question::Changes(_) | Question::Note(_)) {
            self.is_now.set(false);
        }
        self.link.ask(question)
    }

    /// Tells how the last plan went and waits for the next one; `None` once the simulator closes the session.
    pub fn next(&self, report: R) -> Option<P> {
        ask!(self, Question::Next(report), Plan).ok()
    }

    /// From here on the transaction may commit.
    pub fn ending(&self) -> SqlResult<()> {
        self.tell(Question::Ending)
    }

    /// Whether the simulator closed the session: nothing answers it any more.
    pub fn is_closed(&self) -> bool {
        self.link.is_closed()
    }

    pub fn stack_left(&self) -> usize {
        self.link.stack_left()
    }

    fn change(&self, change: impl FnOnce(&mut Activity)) {
        if self.is_aside {
            return;
        }
        let mut activity = self.activity.borrow_mut();
        change(&mut activity);
        let _ = self.tell(Question::Note(Box::new(activity.clone())));
        // Its node adds it.
        activity.counted = Counted::default();
    }

    fn tell(&self, question: Question<R>) -> SqlResult<()> {
        self.ask_link(question).map(drop).map_err(|_| closed())
    }
}

fn not_here<T>(what: &str) -> SqlResult<T> {
    Err(SqlError::unsupported(format!("the simulator has no {what}")))
}

impl<P, R> Cluster for Remote<P, R> {
    fn now(&self) -> Hlc {
        if !self.is_now.get()
            && let Ok(now) = ask!(self, Question::Now, Now)
        {
            self.last.set(now);
            self.is_now.set(true);
        }
        self.last.get()
    }
    fn keep_alive(&self, _: &std::rc::Rc<teseladb_rel_txn::client::Pulse>) {
        // One that waits for a range longer than a transaction may be silent finds itself undone, as one of a node that was
        // cut off: the faults of the simulator last less than that.
    }
    fn mark(&self) -> SqlResult<Hlc> {
        let mark = ask!(self, Question::Mark, Now).map_err(|_| closed())?;
        self.last.set(mark);
        self.is_now.set(true);
        Ok(mark)
    }
    fn uncertain_ms(&self) -> u64 {
        self.uncertain_ms
    }
    fn reach(&self, at: Hlc) -> SqlResult<()> {
        self.tell(Question::Reach(at))
    }
    fn range_end(&self, key: &[u8]) -> SqlResult<Vec<u8>> {
        Ok(self.range_ends.iter().find(|end| key < end.as_slice()).cloned().unwrap_or_default())
    }
    fn forget_route(&self, _: &[u8]) {}
    fn send(&self, asks: Vec<Ask>) -> SqlResult<Vec<Result<Reply, RangeError>>> {
        ask!(self, Question::Send(asks), Sent)
    }
    fn send_soon(&self, asks: Vec<Ask>) -> SqlResult<Vec<Result<Reply, RangeError>>> {
        ask!(self, Question::Soon(asks), Sent)
    }
    fn post_after(&self, ask: Ask, then: Then) {
        // A session that is closed posts nothing, as any message that is lost.
        let _ = self.tell(Question::PostAfter(ask, then));
    }
    fn post(&self, asks: Vec<Ask>) {
        let _ = self.tell(Question::Post(asks));
    }
    fn get(
        &self,
        keys: &[Vec<u8>],
        read: &Read,
    ) -> SqlResult<Result<Vec<Option<Vec<u8>>>, RangeError>> {
        ask!(self, Question::Get(keys.to_vec(), read.clone()), Values)
    }
    fn scan(
        &self,
        (start, end): (&[u8], &[u8]),
        read: &Read,
        limit: usize,
        backward: bool,
    ) -> SqlResult<Result<Page, RangeError>> {
        let (start, end) = (start.to_vec(), end.to_vec());
        ask!(self, Question::Scan(start, end, read.clone(), limit, backward), Page)
    }
    fn clear(&self, (start, end): (&[u8], &[u8])) -> SqlResult<()> {
        let mut from = start.to_vec();
        loop {
            let border = self.range_end(&from)?;
            let ends = border.is_empty() || border.as_slice() >= end;
            let to = if ends { end } else { border.as_slice() };
            let read = Read { ts: self.mark()?, uncertain_to: None, view: TxnView::default() };
            let Ok((rows, next)) = self.scan((&from, to), &read, PAGE, false)? else {
                self.sleep_ms(PAUSE_MS)?;
                continue;
            };
            let keys: Vec<_> = rows.into_iter().map(|(key, _)| key).collect();
            let erased = ask!(self, Question::Erase(keys), Sent)?;
            from = match next {
                // What was not taken away is found again.
                _ if erased.iter().any(Result::is_err) => {
                    self.sleep_ms(PAUSE_MS)?;
                    continue;
                }
                Some(next) => next,
                None if ends => return Ok(()),
                None => border,
            };
        }
    }
    /// What is there now, counted row by row. What a transaction still has to take away is not counted.
    fn held(&self, (start, end): (&[u8], &[u8]), view: &TxnView) -> SqlResult<Held> {
        let (mut held, mut from) = (Held::default(), start.to_vec());
        loop {
            let border = self.range_end(&from)?;
            let ends = border.is_empty() || border.as_slice() >= end;
            let to = if ends { end } else { border.as_slice() };
            let read = Read { ts: self.mark()?, uncertain_to: None, view: view.clone() };
            let next = match self.scan((&from, to), &read, PAGE, false)? {
                Ok((rows, next)) => {
                    held.keys += rows.len() as u64;
                    held.bytes += rows.iter().map(|(k, v)| (k.len() + v.len()) as u64).sum::<u64>();
                    next
                }
                Err(_) => None,
            };
            from = match next {
                Some(next) => next,
                None if ends => return Ok(held),
                None => border,
            };
        }
    }
    fn scan_rows_columns(
        &self,
        _: (&[u8], &[u8]),
        _: &Read,
        _: usize,
    ) -> SqlResult<Option<Result<Pieces, RangeError>>> {
        Ok(None)
    }
    fn pushdown(
        &self,
        _: (&[u8], &[u8]),
        _: &Read,
        _: &Program,
        _: Room,
    ) -> SqlResult<Option<Result<pushdown::Page, RangeError>>> {
        Ok(None)
    }
    fn changed_rows(
        &self,
        (start, end): (&[u8], &[u8]),
        read: &Read,
        since: Since,
        limit: usize,
    ) -> SqlResult<Result<Option<ChangedPage>, RangeError>> {
        let (start, end) = (start.to_vec(), end.to_vec());
        ask!(self, Question::Changed(start, end, read.clone(), since, limit), Changed)
    }
    fn assign_xid(&self) -> SqlResult<u64> {
        let xid = ask!(self, Question::AssignXid { shown: !self.is_aside }, Xid)?;
        self.change(|a| a.xid = if a.xid == 0 { xid } else { a.xid });
        Ok(xid)
    }
    fn end_xid(&self, xid: u64, at: Hlc) {
        self.change(|a| a.xid = if a.xid == xid { 0 } else { a.xid });
        let _ = self.tell(Question::EndXid(xid, at));
    }
    fn leave_xid(&self, _: u64) {
        self.change(|a| a.xid = 0);
        let _ = self.tell(Question::LeaveXid);
    }
    fn running_at(&self, at: Hlc) -> SqlResult<PgSnapshot> {
        ask!(self, Question::RunningAt(at), Snapshot)
    }
    fn next_xid(&self) -> SqlResult<u64> {
        ask!(self, Question::NextXid, Xid)
    }
    fn export(&self, _: Exported) -> SqlResult<String> {
        not_here("exported snapshots")
    }
    fn forget_export(&self, _: &str) {}
    fn exported(&self, _: &str) -> SqlResult<Option<Exported>> {
        Ok(None)
    }
    fn session(&self) -> u64 {
        self.who.session
    }
    fn lock(&self, ask: NodeAsk, everywhere: bool) -> SqlResult<Vec<Blocked>> {
        ask!(self, Question::Lock(ask, everywhere), Blocked)
    }
    fn lock_alive(
        &self,
        ask: NodeAsk,
        everywhere: bool,
        _: &mut dyn FnMut() -> SqlResult<()>,
    ) -> SqlResult<Vec<Blocked>> {
        // The simulator answers for all the nodes in the same instant.
        self.lock(ask, everywhere)
    }
    fn unlock(&self, ask: NodeAsk, everywhere: bool) {
        let _ = self.tell(Question::Unlock(ask, everywhere));
    }
    fn locks(&self) -> SqlResult<Vec<(Object, Owner, u8)>> {
        ask!(self, Question::Locks, Locks)
    }
    fn waiting(&self, wait: Option<Wait>) {
        if !self.is_aside {
            let _ = self.tell(Question::Waiting(wait));
        }
    }
    fn sessions(&self) -> SqlResult<Vec<SessionView>> {
        ask!(self, Question::Sessions, Sessions)
    }
    fn sleep_ms(&self, ms: u64) -> SqlResult<()> {
        let slept = self.tell(Question::Sleep(ms));
        if slept.is_err() {
            // Nobody tells the time any more, and who waits for a moment has to see it come.
            let last = self.last.get();
            self.last.set(Hlc { physical: last.physical + ms, ..last });
        }
        slept
    }
}

impl<P, R> Peers for Remote<P, R> {
    fn ask(&self, ask: &PeerAsk) -> SqlResult<Vec<PeerAnswer>> {
        ask!(self, Question::Peers(Box::new(ask.clone())), Peers)
    }
    fn tell(&self, ask: &PeerAsk) {
        // A session that is closed tells nothing.
        let _ = self.ask(ask);
    }
    fn changes(&self, database: Oid) -> Notices {
        // A session that is closed hears of nothing.
        let unheard = Notices { since: None, ..Notices::default() };
        ask!(self, Question::Changes(database), Changes).unwrap_or(unheard)
    }
    fn notified(&self, _: Oid) -> u64 {
        0
    }
    fn hear(&self, _: Oid, _: i32, _: Option<u64>) {}
    fn round(&self) -> u64 {
        // A simulated cluster has a few nodes.
        0
    }
    fn note(&self, _: i32, change: &mut dyn FnMut(&mut Activity)) {
        self.change(change);
    }
}
