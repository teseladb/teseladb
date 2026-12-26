//! What the transactions ask of the cluster (033 FR-016). The server gives it over its router and its cores (036), and the
//! tests over ranges in memory. A method that waits does so inside.

use std::rc::Rc;

use teseladb_hlc::Hlc;
use teseladb_range::changed::{ChangedPage, Since};
use teseladb_range::changes::Versioned;
use teseladb_range::host::{RangeError, Reply, TxnOp};
use teseladb_range::intents::TxnId;
use teseladb_range::push::{Piece, TxnView};
use teseladb_range::pushdown::{self, Program, Room};
use teseladb_range::rows::{Left, Undone};
use teseladb_rel_core::error::{SqlError, SqlResult};
use teseladb_rel_store::index::derived::Derived;

use crate::client::Pulse;
use crate::deadlock::{SessionView, Wait};
use crate::locks::Object;
use crate::locks::node::{Blocked, NodeAsk, Owner};
use crate::size::{Sizes, Writes};
use crate::snapshot::Exported;
use crate::xid::snapshot::PgSnapshot;

/// A request for the range of a key. Its keys are all of that range as the sender knew it: one that a split cut answers
/// [`RangeError::OutOfRange`] and the sender cuts it again.
#[derive(Clone, Debug)]
pub struct Ask {
    /// The key that says which range.
    pub at: Vec<u8>,
    /// The request.
    pub op: TxnOp,
}

/// What a transaction left in one range, for the part of that range in a commit of several (033 FR-022).
#[derive(Clone, Debug)]
pub struct JointAsk {
    /// A key of the range.
    pub at: Vec<u8>,
    /// The transaction.
    pub txn: TxnId,
    /// All that it left there.
    pub left: Vec<Left>,
    /// The orders it undid.
    pub undone: Undone,
    /// No mark below this one.
    pub floor: Hlc,
}

impl JointAsk {
    /// Whether the transaction wrote something in the range: where it only locked rows, the commit writes nothing.
    #[must_use]
    pub fn writes(&self) -> bool {
        self.left.iter().any(|left| left.order.is_some())
    }
}

/// How a commit of several ranges ended.
#[derive(Debug)]
pub enum Together {
    /// Every range has its entry, at this mark.
    Committed(Hlc),
    /// A range refused before all of them were ready: none has anything of it.
    Refused,
    /// Some range did not say how it ended: it may have been made.
    Unknown(RangeError),
}

/// The way a transaction committed (033 FR-022).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitWay {
    /// With one entry, in the only range where it left something.
    OneRange,
    /// With an entry in each of its ranges, all at one mark.
    Joint,
    /// By its record.
    Record,
}

impl CommitWay {
    /// Every one of them.
    pub const ALL: [CommitWay; 3] = [CommitWay::OneRange, CommitWay::Joint, CommitWay::Record];

    /// Its name in the metrics.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            CommitWay::OneRange => "one_range",
            CommitWay::Joint => "joint",
            CommitWay::Record => "record",
        }
    }
}

/// A read of keys at a mark.
#[derive(Clone, Debug)]
pub struct Read {
    /// The mark.
    pub ts: Hlc,
    /// Up to where a version found above the mark may be from before the read began; `None` for a mark that is not of
    /// now.
    pub uncertain_to: Option<Hlc>,
    /// What the reader knows of the transactions.
    pub view: TxnView,
}

/// Some rows of an interval, and where to go on when there are more: a scan backward goes on below that key.
pub type Page = (Vec<(Vec<u8>, Vec<u8>)>, Option<Vec<u8>>);

/// The rows of an interval, those of whole blocks by their columns, and where to go on when there are more.
pub type Pieces = (Vec<Piece>, Option<Vec<u8>>);

/// What is sent once a request is answered.
pub type Then = Box<dyn FnOnce(Result<Reply, RangeError>) -> Vec<Ask> + Send>;

/// What an interval holds and where.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Held {
    /// The node that leads each of its ranges, in the order of the keys.
    pub leaders: Vec<u64>,
    /// The node of the session; 0 when it is not known.
    pub here: u64,
    /// About how many keys.
    pub keys: u64,
    /// Their bytes in the disks, of one copy.
    pub bytes: u64,
    /// Whether some part of it could not be read, and is not counted.
    pub is_cut: bool,
}

impl Held {
    /// Adds what the next range holds.
    pub fn add(&mut self, leader: Option<u64>, part: &Held) {
        self.leaders.extend(leader);
        self.keys += part.keys;
        self.bytes += part.bytes;
        self.is_cut |= part.is_cut;
    }
}

pub use teseladb_rel_store::kv::KvPart as Part;

/// What was committed in an interval between two marks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct History {
    /// The versions above the first mark, in the order of the keys and, those of a key, from the newest: none is above
    /// `resolved`.
    pub rows: Vec<Versioned>,
    /// Up to where nothing more can come: at most the last mark, and less while a transaction that may still commit
    /// below it has not ended, or when there was too much for one answer.
    pub resolved: Hlc,
}

impl History {
    /// That of an interval with nothing read yet, up to a mark.
    #[must_use]
    pub fn new(to: Hlc) -> History {
        History { rows: Vec::new(), resolved: to }
    }

    /// Adds what a range said: the versions up to a mark, and the mark of its oldest transaction in course.
    pub fn add(&mut self, rows: Vec<Versioned>, to: Hlc, oldest_intent: Option<Hlc>) {
        self.rows.extend(rows);
        let open = oldest_intent.map_or(to, |mark| to.min(before(mark)));
        self.resolved = self.resolved.min(open);
    }

    /// Leaves out what may be half there, once every range said its part.
    #[must_use]
    pub fn whole(mut self, from: Hlc) -> History {
        self.resolved = self.resolved.max(from);
        let resolved = self.resolved;
        self.rows.retain(|row| row.ts <= resolved);
        self
    }
}

/// The last mark below another.
#[must_use]
pub fn before(mark: Hlc) -> Hlc {
    match (mark.logical.checked_sub(1), mark.physical.checked_sub(1)) {
        (Some(logical), _) => Hlc { logical, ..mark },
        (None, Some(physical)) => Hlc { physical, logical: u32::MAX },
        (None, None) => mark,
    }
}

/// The cluster, as a session sees it.
///
/// Every node keeps a [`crate::locks::node::NodeLocks`]. One that starts gives no lock until it has the strong ones of
/// another ([`crate::locks::node::NodeLocks::strong`]), and what a session that is gone had is taken away. A node that does
/// not answer counts as one without locks only when its permission to use the catalog has run out (031).
pub trait Cluster {
    /// The clock of the node, to measure time with. It gives no mark: see [`Cluster::mark`].
    fn now(&self) -> Hlc;
    /// The mark of a read or a commit of now. While the wall clock of the node may not give marks (005 FR-006), it waits.
    ///
    /// # Errors
    ///
    /// The statement ran out of time or was cancelled meanwhile.
    fn mark(&self) -> SqlResult<Hlc> {
        Ok(self.now())
    }
    /// A transaction of the session begins. Its client is lent while it waits, so it is the cluster that says from time to
    /// time that it goes on (`Pulses`), as long as someone keeps its pulse: one that says nothing for too long is undone.
    fn keep_alive(&self, pulse: &Rc<Pulse>);
    /// How far above a mark of now a write may be from before it, in milliseconds: 0 while every mark of the cluster comes
    /// from one clock (008 FR-008).
    fn uncertain_ms(&self) -> u64;
    /// The highest clock of all the nodes, asked now: every commit that was answered before is below it. `None` when it
    /// cannot be known, because a node does not answer or nobody asks them.
    fn highest_clock(&self) -> SqlResult<Option<Hlc>> {
        Ok(None)
    }
    /// Waits until the wall clock of the node gets to a mark: only then may a commit at it be answered, so that whoever
    /// begins later sees it (008 FR-008). A clock that may not give marks does not get to any.
    fn reach(&self, at: Hlc) -> SqlResult<()>;
    /// The end of the range that holds a key, by the routes of the node; empty for the last one.
    fn range_end(&self, key: &[u8]) -> SqlResult<Vec<u8>>;
    /// Forgets the routes of a key: a range answered that it is not there.
    fn forget_route(&self, key: &[u8]);
    /// Sends requests at once and waits for the answer of each by a majority, in its place. It looks for the leader by itself.
    ///
    /// # Errors
    ///
    /// The statement was cancelled while it waited. What was sent may take effect.
    fn send(&self, asks: Vec<Ask>) -> SqlResult<Vec<Result<Reply, RangeError>>>;
    /// Sends requests as [`Cluster::send`] does, each answered once its leader has it in its log, before others do (`w: 1`
    /// without `j`): what it did may be lost with the leader.
    ///
    /// # Errors
    ///
    /// As those of [`Cluster::send`].
    fn send_soon(&self, asks: Vec<Ask>) -> SqlResult<Vec<Result<Reply, RangeError>>>;
    /// Commits a transaction that left something in several ranges with an entry in each one, all at one mark, when this
    /// node is the only replica of those ranges (033 FR-022). Without `soon` it answers once every entry is applied; with
    /// it, once each is in the log of its leader. A cluster that cannot do it says that it was refused.
    ///
    /// # Errors
    ///
    /// The statement was cancelled while it waited. The commit may have been made.
    fn commit_together(&self, _parts: Vec<JointAsk>, _soon: bool) -> SqlResult<Together> {
        Ok(Together::Refused)
    }
    /// A transaction of the session committed in this way, for whoever counts them.
    fn count_commit(&self, _way: CommitWay) {}
    /// Sends a request that is answered by a majority, without anyone waiting, and then what its answer asks for. It may be
    /// lost.
    fn post_after(&self, ask: Ask, then: Then);
    /// Sends requests nobody waits for. They may be lost.
    fn post(&self, asks: Vec<Ask>);
    /// The values of some keys of one range, each after the one before.
    fn get(
        &self,
        keys: &[Vec<u8>],
        read: &Read,
    ) -> SqlResult<Result<Vec<Option<Vec<u8>>>, RangeError>>;
    /// Rows of an interval of one range, at most `limit`, from its end when `backward`.
    fn scan(
        &self,
        span: (&[u8], &[u8]),
        read: &Read,
        limit: usize,
        backward: bool,
    ) -> SqlResult<Result<Page, RangeError>>;
    /// The rows of an interval of one range in the order of their keys, about `limit`, those the range has by columns in
    /// whole blocks (032 FR-013). `None` when it only gives them one by one.
    fn scan_rows_columns(
        &self,
        span: (&[u8], &[u8]),
        read: &Read,
        limit: usize,
    ) -> SqlResult<Option<Result<Pieces, RangeError>>>;
    /// What a program makes of the rows of an interval of one range, where they are (032 FR-008). `None` when it cannot be
    /// asked: whoever wants it reads the rows.
    fn pushdown(
        &self,
        span: (&[u8], &[u8]),
        read: &Read,
        program: &Program,
        room: Room,
    ) -> SqlResult<Option<Result<pushdown::Page, RangeError>>>;
    /// The keys of an interval of one range that changed since a mark, about `limit`, all of them since the first mark (032
    /// `Kv::changes`). `None` when the range no longer has the history from it on, or it is above the mark of the read.
    fn changed_rows(
        &self,
        span: (&[u8], &[u8]),
        read: &Read,
        since: Since,
        limit: usize,
    ) -> SqlResult<Result<Option<ChangedPage>, RangeError>>;
    /// The rows of the indexes of a search that the sessions of the core share (038 FR-004); `None` where they share none.
    fn derived(&self) -> Option<Rc<Derived>> {
        None
    }
    /// Removes what an interval that nobody reads any more has, outside any transaction and with a version of its own for
    /// each key: a read at a mark of before still finds it while the ranges keep their history.
    fn clear(&self, span: (&[u8], &[u8])) -> SqlResult<()>;
    /// Asks for the ranges that are cut inside an interval that [`Cluster::clear`] left without anything to be joined,
    /// and gives how many of those cuts are still there (007 FR-009). One that is not cut into ranges has none.
    fn join_ranges(&self, _: (&[u8], &[u8])) -> SqlResult<usize> {
        Ok(0)
    }
    /// What an interval holds and where, for who knows this of the transactions: what it has written counts, and what
    /// others have not committed does not.
    fn held(&self, span: (&[u8], &[u8]), view: &TxnView) -> SqlResult<Held>;
    /// The sizes that the sessions of the core share for their plans; `None` where they share none, and each plan measures.
    fn sizes(&self) -> Option<Rc<Sizes>> {
        None
    }
    /// What tells later whether an interval of one part of a table was written; `None` when nothing does.
    fn writes(&self, _: (&[u8], &[u8])) -> SqlResult<Option<Writes>> {
        Ok(None)
    }
    /// The nodes that lead the ranges of an interval and the one of the session, as [`Cluster::held`] gives them, by the
    /// routes of the node.
    fn leaders(&self, _: (&[u8], &[u8])) -> SqlResult<(Vec<u64>, u64)> {
        Ok((Vec::new(), 0))
    }
    /// Cuts an interval in the parts that each range has, in order, with how many pieces of about a block each one has.
    fn pieces(&self, (start, end): (&[u8], &[u8])) -> SqlResult<Vec<Part>> {
        Ok(vec![Part {
            start: start.to_vec(),
            end: end.to_vec(),
            leader: None,
            here: false,
            pieces: 1,
        }])
    }
    /// Where some pieces of a part are, by their places in it, which go up. One that is no longer there is left out.
    fn piece_spans(&self, part: &Part, _places: &[u64]) -> SqlResult<Vec<(Vec<u8>, Vec<u8>)>> {
        Ok(vec![(part.start.clone(), part.end.clone())])
    }
    /// The number of a transaction that begins to write. The session can run a short one in the middle of another: in
    /// [`Cluster::sessions`] it goes on with the number of the first, by which others find that it is in their way.
    fn assign_xid(&self) -> SqlResult<u64>;
    /// The transaction of a number ended at a mark.
    fn end_xid(&self, xid: u64, at: Hlc);
    /// The transaction of a number committed at a mark. A node keeps the one with the highest mark for
    /// [`Cluster::last_commit`].
    fn committed(&self, _xid: u64, _at: Hlc) {}
    /// The versions of the keys of an interval that were committed above a mark and up to another, for the logical
    /// replication.
    fn history(&self, _span: (&[u8], &[u8]), _from: Hlc, _to: Hlc) -> SqlResult<History> {
        Err(SqlError::unsupported("the history of the changes"))
    }
    /// The transaction that committed last in any of the nodes since they started, with its mark.
    fn last_commit(&self) -> SqlResult<Option<(u64, Hlc)>> {
        Err(SqlError::unsupported("the last transaction that committed"))
    }
    /// The transaction of a number is prepared: it goes on without its session, whose number it is no more. It ends with
    /// [`Cluster::end_xid`], from any node, and one that starts takes those there are from
    /// [`crate::prepared::list`].
    fn leave_xid(&self, xid: u64);
    /// Which transactions had ended at a mark, by all the nodes.
    fn running_at(&self, at: Hlc) -> SqlResult<PgSnapshot>;
    /// The first number no core has reserved: those from it on are of the future.
    fn next_xid(&self) -> SqlResult<u64>;
    /// Keeps a snapshot for others until [`Cluster::forget_export`] or until the session ends, and gives its name, which
    /// no other has: three numbers with hyphens, the first two of eight digits in hexadecimal, as `00000003-0000001B-1`.
    fn export(&self, snapshot: Exported) -> SqlResult<String>;
    /// Forgets a snapshot: its transaction ended.
    fn forget_export(&self, name: &str);
    /// The snapshot of a name, of any node.
    fn exported(&self, name: &str) -> SqlResult<Option<Exported>>;
    /// The number of the session, which no other of the cluster has or had.
    fn session(&self) -> u64;
    /// Asks this node, or every one, for a lock and gives those in its way in any of them.
    fn lock(&self, ask: NodeAsk, everywhere: bool) -> SqlResult<Vec<Blocked>>;
    /// The same for who has something to do while a node does not answer: a cluster that waits for one calls `goes_on` again
    /// and again, and an error of it ends the wait. One whose nodes always answer has no wait to call it in.
    fn lock_alive(
        &self,
        ask: NodeAsk,
        everywhere: bool,
        goes_on: &mut dyn FnMut() -> SqlResult<()>,
    ) -> SqlResult<Vec<Blocked>>;
    /// Releases locks in this node, or in every one. Nobody waits for it, and it is never lost.
    fn unlock(&self, ask: NodeAsk, everywhere: bool);
    /// Every lock that the nodes have: what, who and how.
    fn locks(&self) -> SqlResult<Vec<(Object, Owner, u8)>>;
    /// Says what the session waits for; `None` when it no longer does. Whoever calls [`Cluster::sessions`] from then on
    /// sees it.
    fn waiting(&self, wait: Option<Wait>);
    /// The sessions of all the nodes.
    fn sessions(&self) -> SqlResult<Vec<SessionView>>;
    /// What some sessions run, by their numbers, for the log of the node. By default it is not known.
    fn running(&self, _pids: &[i32]) -> Vec<(i32, String)> {
        Vec::new()
    }
    /// Sleeps at most some milliseconds; fails if the statement was cancelled or its time is over.
    fn sleep_ms(&self, ms: u64) -> SqlResult<()>;
    /// Sleeps as [`Cluster::sleep_ms`] does between two looks at whether what the session waits for came, and less if the
    /// node hears meanwhile that one of those that [`Cluster::waiting`] named ended or released a lock.
    fn rest_ms(&self, ms: u64) -> SqlResult<()> {
        self.sleep_ms(ms)
    }
}
