//! How a statement has some of its plan run by other sessions, in this node or in others (035 FR-010). The executor writes
//! the work and the frames, and whoever has the sessions (036) carries them without looking inside: it fills [`Carrier`] in
//! the slot of the session of the statement, and gives the work to `teseladb_rel_exec::run_fragment` in the session of each
//! worker.

use teseladb_rel_core::{Session, SqlError, SqlResult};

/// The bytes of frames a worker may send before it is told that they were read.
pub const WINDOW: u64 = 64 * 1024;

/// Asks for some sessions to work for a statement, each in the node with that number or in any with `None`. It gives those there
/// are, and `None` when there is none. When a node has no session free another one gives it: [`Team::node`] says which.
pub type Launch = fn(&mut Session, &[Option<u64>]) -> SqlResult<Option<Box<dyn Team>>>;

/// The function, in a slot. Without it the statement does all the work.
#[derive(Clone, Copy, Default)]
pub struct Carrier(pub Option<Launch>);

/// Something from the workers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arrival {
    /// A frame of a worker. Those of a worker come in the order it sent them.
    Frame(usize, Vec<u8>),
    /// A worker ended: it sends no more.
    Gone(usize),
    /// There is nothing now.
    Nothing,
}

/// Something for a worker from the others of its team.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeerArrival {
    /// A frame of another one. Those of each come in the order it sent them.
    Frame(usize, Vec<u8>),
    /// Another one read so many bytes of the frames of this one.
    Granted(usize, u64),
    /// Another one failed or was lost. One that ends well does not say so until the others read all it sent them.
    Gone(usize),
    /// There is nothing now.
    Nothing,
}

/// The sessions that work for a statement. When it is dropped, they are cancelled.
pub trait Team {
    /// How many they are, one or more.
    fn size(&self) -> usize;
    /// The node a worker is in, or 0 when nobody knows.
    fn node(&self, _worker: usize) -> u64 {
        0
    }
    /// Gives each one its work.
    fn start(&mut self, s: &mut Session, work: Vec<Vec<u8>>) -> SqlResult<()>;
    /// What came from any of them. With `wait` it does not give `Nothing`, and fails if the statement is cancelled.
    fn receive(&mut self, s: &mut Session, wait: bool) -> SqlResult<Arrival>;
    /// Tells a worker that so many bytes of its frames were read.
    fn grant(&mut self, s: &mut Session, worker: usize, bytes: u64) -> SqlResult<()>;
    /// Tells all of them that no more rows are wanted: [`Port::granted`] gives `None` from then on.
    fn stop(&mut self, s: &mut Session) -> SqlResult<()>;
}

/// The side of a worker.
pub trait Port {
    /// Sends a frame.
    fn send(&mut self, s: &mut Session, frame: Vec<u8>) -> SqlResult<()>;
    /// The bytes that were read since the last time: with `wait`, one or more. `None` when no more rows are wanted.
    fn granted(&mut self, s: &mut Session, wait: bool) -> SqlResult<Option<u64>>;
    /// Sends a frame to another worker of the team, by its place in the work that was given. Each has [`WINDOW`] bytes to send
    /// to each other one, and those of one that did not start yet are kept for it.
    fn send_to(&mut self, _: &mut Session, _worker: usize, _frame: Vec<u8>) -> SqlResult<()> {
        Err(alone())
    }
    /// What came from the others. With `wait` it gives `Nothing` only when no more rows are wanted, and fails if the statement is
    /// cancelled.
    fn receive(&mut self, _: &mut Session, _wait: bool) -> SqlResult<PeerArrival> {
        Err(alone())
    }
    /// Tells another worker that so many bytes of its frames were read.
    fn grant(&mut self, _: &mut Session, _worker: usize, _bytes: u64) -> SqlResult<()> {
        Err(alone())
    }
}

/// The error of a port through which the workers of a team do not see each other.
fn alone() -> SqlError {
    SqlError::internal("the workers of this statement cannot send rows to each other")
}
