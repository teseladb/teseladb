//! The coordinator's hub of a statement: the frames it sends and takes, the credits, filters and bounds it carries,
//! the verdict of its fragments and their peers, and what a retry of a lost fragment moves.

use super::*;

impl Retry<'_> {
    /// The node that runs the next attempt of `fragment`. Of a statement that reads the learners of non-voting nodes
    /// (FR-081): another learner of its tags, when one is left. Of a statement that reads replicas (T074b): another
    /// replica its preference picks, the leader only under `secondaryPreferred` or `nearest` when no replica is left
    /// ([`replica::retry_replica`]). Else its range's leader as the routing table knows it, or another of its
    /// voters. Never a node lost during the statement.
    pub(super) fn node_for(&self, fragment: u32) -> Option<NodeId> {
        let entry = self.routes.lookup(self.starts.get(&fragment)?)?;
        let failed = self.senders.get(&fragment).copied().unwrap_or(NodeId(0));
        // Of a statement that reads learners: another learner of its tags, not the one that failed or a lost one.
        if let Some(reads) = self.learners {
            let learners = self.routes.learners(entry.group);
            let usable = |node: NodeId| node != failed && !self.gone.contains(&node);
            if let Some(node) = reads.node_for(self.me, (&entry, &learners), usable) {
                return Some(node);
            }
        }
        if let Some((pref, tags)) = self.prefer {
            // A range without a leader hint that this node leads, as its placement found: its leader is this node,
            // whose replica a retry under `secondary` never takes (FR-081).
            let entry = replica::with_local_leader(&entry, self.me, || {
                self.led_here.contains(&entry.group)
            });
            return replica::retry_replica(pref, &entry, (self.me, tags), self.gone, failed);
        }
        // The choice is the simulator's too (`teseladb_sqlexec::attempt_node`).
        teseladb_sqlexec::attempt_node::next_attempt_node(
            entry.leader_hint,
            &entry.voters,
            self.gone,
        )
    }
}

impl Hub {
    /// A new exchange of the statement.
    pub(super) fn exchange(&mut self) -> u32 {
        let exchange = self.next_exchange;
        self.next_exchange += 1;
        exchange
    }

    pub(super) fn send(&self, to: NodeId, frame: SqlFrame) {
        sql_exchange::send(self.me, to, frame);
    }

    /// Sends `filter` to the leaf fragments `fragments` that still read, and keeps it for their later attempts (025
    /// FR-052). A filter that keeps every row is not sent.
    pub(super) fn send_filter(&mut self, fragments: std::ops::Range<u32>, filter: &DynamicFilter) {
        if filter.low.is_none() && filter.high.is_none() && filter.values.is_none() {
            return;
        }
        let Ok(bytes) = filter.encode() else { return };
        for fragment in fragments {
            // A fragment that ended has nothing left to read.
            if self.ends.contains_key(&fragment) {
                crate::sql_filter_trace::note(crate::sql_filter_trace::Step::FragmentEndedFirst, 1);
                continue;
            }
            crate::sql_filter_trace::note(crate::sql_filter_trace::Step::FilterSent, 1);
            let kept = self.filters.entry(fragment).or_default();
            // A top-k's threshold that tightened replaces, for a later attempt, the one sent before.
            kept.retain(|(column, older)| {
                !DynamicFilter::decode(column, older).is_ok_and(|older| filter.supersedes(&older))
            });
            kept.push((filter.column.clone(), bytes.clone()));
            if let Some(&node) = self.senders.get(&fragment) {
                self.send(node, self.filter_frame(fragment, &filter.column, bytes.clone()));
            }
            FILTERS_SENT.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Sends the credit frame `frame` that grants `sender` bytes to `node`, unless the sender is a fragment of a join's
    /// probe side whose bounds did not go yet: then it waits for them ([`Hub::bounds_went`]).
    pub(super) fn grant(&mut self, sender: u32, node: NodeId, frame: SqlFrame) {
        if let Some((node, frame)) = self.held.grant(sender, (node, frame)) {
            self.send(node, frame);
        }
    }

    /// The fragments `fragments` of a join's probe side read on their first credit and get no more until the join's
    /// bounds went to them (025 FR-052).
    pub(super) fn hold_credit(&mut self, fragments: std::ops::Range<u32>) {
        self.held.hold(fragments);
    }

    /// The bounds of a join went to the fragments `fragments` of its probe side, or the join had none to send: the
    /// credit they were owed goes after the filters, so the pieces they read from now on are planned with them.
    pub(super) fn bounds_went(&mut self, fragments: std::ops::Range<u32>) {
        for (node, frame) in self.held.release(fragments) {
            self.send(node, frame);
        }
    }

    pub(super) fn filter_frame(&self, fragment: u32, column: &str, filter: Bytes) -> SqlFrame {
        SqlFrame::Filter { statement: self.statement, fragment, column: column.to_owned(), filter }
    }

    /// Takes the bounds a partition of a keyed stage sent of its part of the build side (`bytes`, on `column`): once
    /// every partition of its join sent them, their union goes to the fragments of the join's probe side.
    fn take_bounds(&mut self, column: &str, bytes: &[u8]) {
        let Some(part) = DynamicFilter::part_of(bytes) else { return };
        let Ok(filter) = DynamicFilter::decode(column, bytes) else { return };
        let Some(join) = self.keyed_bounds.iter_mut().find(|join| join.partitions.contains(&part))
        else {
            return;
        };
        let (parts, joined) = join
            .heard
            .entry(column.to_owned())
            .or_insert_with(|| (BTreeSet::new(), filter.clone()));
        if parts.insert(part) && parts.len() > 1 {
            *joined = joined.union(&filter);
        }
        if *parts != join.partitions {
            return;
        }
        let (joined, probe) = (joined.clone(), join.probe.clone());
        crate::sql_filter_trace::note(crate::sql_filter_trace::Step::PartitionBoundsJoined, 1);
        self.send_filter(probe.clone(), &joined);
        self.bounds_went(probe);
    }

    pub(super) fn fail(&mut self, error: SqlError) {
        if self.failed.is_none() {
            self.failed = Some(error);
        }
    }

    /// The credits receiver `exchange` gives back, to their senders.
    pub(super) fn credits(&mut self, exchange: u32) {
        let Some(receiver) = self.receivers.get_mut(&exchange) else { return };
        let credits = receiver.credits();
        for credit in credits {
            if let Some(&node) = self.senders.get(&credit.sender) {
                let sender = credit.sender;
                self.grant(sender, node, credit_to_wire(self.statement, 0, credit));
            }
        }
    }

    /// Sends what the coordination of the fragments asks for; a new attempt gets the whole credit of its receiver.
    fn carry(&mut self, out: Vec<(NodeId, SqlFrame)>) {
        for (to, frame) in out {
            if let SqlFrame::Fragment(fragment) = &frame {
                let (exchange, id, attempt) =
                    (fragment.exchange, fragment.fragment, fragment.attempt);
                self.senders.insert(id, to);
                self.peers.watch(to);
                let next =
                    self.receivers.get_mut(&exchange).map(|receiver| receiver.next_attempt(id));
                self.send(to, frame);
                // The dynamic filters the earlier attempts had (025 FR-052), before any credit.
                for (column, filter) in self.filters.get(&id).cloned().unwrap_or_default() {
                    self.send(to, self.filter_frame(id, &column, filter));
                }
                // Its credit, held as the earlier attempts' while its join's bounds did not go.
                if let Some(credit) = next {
                    self.grant(id, to, credit_to_wire(self.statement, 0, credit));
                }
                // A fragment that feeds a keyed stage: each partition's first credit of the new attempt.
                if let Some(&partitions) = self.keyed.get(&exchange) {
                    for partition in 0..partitions {
                        let grant =
                            CreditFrame { exchange, sender: id, attempt, bytes: self.credit };
                        self.grant(id, to, credit_to_wire(self.statement, partition, grant));
                    }
                }
                continue;
            }
            self.send(to, frame);
        }
    }

    pub(super) fn take(&mut self, from: NodeId, frame: SqlFrame) {
        let rows =
            matches!(&frame, SqlFrame::Batch(batch) if matches!(batch.body, SqlBatchBody::Rows(_)));
        if rows {
            let SqlFrame::Batch(batch) = frame else { return };
            let Some((_, _, frame)) = batch_from_wire(batch) else { return };
            let exchange = frame.exchange;
            let received = match self.receivers.get_mut(&exchange) {
                Some(receiver) => receiver.receive(frame),
                None => Ok(()),
            };
            if let Err(error) = received {
                self.fail(error);
            }
            // The receiver owes the bytes back once it holds them, whole chunk or not: a piece larger than the
            // credit would wait forever otherwise.
            self.credits(exchange);
            return;
        }
        if let SqlFrame::Filter {
            fragment: crate::sql_filters::TO_COORDINATOR,
            column,
            filter,
            ..
        } = &frame
        {
            self.take_bounds(column, filter);
            return;
        }
        if let SqlFrame::End {
            fragment: Some(fragment), reason: SqlEndReason::Done, counters, ..
        } = &frame
            && self.coordination.is_current_end(from, *fragment)
        {
            // What it counted, for `EXPLAIN ANALYZE`; empty counters (an older node) are none. Only the end of the
            // attempt that runs now: one replaced may end well too, and its fragment, which still reads, must keep
            // getting its dynamic filters and count only once.
            self.ends.insert(*fragment, RemoteCounters::decode(counters));
        }
        // A retryable error runs the fragment again on its range's leader, which may have moved, or on another
        // replica of a statement that reads replicas.
        // Field by field: the coordination is borrowed apart, mutably.
        let retry = Retry {
            me: self.me,
            routes: &self.routes,
            starts: &self.starts,
            gone: &self.lost,
            senders: &self.senders,
            prefer: self.prefer.as_ref(),
            learners: self.learners.as_ref(),
            led_here: &self.led_here,
        };
        let leader_of = |fragment: u32| retry.node_for(fragment);
        let out = self.coordination.on_frame(from, &frame, &leader_of);
        self.carry(out);
        self.verdict();
    }

    /// The first failure of the fragments, if they failed, as the statement's.
    pub(super) fn verdict(&mut self) {
        if let Verdict::Failed(error) = self.coordination.verdict() {
            self.fail(SqlError::External(Box::new(error)));
        }
    }

    /// The nodes it sent fragments to whose link this node lost since: their fragments run again on another node of
    /// their ranges, or the statement fails with a retryable error (a stage other than a leaf ran there, or no other
    /// node can run one), which frees its place, its memory and its files (025 FR-025, FR-055).
    fn check_peers(&mut self) {
        let lost = self.peers.take_lost();
        if lost.is_empty() {
            return;
        }
        self.lost.extend(lost.iter().copied());
        // A keyed cut with a partition there opens again on the partitions left, when it can; else the node's fall
        // ends the statement as before.
        self.reopen_trees();
        for node in lost {
            let retry = Retry {
                me: self.me,
                routes: &self.routes,
                starts: &self.starts,
                gone: &self.lost,
                senders: &self.senders,
                prefer: self.prefer.as_ref(),
                learners: self.learners.as_ref(),
                led_here: &self.led_here,
            };
            let leader_of = |fragment: u32| retry.node_for(fragment);
            let out = self.coordination.node_down(node, &leader_of);
            self.carry(out);
        }
        self.verdict();
    }

    /// Takes every frame that came, after the losses of the links to its fragments' nodes.
    pub(super) fn pump(&mut self) {
        self.check_peers();
        while let Some((from, frame)) = self.inbox.try_recv() {
            self.take(from, frame);
        }
        // Frames were dropped: the statement cannot be answered whole, and ends.
        if self.inbox.overflowed() {
            self.fail(sql_exchange::mailbox_overflow());
        }
    }

    /// Parks until a frame comes or `WAIT` passes.
    pub(super) fn wait(&mut self) {
        if let Some((from, frame)) = self.inbox.recv_until(Instant::now() + WAIT) {
            self.take(from, frame);
        }
        self.pump();
    }

    /// Ends every fragment still running.
    pub(super) fn end(&mut self, reason: SqlEndReason) {
        let out = self.coordination.kill(reason);
        for (to, frame) in out {
            self.send(to, frame);
        }
    }
}

impl Opener {
    /// The fragment frame `id` of statement `statement`, of `spec` bytes, sending through `exchange` to `outputs`.
    pub(super) fn frame(
        &self,
        (statement, id): (u128, u32),
        spec: Vec<u8>,
        (exchange, outputs): (u32, &[SqlDestination]),
    ) -> SqlFragment {
        let (user, auth_db) = self.placement.user.clone().unwrap_or_default();
        SqlFragment {
            statement,
            fragment: id,
            attempt: 1,
            mark: self.placement.mark,
            deadline_ms: self.deadline_ms,
            user,
            auth_db,
            tenant: 0,
            spec: Bytes::from_vec(spec),
            pieces: Vec::new(),
            exchange,
            outputs: outputs.to_vec(),
        }
    }

    /// The bytes of the first credit of every sender.
    pub(super) fn bytes(&self) -> u32 {
        u32::try_from(self.credit).unwrap_or(u32::MAX)
    }
}

/// The fragments of the leaves of a keyed cut's last stage opened again, as pairs (old, new): fragment `k` of input
/// `i` of `old` with fragment `k` of input `i` of `new`, which replaces it. A leaf reads the same ranges in every
/// opening, so the dynamic filters the old one had hold for the new one.
pub(super) fn replaced_fragments(
    old: &[std::ops::Range<u32>],
    new: &[std::ops::Range<u32>],
) -> Vec<(u32, u32)> {
    old.iter().zip(new).flat_map(|(old, new)| old.clone().zip(new.clone())).collect()
}

/// `ends`, the counters the fragments and partitions of a statement sent, by the numbers `EXPLAIN ANALYZE` knows
/// them by: a fragment of a keyed cut opened again (FR-055) counts as the fragment of the first opening it stands
/// for (`aliases`), so its stage shows what the opening that finished counted.
pub(super) fn ends_by_first_opening(
    ends: &BTreeMap<u32, Option<RemoteCounters>>,
    aliases: &BTreeMap<u32, u32>,
) -> BTreeMap<u32, Option<RemoteCounters>> {
    ends.iter()
        .map(|(fragment, counters)| {
            (aliases.get(fragment).copied().unwrap_or(*fragment), counters.clone())
        })
        .collect()
}

/// `partitions` with each one on a node of `lost` moved to a partition left, in turn: as many partitions as before,
/// so the cut keeps its shape and every sender hashes over as many destinations. `None` when none is left.
pub(super) fn moved_partitions(
    partitions: &[(u32, u32)],
    lost: &BTreeSet<NodeId>,
) -> Option<Vec<(u32, u32)>> {
    teseladb_sqlexec::keyed::opening::moved_partitions(partitions, |node: u32| {
        lost.contains(&NodeId(u64::from(node)))
    })
}

/// An error that lets the client run the statement again.
pub(super) fn retryable(message: String) -> SqlError {
    SqlError::External(Box::new(teseladb_sqlexec::error::CodedError {
        code: teseladb_sqlexec::error::INTERNAL_ERROR,
        name: "RetryableError",
        message,
        retryable: true,
    }))
}
