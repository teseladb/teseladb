//! The rows of a side of a join whose keys fall to this worker (034 FR-006): those of its own part of the plan and those the others
//! send it. The two sides of a join go by the same hash, so every pair meets in one worker and none has the whole of a side.
//! Without other workers it gives the rows as they come.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::instrument::Detail;
use teseladb_rel_nodes::{Bitmapset, Exchange, Node};

use super::build::over;
use super::hash_join::HashKeys;
use super::{ExecNode, PlanNode, build};
use crate::exchange::{END, Mesh, head, rows_frame};
use crate::expr::Context;
use crate::lookup::{hash_functions, is_strict};
use crate::rows::encode;
use crate::state::{EState, Slot};
use crate::typing::need;

/// The size of the frames.
const PIECE_BYTES: usize = 16 * 1024;
/// How many rows of its own a worker reads before it looks at what came.
const TURN: u32 = 256;

/// The worker a hash falls to. The table of the join uses the low bits of the same hash, so it is mixed.
fn worker_of(hash: u32, of: usize) -> usize {
    (hash.wrapping_mul(0x9e37_79b1) >> 16) as usize % of
}

pub(super) struct ExchangeNode {
    id: i32,
    child: PlanNode,
    keys: HashKeys,
    mesh: Option<Rc<Mesh>>,
    /// The rows on their way to each worker.
    pieces: Vec<Vec<u8>>,
    /// How many types of `record` this node of each worker was told of. The frames of the other nodes may come before.
    told: Vec<usize>,
    /// The frames there is no room for yet.
    waiting: VecDeque<(usize, Vec<u8>)>,
    /// Whether its own part of the plan has no more rows.
    is_read: bool,
    /// How many rows it read since it looked at what came.
    turn: u32,
}

impl ExchangeNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &Exchange) -> SqlResult<ExchangeNode> {
        if let Some(flow) = &*es.flow.borrow() {
            flow.apart.set(true);
        }
        let mesh = es.mesh.borrow().clone();
        es.exchanges.set(es.exchanges.get() || mesh.is_some());
        let child = build(s, es, need(n.plan.lefttree.as_ref())?)?;
        let mut functions = Vec::with_capacity(n.hashoperators.len());
        for operator in &n.hashoperators {
            let Node::OidItem(operator) = operator else {
                return Err(SqlError::internal("a key of an exchange without its operator"));
            };
            let (left, right) = hash_functions(s, *operator)?;
            let function: Oid = if n.isinner { right } else { left };
            functions.push((function, is_strict(s, *operator)?));
        }
        let env = over(es, Some(&child));
        let keys = HashKeys::new(s, &env, &n.hashkeys, &functions, &n.hashcollations)?;
        let (known, of) = mesh.as_ref().map_or((0, 0), |mesh| (mesh.known, mesh.of));
        Ok(ExchangeNode {
            id: n.plan.plan_node_id,
            child,
            keys,
            mesh,
            pieces: vec![Vec::new(); of],
            told: vec![known; of],
            waiting: VecDeque::new(),
            is_read: false,
            turn: 0,
        })
    }

    /// Sends the frames that wait, while there is room; `false` when some are left.
    fn flush(&mut self, s: &mut Session, mesh: &Mesh) -> SqlResult<bool> {
        // Those for one worker keep their order, also when a later one is smaller and there would be room for it.
        let mut is_full = vec![false; mesh.of];
        for (to, mut frame) in std::mem::take(&mut self.waiting) {
            if is_full[to] || !mesh.send(s, to, &mut frame)? {
                is_full[to] = true;
                self.waiting.push_back((to, frame));
            }
        }
        Ok(self.waiting.is_empty())
    }

    /// Reads a row of its own part. Gives it if it is for this worker.
    fn read(&mut self, s: &mut Session, es: &Rc<EState>, mesh: &Mesh) -> SqlResult<Option<Slot>> {
        mesh.enter(self.id);
        let row = self.child.next(s, es, Direction::Forward);
        mesh.leave();
        let Some(row) = row? else {
            self.is_read = true;
            for to in (0..mesh.of).filter(|to| *to != mesh.me) {
                let piece = std::mem::take(&mut self.pieces[to]);
                if !piece.is_empty() {
                    let frame = rows_frame(s, self.id, &mut self.told[to], &piece);
                    self.waiting.push_back((to, frame));
                }
                self.waiting.push_back((to, head(END, self.id)));
            }
            return Ok(None);
        };
        // One with a null has no pair, and any worker can say so.
        let hash = self.keys.hash(s, &Context::new(es).joined(Some(&row), None))?;
        let to = hash.map_or(mesh.me, |hash| worker_of(hash, mesh.of));
        if to == mesh.me {
            return Ok(Some(row));
        }
        let piece = &mut self.pieces[to];
        encode(&row, piece);
        if piece.len() >= PIECE_BYTES {
            let rows = std::mem::take(piece);
            self.waiting.push_back((to, rows_frame(s, self.id, &mut self.told[to], &rows)));
        }
        Ok(None)
    }
}

impl ExecNode for ExchangeNode {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        let Some(mesh) = self.mesh.clone() else {
            return self.child.next(s, es, Direction::Forward);
        };
        loop {
            s.check()?;
            if let Some(row) = mesh.row(s, self.id)? {
                return Ok(Some(row));
            }
            if mesh.is_stopped() {
                return Ok(None);
            }
            let is_sent = self.flush(s, &mesh)?;
            if is_sent && !self.is_read {
                self.turn += 1;
                if self.turn >= TURN {
                    self.turn = 0;
                    mesh.receive(s, false)?;
                }
                if let Some(row) = self.read(s, es, &mesh)? {
                    return Ok(Some(row));
                }
                continue;
            }
            if is_sent && mesh.has_all(self.id) {
                return Ok(None);
            }
            mesh.enter(self.id);
            let received = mesh.receive(s, true);
            mesh.leave();
            received?;
        }
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        if self.mesh.is_some() {
            return Err(SqlError::internal(
                "the rows the workers sent each other cannot be read again",
            ));
        }
        self.child.rescan(s, es, changed)
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.child, Detail::None);
    }
}
