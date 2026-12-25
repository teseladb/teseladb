//! The workers of a statement that send rows to each other (034 FR-006): each one is told which rows go to it by their keys, so
//! that the pairs of a join meet in one of them. All the frames of a worker go through one port, and each says of which node of
//! the plan it is.
//!
//! A worker that waits gives back the room of what came for the nodes above the one that waits, which nobody reads meanwhile: the
//! others could be waiting for that room.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_rel_core::bytes::ByteReader;
use teseladb_rel_core::{HashMap, Session, SqlError, SqlResult};
use teseladb_rel_nodes::exchange::{PeerArrival, Port, WINDOW};

use super::wire::{END, ROWS, learn_records, put_records};
use crate::rows::{RowStore, decode};
use crate::state::Slot;

/// The port of a worker, which the node of its results and those that send rows to others share.
pub type SharedPort = Rc<RefCell<dyn Port>>;

/// The bytes at the start of a frame: what it is and the number of its node.
const HEAD: usize = 5;

/// A frame and where its first row is.
struct Frame {
    bytes: Vec<u8>,
    first: usize,
}

/// What came for a node.
#[derive(Default)]
struct Inbox {
    /// Each frame with who sent it.
    frames: VecDeque<(usize, Frame)>,
    /// Where the next row of the first one starts.
    at: usize,
    /// The rows of the frames that were taken out of the way.
    kept: RowStore,
    kept_at: usize,
    /// How many of the others sent all of theirs.
    ended: usize,
}

/// The others, seen from one worker.
pub(crate) struct Mesh {
    port: SharedPort,
    pub me: usize,
    pub of: usize,
    /// The bytes that may still be sent to each one.
    room: RefCell<Vec<i64>>,
    /// How many `record` types all of them knew of when they began.
    pub known: usize,
    inboxes: RefCell<HashMap<i32, Inbox>>,
    /// The nodes that are reading their plan, the last one below the others.
    active: RefCell<Vec<i32>>,
    /// Whether no more rows are wanted, or another worker failed and the statement with it.
    stopped: Cell<bool>,
}

fn broken() -> SqlError {
    SqlError::internal("a frame between workers is not as it was written")
}

/// The start of a frame.
pub(crate) fn head(kind: u8, node: i32) -> Vec<u8> {
    let mut frame = vec![kind];
    frame.extend(node.to_le_bytes());
    frame
}

/// The frame with some rows for a node of another worker, which was told of the first `told` types of `record`.
pub(crate) fn rows_frame(s: &mut Session, node: i32, told: &mut usize, rows: &[u8]) -> Vec<u8> {
    let mut frame = head(ROWS, node);
    put_records(s, told, &mut frame);
    frame.extend_from_slice(rows);
    frame
}

impl Mesh {
    /// The one at a place of so many, which begin with `known` types of `record`.
    pub fn new(port: SharedPort, (me, of): (usize, usize), known: usize) -> Mesh {
        Mesh {
            port,
            me,
            of,
            room: RefCell::new(vec![WINDOW as i64; of]),
            known,
            inboxes: RefCell::default(),
            active: RefCell::default(),
            stopped: Cell::new(false),
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.get()
    }

    /// The plan of a node is going to be read, or it was.
    pub fn enter(&self, node: i32) {
        self.active.borrow_mut().push(node);
    }

    pub fn leave(&self) {
        self.active.borrow_mut().pop();
    }

    /// Sends a frame if there is room for it; `false` when there is not. One frame may go over the room.
    pub fn send(&self, s: &mut Session, to: usize, frame: &mut Vec<u8>) -> SqlResult<bool> {
        let size = frame.len() as i64;
        let has_room = {
            let mut room = self.room.borrow_mut();
            let has_room = room[to] >= size || room[to] >= WINDOW as i64;
            room[to] -= if has_room { size } else { 0 };
            has_room
        };
        if has_room {
            self.port.borrow_mut().send_to(s, to, std::mem::take(frame))?;
        }
        Ok(has_room)
    }

    fn give_back(&self, s: &mut Session, to: usize, bytes: usize) -> SqlResult<()> {
        self.port.borrow_mut().grant(s, to, bytes as u64)
    }

    /// Takes what came. With `wait` it waits for something, for a node that has nothing to do until then.
    pub fn receive(&self, s: &mut Session, wait: bool) -> SqlResult<()> {
        if wait {
            self.make_way(s)?;
        }
        let mut wait = wait;
        while !self.stopped.get() {
            let arrival = self.port.borrow_mut().receive(s, wait)?;
            match arrival {
                PeerArrival::Frame(from, frame) => self.file(s, from, frame)?,
                PeerArrival::Granted(from, bytes) => {
                    let mut room = self.room.borrow_mut();
                    let room = room.get_mut(from).ok_or_else(broken)?;
                    *room = (*room + bytes as i64).min(WINDOW as i64);
                }
                // The statement has the error of the one that failed.
                PeerArrival::Gone(_) => self.stopped.set(true),
                PeerArrival::Nothing => {
                    self.stopped.set(wait);
                    return Ok(());
                }
            }
            wait = false;
        }
        Ok(())
    }

    fn file(&self, s: &mut Session, from: usize, bytes: Vec<u8>) -> SqlResult<()> {
        let (kind, rest) = bytes.split_first().ok_or_else(broken)?;
        let node = i32::from_le_bytes(*rest.first_chunk().ok_or_else(broken)?);
        let mut inboxes = self.inboxes.borrow_mut();
        let inbox = inboxes.entry(node).or_default();
        let first = match *kind {
            // Its few bytes are given back when it is read, with those of the rows.
            END => HEAD,
            ROWS => {
                let mut r = ByteReader::new(&bytes[HEAD..]);
                learn_records(s, &mut r)?;
                HEAD + r.position()
            }
            _ => return Err(broken()),
        };
        inbox.frames.push_back((from, Frame { bytes, first }));
        Ok(())
    }

    /// Gives back the room of what came for the nodes above the one that waits, and keeps their rows.
    fn make_way(&self, s: &mut Session) -> SqlResult<()> {
        let active = self.active.borrow().clone();
        let above = active.split_last().map_or(&[][..], |(_, above)| above);
        for node in above {
            let Some(mut inbox) = self.inboxes.borrow_mut().remove(node) else { continue };
            let mut at = std::mem::take(&mut inbox.at);
            for (from, Frame { bytes, first }) in std::mem::take(&mut inbox.frames) {
                if bytes[0] == END {
                    inbox.ended += 1;
                } else {
                    let mut r = ByteReader::new(&bytes[std::mem::take(&mut at).max(first)..]);
                    while !r.rest().is_empty() {
                        inbox.kept.push(s, decode(&mut r)?)?;
                    }
                }
                self.give_back(s, from, bytes.len())?;
            }
            self.inboxes.borrow_mut().insert(*node, inbox);
        }
        Ok(())
    }

    /// The next row that came for a node.
    pub fn row(&self, s: &mut Session, node: i32) -> SqlResult<Option<Slot>> {
        loop {
            let done = {
                let mut inboxes = self.inboxes.borrow_mut();
                let inbox = inboxes.entry(node).or_default();
                if inbox.kept_at < inbox.kept.len() {
                    inbox.kept_at += 1;
                    let row = inbox.kept.get(s, inbox.kept_at - 1);
                    if inbox.kept_at == inbox.kept.len() {
                        inbox.kept.clear();
                        inbox.kept_at = 0;
                    }
                    return row;
                }
                let Some((from, Frame { bytes, first })) = inbox.frames.front() else {
                    return Ok(None);
                };
                if bytes[0] == END {
                    inbox.ended += 1;
                    let done = (*from, bytes.len());
                    inbox.frames.pop_front();
                    (None, done)
                } else {
                    let at = inbox.at.max(*first);
                    let mut r = ByteReader::new(&bytes[at..]);
                    let row = decode(&mut r)?;
                    inbox.at = at + r.position();
                    if inbox.at < bytes.len() {
                        return Ok(Some(row));
                    }
                    let done = (*from, bytes.len());
                    inbox.frames.pop_front();
                    inbox.at = 0;
                    (Some(row), done)
                }
            };
            let (row, (from, bytes)) = done;
            self.give_back(s, from, bytes)?;
            if row.is_some() {
                return Ok(row);
            }
        }
    }

    /// Whether the others sent all their rows for a node.
    pub fn has_all(&self, node: i32) -> bool {
        self.inboxes.borrow().get(&node).is_some_and(|inbox| inbox.ended + 1 >= self.of)
    }
}
