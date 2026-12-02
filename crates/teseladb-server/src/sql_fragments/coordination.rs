//! The coordinator's side of a statement's fragments: what each attempt ended with, the retries of the retryable
//! errors, and the verdict of the statement ([`Coordination`]).

use super::*;

pub(super) fn coded_error(code: i32, message: String, retryable: bool) -> CodedError {
    let name = match code {
        coded::MAX_TIME_MS_EXPIRED => "MaxTimeMSExpired",
        coded::INTERRUPTED => "Interrupted",
        coded::EXCEEDED_MEMORY_LIMIT => "ExceededMemoryLimit",
        coded::COMMAND_NOT_SUPPORTED => "CommandNotSupported",
        coded::OUT_OF_DISK_SPACE => "OutOfDiskSpace",
        13 => "Unauthorized",
        // The GC threshold passed the statement's mark on the range a fragment read (FR-023).
        239 => "SnapshotTooOld",
        _ if retryable => "RetryableError",
        // A code the node's commands answer with keeps its own name: a leaf refused by its overloaded range
        // ends with 262, `ExceededTimeLimit`, which went out as `InternalError` (025 T084).
        _ => teseladb_wire::error::ALL
            .iter()
            .find(|known| known.code == code)
            .map_or("InternalError", |known| known.name),
    };
    CodedError { code, name, message, retryable }
}

impl Coordination {
    /// The fragments of `statement`.
    pub fn new(statement: u128) -> Self {
        Self {
            statement,
            leaves: BTreeMap::new(),
            inner: BTreeSet::new(),
            marked: BTreeSet::new(),
            stages: BTreeMap::new(),
            reached: BTreeSet::new(),
            failed: None,
            retries: 0,
        }
    }

    /// Opens a partition of a keyed stage, `frame` (its spec a `StageSpec`), on `node`: the frame to send. It is not
    /// retried alone: its error ends the statement (`RetryableError` when the error is one), and so does its node
    /// falling, unless the coordinator opened its whole keyed cut again elsewhere first ([`Coordination::abandon`]).
    pub fn open_stage(&mut self, node: NodeId, frame: SqlFragment) -> (NodeId, SqlFrame) {
        self.inner.insert(node);
        self.reached.insert(node);
        self.stages.insert(frame.fragment, (node, false));
        (node, SqlFrame::Fragment(Box::new(frame)))
    }

    /// The end of partition `fragment` of a keyed stage.
    fn stage_ended(&mut self, fragment: u32, reason: &SqlEndReason) {
        let Some(stage) = self.stages.get_mut(&fragment) else { return };
        if stage.1 {
            return;
        }
        stage.1 = true;
        if let SqlEndReason::Error { code, message } = reason {
            let retryable = RETRYABLE_CODES.contains(code);
            self.fail(coded_error(*code, message.clone(), retryable));
        }
    }

    /// Opens the leaf fragment `frame` (attempt 1) on `node`, the leader of its range: the frame to send.
    pub fn open(&mut self, node: NodeId, frame: SqlFragment) -> (NodeId, SqlFrame) {
        let wire = SqlFrame::Fragment(Box::new(frame.clone()));
        self.reached.insert(node);
        self.leaves.insert(frame.fragment, Leaf { node, frame, done: false });
        (node, wire)
    }

    /// A stage other than a leaf runs on `node`: its fall ends the statement.
    pub fn inner_stage_on(&mut self, node: NodeId) {
        self.inner.insert(node);
        self.marked.insert(node);
        self.reached.insert(node);
    }

    /// The coordinator opened again elsewhere the keyed cut whose leaf fragments and partitions are `fragments`
    /// (FR-055): it follows them no more, and a node that runs none of what is left falls without ending the
    /// statement. Their nodes still hear the statement's end.
    pub fn abandon(&mut self, fragments: &BTreeSet<u32>) {
        self.leaves.retain(|fragment, _| !fragments.contains(fragment));
        self.stages.retain(|fragment, _| !fragments.contains(fragment));
        self.inner = self
            .marked
            .iter()
            .copied()
            .chain(self.stages.values().map(|&(node, _)| node))
            .collect();
    }

    /// The partitions of keyed stages that run on `node` and did not end.
    pub fn stages_on(&self, node: NodeId) -> BTreeSet<u32> {
        self.stages
            .iter()
            .filter(|(_, (on, ended))| *on == node && !*ended)
            .map(|(&fragment, _)| fragment)
            .collect()
    }

    /// Whether an end of `fragment` from `from` is the end of what the coordinator follows of it now: of a leaf, from
    /// the node that runs its current attempt while it has not ended; of a partition, from its node while it has not
    /// ended. The end of an attempt that was replaced (a leader change, a node's fall), or of a fragment of a keyed cut
    /// opened again elsewhere, is not: `SqlEnd` names no attempt, and only its node tells them apart. A retry after a
    /// retryable error may run on the same node, but that attempt ended with its error and sends no other end.
    pub fn is_current_end(&self, from: NodeId, fragment: u32) -> bool {
        if let Some(&(node, ended)) = self.stages.get(&fragment) {
            return node == from && !ended;
        }
        self.leaves.get(&fragment).is_some_and(|leaf| leaf.node == from && !leaf.done)
    }

    /// Retries made.
    pub fn retries(&self) -> u64 {
        self.retries
    }

    /// How the fragments stand.
    pub fn verdict(&self) -> Verdict {
        if let Some(error) = &self.failed {
            return Verdict::Failed(error.clone());
        }
        let done = self.leaves.values().all(|leaf| leaf.done)
            && self.stages.values().all(|&(_, ended)| ended);
        if done { Verdict::Done } else { Verdict::Running }
    }

    pub(super) fn fail(&mut self, error: CodedError) {
        if self.failed.is_none() {
            self.failed = Some(error);
        }
    }

    /// A frame of one of its fragments, from `from`; `leader_of` gives the current leader of a fragment's range.
    pub fn on_frame(
        &mut self,
        from: NodeId,
        frame: &SqlFrame,
        leader_of: &dyn Fn(u32) -> Option<NodeId>,
    ) -> Vec<(NodeId, SqlFrame)> {
        match frame {
            SqlFrame::Batch(SqlBatch {
                sender,
                attempt,
                body: SqlBatchBody::Pieces(pieces),
                ..
            }) => {
                // Only the node that runs the attempt tells its pieces: the next attempt reads them as they are.
                if let Some(leaf) = self.leaves.get_mut(sender)
                    && leaf.node == from
                    && leaf.frame.attempt == *attempt
                    && leaf.frame.pieces.is_empty()
                {
                    leaf.frame.pieces = pieces.iter().map(|(_, span)| span.clone()).collect();
                }
                Vec::new()
            }
            SqlFrame::End { fragment: Some(fragment), reason, .. } => {
                if let Some(&(node, _)) = self.stages.get(fragment) {
                    // The end of a partition counts only from the node that runs it, as a leaf's does.
                    if node == from {
                        self.stage_ended(*fragment, reason);
                    }
                    return Vec::new();
                }
                let Some(leaf) = self.leaves.get_mut(fragment) else {
                    return Vec::new();
                };
                if leaf.node != from || leaf.done {
                    // The end of an attempt already replaced.
                    return Vec::new();
                }
                match reason {
                    SqlEndReason::Done => {
                        leaf.done = true;
                        Vec::new()
                    }
                    SqlEndReason::Cancelled => Vec::new(),
                    SqlEndReason::Error { code, message } => {
                        if RETRYABLE_CODES.contains(code) {
                            let node = leader_of(*fragment).unwrap_or(from);
                            // The attempt that failed ended there: it hears no end of its own.
                            self.retry(*fragment, node, false)
                        } else {
                            self.fail(coded_error(*code, message.clone(), false));
                            Vec::new()
                        }
                    }
                }
            }
            _ => Vec::new(),
        }
    }

    /// The leader of fragment `fragment`'s range is now `node`: the next attempt runs there.
    pub fn leader_moved(&mut self, fragment: u32, node: NodeId) -> Vec<(NodeId, SqlFrame)> {
        match self.leaves.get(&fragment) {
            Some(leaf) if !leaf.done && leaf.node != node => self.retry(fragment, node, true),
            _ => Vec::new(),
        }
    }

    /// `node` is dead: its leaf fragments run again on their new leaders; a stage other than a leaf on it ends the
    /// statement.
    pub fn node_down(
        &mut self,
        node: NodeId,
        leader_of: &dyn Fn(u32) -> Option<NodeId>,
    ) -> Vec<(NodeId, SqlFrame)> {
        if self.inner.contains(&node) {
            self.fail(coded_error(
                coded::INTERNAL_ERROR,
                format!("node {} that ran a stage of the statement is down", node.0),
                true,
            ));
            return Vec::new();
        }
        let on_it: Vec<u32> = self
            .leaves
            .iter()
            .filter(|(_, leaf)| leaf.node == node && !leaf.done)
            .map(|(&fragment, _)| fragment)
            .collect();
        let mut out = Vec::new();
        for fragment in on_it {
            match leader_of(fragment) {
                Some(leader) if leader != node => out.extend(self.retry(fragment, leader, true)),
                _ => self.fail(coded_error(
                    coded::INTERNAL_ERROR,
                    format!("the range of fragment {fragment} has no leader"),
                    true,
                )),
            }
        }
        out
    }

    /// Runs `fragment` again on `node`. `old_running`: whether its current attempt may still run, and must be told
    /// to end. One that ended on its own (it answered a retryable error) is not: its node holds a frame for an
    /// endpoint nobody listens to until the next one registers it, so an end sent there would end the next attempt
    /// when it runs on the same node, without a word to the coordinator, which would then wait for it forever.
    fn retry(&mut self, fragment: u32, node: NodeId, old_running: bool) -> Vec<(NodeId, SqlFrame)> {
        let Some(leaf) = self.leaves.get_mut(&fragment) else {
            return Vec::new();
        };
        let old = leaf.node;
        let ended = done_frame(self.statement, fragment, SqlEndReason::Cancelled);
        if leaf.frame.attempt >= MAX_ATTEMPTS {
            let message = format!("fragment {fragment} failed {MAX_ATTEMPTS} attempts");
            self.fail(coded_error(coded::INTERNAL_ERROR, message, true));
            return if old_running { vec![(old, ended)] } else { Vec::new() };
        }
        leaf.frame.attempt += 1;
        leaf.node = node;
        self.reached.insert(node);
        self.retries += 1;
        crate::sql::metrics::fragment_retried();
        // The old attempt ends, and so do its chunks not whole at the receivers, which grant the next attempt.
        let mut nodes: BTreeSet<NodeId> =
            leaf.frame.outputs.iter().map(|destination| destination.node).collect();
        if old_running {
            nodes.insert(old);
        }
        let mut out: Vec<(NodeId, SqlFrame)> =
            nodes.into_iter().map(|to| (to, ended.clone())).collect();
        out.push((node, SqlFrame::Fragment(Box::new(leaf.frame.clone()))));
        out
    }

    /// `killOp`, a closed cursor, the deadline or the statement's end: every node a fragment of it was sent to gets
    /// `SqlEnd` for all of them, also one whose fragments all ended, so that it forgets the statement and drops the
    /// frames that reach it after its fragments (025 FR-025).
    pub fn kill(&mut self, reason: SqlEndReason) -> Vec<(NodeId, SqlFrame)> {
        let nodes: BTreeSet<NodeId> =
            self.reached.iter().chain(self.inner.iter()).copied().collect();
        if self.failed.is_none() {
            let (code, message) = match &reason {
                SqlEndReason::Error { code, message } => (*code, message.clone()),
                _ => (coded::INTERRUPTED, "the statement was killed".to_owned()),
            };
            self.fail(coded_error(code, message, false));
        }
        nodes
            .into_iter()
            .map(|node| {
                let frame = SqlFrame::End {
                    statement: self.statement,
                    fragment: None,
                    reason: reason.clone(),
                    counters: Bytes::default(),
                };
                (node, frame)
            })
            .collect()
    }
}
