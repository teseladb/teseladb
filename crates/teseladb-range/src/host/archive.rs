//! The leader's side of the archive's range commands (025 FR-065, contracts/archive.md, «Orden de
//! las operaciones»). [`RangeHost::archive`] proposes a `Freeze`, a `Release` or a
//! `ClearedIndexes` and answers with the entry's mark once the range applied it
//! ([`Reply::Fenced`]); whether the state machine took it, the caller reads from the range's
//! archive state, which is what decides the archive job's next step anyway.
//!
//! A `Freeze` holds the write latch of its span. The replicas check a write's new document
//! against the cut, but the old one (an update or a delete) only the leader checks, when it
//! evaluates the write. So a `Freeze` is not proposed while a write holding a key of the span is
//! being evaluated or proposed (the answer is `Overloaded`, which the caller tries again), and
//! from its proposal to its application the writes of the span wait: each write evaluated before
//! it is applied before it, and each write after it is evaluated against the cut.

use super::*;
use crate::command::Command;
use crate::fence::Span;

impl RangeHost {
    /// Asks the leader of range `g` to propose `cmd`, one of the archive's range commands or an
    /// embedding leader's `DerivedWrite` or `EmbedBackfill`; the reply is [`Reply::Fenced`] with the entry's mark
    /// once applied. Another command is refused with [`RangeError::Unsatisfiable`].
    pub fn archive<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        g: GroupId,
        cmd: Command,
        now: Nanos,
    ) -> ReqId {
        self.now = now;
        // From now on the writes of this process look at the freezes and cuts.
        if !matches!(cmd, Command::DerivedWrite { .. } | Command::EmbedBackfill { .. }) {
            crate::archive::note_in_use();
        }
        let id = self.new_id();
        let freeze: Option<Span> = match &cmd {
            Command::Freeze { start, end, .. } => Some((start.clone(), end.clone())),
            // The embedding leader's orders (026 FR-065) go the same way: no latch, answered once
            // applied.
            Command::Release { .. }
            | Command::ClearedIndexes { .. }
            | Command::DerivedWrite { .. }
            | Command::EmbedBackfill { .. } => None,
            _ => {
                self.reply(id, Err(RangeError::Unsatisfiable));
                return id;
            }
        };
        let Some(range) = self.ranges.get_mut(&g) else {
            self.reply(id, Err(RangeError::OutOfRange));
            return id;
        };
        let ready = range.leader.as_ref().is_some_and(|l| l.caught_up(core, g));
        let Some(l) = range.leader.as_mut().filter(|_| ready) else {
            let hint = core.status(g).map_or(NodeId(0), |s| s.leader);
            self.reply(id, Err(RangeError::NotLeader { hint }));
            return id;
        };
        let held = freeze.as_ref().is_some_and(|span| {
            l.latches.spans().any_in(&span.0, &span.1) || l.freezing.contains(span)
        });
        if held {
            self.reply(id, Err(RangeError::Overloaded));
            return id;
        }
        let payload = cmd.encode();
        let build = |_| Ok::<_, std::convert::Infallible>(payload);
        match core.propose_at(g, ZERO, now, build) {
            Ok((op, ts)) => {
                let holds = freeze.is_some();
                if let Some(span) = &freeze {
                    l.freezing.push(span.clone());
                }
                self.ops.insert(op, id);
                let req = fence::FenceReq::archive(g, freeze.unwrap_or_default(), ts, holds);
                self.reqs.insert(id, Req::Fence(req));
            }
            Err(ProposeAt::Op(e)) => self.reply(id, Err(op_error(e))),
            Err(ProposeAt::Build(never)) => match never {},
        }
        id
    }

    /// Whether a `Freeze` this leader proposed and the range has not applied holds one of `keys`
    /// of range `g`: the write waits for it.
    pub(super) fn freeze_holds(&self, g: GroupId, keys: &[Vec<u8>]) -> bool {
        let freezing = self
            .ranges
            .get(&g)
            .and_then(|r| r.leader.as_ref())
            .map_or(&[][..], |l| l.freezing.as_slice());
        !freezing.is_empty() && keys.iter().any(|k| crate::fence::covers(freezing, k))
    }
}
