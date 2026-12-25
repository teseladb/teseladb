//! The session that works for the statement of another one. Translated from `ParallelQueryMain` of executor/execParallel.c
//! of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::session::SystemUser;
use teseladb_rel_core::usage::Usage;
use teseladb_rel_core::{Session, SqlError, SqlResult, record};
use teseladb_rel_nodes::exchange::WINDOW;
use teseladb_rel_nodes::from_text;
use teseladb_rel_nodes::instrument::Measure;
use teseladb_rel_nodes::pipeline::Execution;

use super::wire::{END, ERROR, End, Fragment, NOTICE, ROWS, frame, put_records, whole};
use super::{Flow, Mesh, Part, SharedPort};
use crate::execution::{How, Running};
use crate::rows::encode;
use crate::state::{ParamExec, Slot};

/// The size the frames grow to: the first row goes by itself, so that nobody waits for it.
const PIECE_BYTES: usize = 16 * 1024;

/// The frame of a notice of a worker, which its session sends through the same port.
pub fn notice_frame(notice: &SqlError) -> Vec<u8> {
    frame(NOTICE, notice)
}

/// Runs the work a statement gave to a worker, in a session that does nothing else: it takes the role, the variables and the
/// snapshot of the statement. An error of the work goes to the statement; the one it gives is that of the port.
pub fn run_fragment(s: &mut Session, work: &[u8], port: SharedPort) -> SqlResult<()> {
    let last = match run(s, work, &port) {
        Ok(end) => frame(END, &end),
        Err(error) => {
            if s.txn().depth(s) > 0 {
                // The first error is the one that counts.
                let _ = s.txn().rollback(s);
            }
            frame(ERROR, &error)
        }
    };
    port.borrow_mut().send(s, last)
}

fn run(s: &mut Session, work: &[u8], port: &SharedPort) -> SqlResult<End> {
    let before = *s.slot::<Usage>();
    let fragment: Fragment = whole(work)?;
    for (name, value) in &fragment.settings {
        s.guc.set(name, value);
    }
    (s.user, s.session_user) = fragment.users;
    s.slot::<SystemUser>().0 = fragment.system_user;
    let stmt = from_text(&fragment.stmt).map_err(|e| SqlError::internal(e.to_string()))?;
    s.txn().join(s, &fragment.shared)?;
    *s.slot::<Measure>() = fragment.measure;
    let (first, known) = fragment.records;
    let told = known.len();
    record::begin(s, first, known);
    let params = fragment.param_types.into_iter().zip(fragment.params.0).collect();
    let (at, of) = fragment.part;
    let flow = Flow::new(Part { at, of: of.max(1) }, fragment.divisions);
    let mesh = (of > 1).then(|| Rc::new(Mesh::new(port.clone(), (at as usize, of as usize), told)));
    let how = How { flow: Some(flow), mesh, ..How::default() };
    let mut running = Running::new(s, Rc::new(stmt), params, how)?;
    for (id, value) in fragment.given.0.into_iter().zip(fragment.given.1.0) {
        running.set_param(id, ParamExec::Value(value))?;
    }
    let mut sender = Sender { port, rows: Vec::new(), told, piece: 1, room: WINDOW as i64 };
    if running.each(s, fragment.bound, &mut |s, row| sender.push(s, row))? {
        sender.flush(s)?;
    }
    running.finish(s)?;
    let nodes = if fragment.measure.on { running.report().nodes } else { Default::default() };
    s.txn().commit(s)?;
    Ok((nodes.into_iter().collect(), s.slot::<Usage>().since(before)))
}

/// The rows on their way, never more bytes than the window without being read.
struct Sender<'a> {
    port: &'a SharedPort,
    /// Those of the frame in course.
    rows: Vec<u8>,
    /// How many `record` types the statement was told of.
    told: usize,
    /// How big the frame in course gets.
    piece: usize,
    /// How many bytes it may still send; one frame may go over it.
    room: i64,
}

impl Sender<'_> {
    /// Sends a row; `false` when no more are wanted.
    fn push(&mut self, s: &mut Session, row: &Slot) -> SqlResult<bool> {
        encode(row, &mut self.rows);
        if self.rows.len() < self.piece {
            return Ok(true);
        }
        self.piece = (self.piece * 8).min(PIECE_BYTES);
        self.flush(s)
    }

    fn flush(&mut self, s: &mut Session) -> SqlResult<bool> {
        let mut frame = Vec::new();
        if !self.rows.is_empty() {
            frame.push(ROWS);
            put_records(s, &mut self.told, &mut frame);
            frame.append(&mut self.rows);
        }
        let size = frame.len() as i64;
        let mut wait = false;
        loop {
            let Some(read) = self.port.borrow_mut().granted(s, wait)? else { return Ok(false) };
            self.room = (self.room + read as i64).min(WINDOW as i64);
            wait = self.room < size && self.room < WINDOW as i64;
            if !wait {
                break;
            }
        }
        if size > 0 {
            self.room -= size;
            self.port.borrow_mut().send(s, frame)?;
        }
        Ok(true)
    }
}
