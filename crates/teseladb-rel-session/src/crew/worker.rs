//! The side of a worker. Translated from `ParallelWorkerMain` of access/transam/parallel.c of the reference (see NOTICE).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_rel_core::session::SystemUser;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_exec::{notice_frame, run_fragment};
use teseladb_rel_nodes::exchange::{PeerArrival, Port};

use super::{Address, Errand, Exchange, News, Terms};
use crate::node::activity;
use crate::{channel, guc, stat};

/// Does the work of a worker, from its start to its end. An error of the work goes to the session of the statement.
///
/// # Errors
///
/// The worker was cancelled, or it could not start.
pub fn work(
    s: &mut Session,
    exchange: Rc<dyn Exchange>,
    own: Address,
    terms: &Terms,
) -> SqlResult<()> {
    (s.database, s.user, s.session_user) = (terms.database, terms.user, terms.user);
    let mut line = Line::new(exchange, own, terms.leader);
    let Some(Errand { number, team, work, text, statement, transaction, identity, settings }) =
        line.errand(s)?
    else {
        return Ok(());
    };
    (line.number, line.team) = (number, team);
    let channel = channel::of(s)?;
    channel.works_for(statement, transaction);
    s.slot::<SystemUser>().0 = identity;
    guc::start_cluster(s)?;
    guc::borrow(s, settings)?;
    let (exchange, leader) = (line.exchange.clone(), line.leader);
    // The session of the statement tells its client and the log.
    channel.redirect(Rc::new(move |notice: &SqlError| {
        exchange.send(leader, News::Frame(number, notice_frame(notice)));
    }));
    activity::running(s, &text);
    run_fragment(s, &work, Rc::new(RefCell::new(line)))
}

/// What comes and goes between a worker and the others.
struct Line {
    exchange: Rc<dyn Exchange>,
    own: Address,
    leader: Address,
    number: usize,
    team: Vec<Address>,
    /// What the others sent and it did not read.
    from_peers: VecDeque<PeerArrival>,
    /// The bytes that the session of the statement read and it does not know of yet.
    read: u64,
    is_stopped: bool,
    is_cancelled: bool,
}

fn cancelled() -> SqlError {
    SqlError::new(states::QUERY_CANCELED, "canceling statement due to user request")
}

impl Line {
    fn new(exchange: Rc<dyn Exchange>, own: Address, leader: Address) -> Line {
        Line {
            exchange,
            own,
            leader,
            number: 0,
            team: Vec::new(),
            from_peers: VecDeque::new(),
            read: 0,
            is_stopped: false,
            is_cancelled: false,
        }
    }

    /// Waits for its work; `None` when it is not wanted any more.
    fn errand(&mut self, s: &mut Session) -> SqlResult<Option<Errand>> {
        loop {
            match self.exchange.take(self.own) {
                Some(News::Work(errand)) => return Ok(Some(*errand)),
                Some(News::Cancel) => return Ok(None),
                // One that is quicker may have sent something, if its work came by another way.
                Some(other) => self.file(other),
                None => {
                    s.check()?;
                    self.exchange.wait(self.own);
                }
            }
        }
    }

    fn file(&mut self, news: News) {
        match news {
            News::Frame(from, frame) => self.from_peers.push_back(PeerArrival::Frame(from, frame)),
            News::Granted(from, bytes) => {
                self.from_peers.push_back(PeerArrival::Granted(from, bytes));
            }
            News::Gone(from) => self.from_peers.push_back(PeerArrival::Gone(from)),
            News::Read(bytes) => self.read += bytes,
            News::Stop => self.is_stopped = true,
            News::Cancel => self.is_cancelled = true,
            News::Work(_) | News::Ping => {}
        }
    }

    /// Takes all there is. Fails if it is cancelled.
    fn look(&mut self, s: &mut Session) -> SqlResult<()> {
        while let Some(news) = self.exchange.take(self.own) {
            self.file(news);
        }
        if self.is_cancelled { Err(cancelled()) } else { s.check() }
    }

    /// Waits until something comes that changes what a condition says, or until no more rows are wanted.
    fn wait_for(&mut self, s: &mut Session, is_there: impl Fn(&Line) -> bool) -> SqlResult<()> {
        self.look(s)?;
        while !is_there(self) && !self.is_stopped {
            self.exchange.wait(self.own);
            self.look(s)?;
        }
        Ok(())
    }

    fn tell(&self, worker: usize, news: News) -> SqlResult<()> {
        let to = self.team.get(worker);
        let to = to.ok_or_else(|| SqlError::internal(format!("there is no worker {worker}")))?;
        // One that ended reads nothing.
        self.exchange.send(*to, news);
        Ok(())
    }
}

impl Port for Line {
    fn send(&mut self, s: &mut Session, frame: Vec<u8>) -> SqlResult<()> {
        let is_last = s.txn().depth(s) == 0;
        if is_last {
            // What it counted is there for the next statement.
            stat::flush(s);
            self.exchange.is_free(self.own);
        } else {
            self.look(s)?;
        }
        self.exchange.send(self.leader, News::Frame(self.number, frame));
        Ok(())
    }

    fn granted(&mut self, s: &mut Session, wait: bool) -> SqlResult<Option<u64>> {
        self.wait_for(s, |line| !wait || line.read > 0)?;
        Ok((!self.is_stopped).then(|| std::mem::take(&mut self.read)))
    }

    fn send_to(&mut self, _: &mut Session, worker: usize, frame: Vec<u8>) -> SqlResult<()> {
        self.tell(worker, News::Frame(self.number, frame))
    }

    fn receive(&mut self, s: &mut Session, wait: bool) -> SqlResult<PeerArrival> {
        self.wait_for(s, |line| !wait || !line.from_peers.is_empty())?;
        Ok(self.from_peers.pop_front().unwrap_or(PeerArrival::Nothing))
    }

    fn grant(&mut self, _: &mut Session, worker: usize, bytes: u64) -> SqlResult<()> {
        self.tell(worker, News::Granted(self.number, bytes))
    }
}
