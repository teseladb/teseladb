//! The sessions that work for the statement of another one (035 FR-010, 036): the two sides of
//! `teseladb_rel_nodes::exchange` over the boxes of the nodes, where a session leaves something for another. Translated from
//! access/transam/parallel.c of the reference (see NOTICE), whose processes share memory instead.

mod lane;
mod message;
#[cfg(test)]
mod tests;
mod worker;

use std::rc::Rc;

use teseladb_rel_core::session::SystemUser;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::exchange::{Arrival, Carrier, Team};
use teseladb_rel_nodes::hooks::StatementContext;

pub use lane::{Landing, Lane};
pub use worker::work;

use crate::{channel, guc};

/// The box of a session: its node, and its number there, which no other has or had.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Address {
    /// The node.
    pub node: u64,
    /// The box in the node.
    pub number: u64,
}

/// What a session asks of those it hires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Terms {
    /// Its box.
    pub leader: Address,
    /// Its number, as the others know it.
    pub backend: i32,
    /// Its database.
    pub database: Oid,
    /// Its role.
    pub user: Oid,
    /// How many sessions may work for others in a node at a time.
    pub most: usize,
}

/// The work of a worker.
#[derive(Clone, Debug, PartialEq)]
pub struct Errand {
    /// Its place among those of its team, which are here in order.
    pub number: usize,
    /// The boxes of all of them.
    pub team: Vec<Address>,
    /// What `teseladb_rel_exec::run_fragment` takes.
    pub work: Vec<u8>,
    /// The text of the statement.
    pub text: String,
    /// When the statement began.
    pub statement: i64,
    /// When its transaction began.
    pub transaction: i64,
    /// How the client of the session of the statement proved who it is.
    pub identity: Option<String>,
    /// The variables of the session of the statement that are not as they are at first.
    pub settings: Vec<guc::Lent>,
}

/// Something in a box.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// For a worker: its work, which comes once and before anything else but a `Cancel`.
    Work(Box<Errand>),
    /// A frame from a worker of a number.
    Frame(usize, Vec<u8>),
    /// For a worker: the session of the statement read so many bytes of its frames.
    Read(u64),
    /// The worker of a number read so many bytes of the frames that this one sent it.
    Granted(usize, u64),
    /// For a worker: no more rows are wanted.
    Stop,
    /// For a worker: nobody waits for it.
    Cancel,
    /// The worker of a number ended, or its node is gone.
    Gone(usize),
    /// Nothing: whoever has the box answers whether it is there.
    Ping,
}

/// The boxes, as a session reaches them. What a session leaves in a box comes in the order it left it.
///
/// Whoever hires sees to it that a worker calls [`work`], that the one that hired it hears [`News::Gone`] once the session of the
/// worker ends, however it ends, or its node is lost, and that a worker hears [`News::Cancel`] when the box of the one that hired
/// it is no longer there. A `Cancel` also stops what the session of the worker does.
pub trait Exchange {
    /// Opens a box for this session.
    fn open(&self) -> Address;
    /// Closes it. What comes to it later is lost.
    fn close(&self, own: Address);
    /// Hires sessions, each in the node of a number or in any with `None`; another node gives those that one has not. It gives
    /// the boxes of those there are.
    ///
    /// # Errors
    ///
    /// The statement was cancelled.
    fn hire(&self, wanted: &[Option<u64>], terms: &Terms) -> SqlResult<Vec<Address>>;
    /// Leaves something in a box; `false` if it is known that it is not there.
    fn send(&self, to: Address, news: News) -> bool;
    /// Takes the next thing of its own box.
    fn take(&self, own: Address) -> Option<News>;
    /// Waits until something comes, or for a while.
    fn wait(&self, own: Address);
    /// The session of a worker did its work: another one can be hired in its place before it ends.
    fn is_free(&self, own: Address);
}

/// The boxes, in the slot of a session.
#[derive(Default)]
struct Slot(Option<Rc<dyn Exchange>>);

/// Lets the statements of a session have workers.
pub fn attach(s: &mut Session, exchange: Rc<dyn Exchange>) {
    s.slot::<Slot>().0 = Some(exchange);
    *s.slot::<Carrier>() = Carrier(Some(launch));
}

/// How many workers a node may have at a time.
fn most(s: &Session) -> usize {
    let limit = |name| usize::try_from(s.guc.int(name, 8)).unwrap_or(0);
    limit("max_parallel_workers").min(limit("max_worker_processes"))
}

/// Hires the workers of a statement (`LaunchParallelWorkers`).
fn launch(s: &mut Session, wanted: &[Option<u64>]) -> SqlResult<Option<Box<dyn Team>>> {
    let Some(exchange) = s.slot::<Slot>().0.clone() else { return Ok(None) };
    let most = most(s);
    if most == 0 {
        return Ok(None);
    }
    let backend = channel::of(s)?.port().backend();
    let mut crew = Crew { own: exchange.open(), exchange, team: Vec::new(), lost: Vec::new() };
    let terms = Terms { leader: crew.own, backend, database: s.database, user: s.user, most };
    crew.team = crew.exchange.hire(wanted, &terms)?;
    Ok((!crew.team.is_empty()).then(|| Box::new(crew) as _))
}

/// The workers of a statement.
struct Crew {
    exchange: Rc<dyn Exchange>,
    own: Address,
    team: Vec<Address>,
    /// Those that were not there any more when they were given their work.
    lost: Vec<usize>,
}

impl Team for Crew {
    fn size(&self) -> usize {
        self.team.len()
    }

    fn node(&self, worker: usize) -> u64 {
        self.team.get(worker).map_or(0, |at| at.node)
    }

    fn start(&mut self, s: &mut Session, work: Vec<Vec<u8>>) -> SqlResult<()> {
        let text = s.slot::<StatementContext>().text.clone();
        let settings = guc::lend(s);
        for (number, work) in work.into_iter().enumerate() {
            let errand = Errand {
                number,
                team: self.team.clone(),
                work,
                text: text.as_deref().unwrap_or_default().to_owned(),
                statement: s.env().statement_start(),
                transaction: s.env().transaction_start(),
                identity: s.slot::<SystemUser>().0.clone(),
                settings: settings.clone(),
            };
            if !self.exchange.send(self.team[number], News::Work(Box::new(errand))) {
                self.lost.push(number);
            }
        }
        Ok(())
    }

    fn receive(&mut self, s: &mut Session, wait: bool) -> SqlResult<Arrival> {
        if let Some(lost) = self.lost.pop() {
            return Ok(Arrival::Gone(lost));
        }
        loop {
            match self.exchange.take(self.own) {
                Some(News::Frame(from, frame)) => return Ok(Arrival::Frame(from, frame)),
                Some(News::Gone(from)) => return Ok(Arrival::Gone(from)),
                Some(News::Ping) => {}
                Some(other) => {
                    let message = format!("unexpected news of a worker: {other:?}");
                    return Err(SqlError::internal(message));
                }
                None if !wait => return Ok(Arrival::Nothing),
                None => {
                    s.check()?;
                    self.exchange.wait(self.own);
                }
            }
        }
    }

    fn grant(&mut self, _: &mut Session, worker: usize, bytes: u64) -> SqlResult<()> {
        // One that ended reads nothing.
        self.exchange.send(self.team[worker], News::Read(bytes));
        Ok(())
    }

    fn stop(&mut self, _: &mut Session) -> SqlResult<()> {
        self.team.iter().for_each(|at| {
            self.exchange.send(*at, News::Stop);
        });
        Ok(())
    }
}

impl Drop for Crew {
    fn drop(&mut self) {
        self.team.iter().for_each(|at| {
            self.exchange.send(*at, News::Cancel);
        });
        self.exchange.close(self.own);
    }
}
