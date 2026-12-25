//! What core 0 asks the other nodes for a port of its own (036 FR-009, 019 FR-008): each question goes as a forwarded
//! request to one node or to several, and its port has the answers once every one ended.

use std::collections::BTreeMap;

use teseladb_io::engine::answer::Sender;
use teseladb_multiraft::OpId;

/// What the handle learns when a question to every other node ended: each answer, or nothing if
/// some node did not answer.
pub type AnswersSender = Sender<Option<Vec<Vec<u8>>>>;

/// Questions to every other node in flight on core 0 with the answers
/// that arrived.
#[derive(Default)]
pub struct NodeQueries {
    next: u64,
    /// The question of each forward still without an answer.
    ops: BTreeMap<OpId, u64>,
    /// Each question's answers so far, and whether a forward ended without one.
    answers: BTreeMap<u64, (Vec<Vec<u8>>, bool)>,
    replies: BTreeMap<u64, AnswersSender>,
}

impl NodeQueries {
    /// A question forwarded with operations `ops`; with none (a node alone) it ends now.
    pub fn start(&mut self, ops: Vec<OpId>, reply: AnswersSender) {
        if ops.is_empty() {
            let _ = reply.send(Some(Vec::new()));
            return;
        }
        let id = self.next;
        self.next += 1;
        for op in ops {
            self.ops.insert(op, id);
        }
        self.answers.insert(id, (Vec::new(), false));
        self.replies.insert(id, reply);
    }

    /// Whether operation `op` is one of this module's.
    pub fn owns(&self, op: OpId) -> bool {
        self.ops.contains_key(&op)
    }

    /// Forward `op` ended with `answer`, or without one; the last one of its question answers
    /// the handle.
    pub fn on_done(&mut self, op: OpId, answer: Option<Vec<u8>>) {
        let Some(id) = self.ops.remove(&op) else { return };
        if let Some(entry) = self.answers.get_mut(&id) {
            match answer {
                Some(a) => entry.0.push(a),
                None => entry.1 = true,
            }
        }
        if self.ops.values().any(|&k| k == id) {
            return;
        }
        let (answers, failed) = self.answers.remove(&id).unwrap_or_default();
        let _ = self.replies.remove(&id).map(|r| r.send((!failed).then_some(answers)));
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use teseladb_io::engine::answer as mpsc;

    #[test]
    fn a_question_gathers_every_answer() {
        let mut q = NodeQueries::default();
        let (tx, rx) = mpsc::channel();
        q.start(Vec::new(), tx);
        assert_eq!(rx.try_recv(), Ok(Some(Vec::new())));
        let (tx, rx) = mpsc::channel();
        q.start(vec![OpId(1), OpId(2)], tx);
        assert!(q.owns(OpId(1)) && !q.owns(OpId(3)));
        q.on_done(OpId(3), Some(vec![9]));
        q.on_done(OpId(1), Some(vec![1]));
        assert!(rx.try_recv().is_err());
        q.on_done(OpId(2), Some(vec![2]));
        assert_eq!(rx.try_recv(), Ok(Some(vec![vec![1], vec![2]])));
        let (tx, rx) = mpsc::channel();
        q.start(vec![OpId(4), OpId(5)], tx);
        q.on_done(OpId(4), None);
        q.on_done(OpId(5), Some(vec![5]));
        assert_eq!(rx.try_recv(), Ok(None));
    }
}
