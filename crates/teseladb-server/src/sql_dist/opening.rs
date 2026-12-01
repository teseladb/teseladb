//! How the hub opens a statement's fragments: the leaves of each table, the trees of keyed stages and their cuts,
//! and the trees opened again when a node is lost.

use super::*;

use teseladb_sqlexec::keyed::StageSpec;

/// The numbers of a keyed stage of a cut: its partitions, the exchange they send through, and what feeds each of
/// its inputs, with the input's exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Shape {
    /// The number of its first partition.
    pub(super) first_partition: u32,
    /// How many partitions it has.
    pub(super) partitions: u32,
    /// The exchange its partitions send through.
    pub(super) out: u32,
    /// Each input: the exchange that brings it and what sends through it.
    pub(super) inputs: Vec<(u32, Feed)>,
}

/// What sends through an input of a keyed stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Feed {
    /// The fragments of a leaf, numbered from `first`.
    Leaf {
        /// The number of its first fragment.
        first: u32,
        /// How many fragments it has.
        senders: u32,
    },
    /// The partitions of another keyed stage.
    Stage(Shape),
}

/// One opening of a numbered cut: the partitions of a stage, or the fragments of a leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OpenStep {
    /// The partitions of the stage numbered from `first`.
    Partitions {
        /// The number of its first partition.
        first: u32,
        /// How many partitions it has.
        count: u32,
    },
    /// The fragments of a leaf numbered from `first`, sending through `exchange`.
    Leaves {
        /// The number of its first fragment.
        first: u32,
        /// How many fragments it has.
        count: u32,
        /// The exchange they send through.
        exchange: u32,
    },
}

/// The order a cut opens in, from its last stage down: each stage's partitions, then, input by input, what sends to
/// them (a lower stage in the same order, or a leaf's fragments). A receiver is open before any of its senders, so
/// their first frames do not wait on its node for it (a node keeps only a bounded number of early frames of a
/// statement, and drops the others).
pub(super) fn opening_order(shape: &Shape) -> Vec<OpenStep> {
    let mut steps = Vec::new();
    push_order(shape, &mut steps);
    steps
}

fn push_order(shape: &Shape, steps: &mut Vec<OpenStep>) {
    steps.push(OpenStep::Partitions { first: shape.first_partition, count: shape.partitions });
    for (exchange, feed) in &shape.inputs {
        match feed {
            Feed::Stage(below) => push_order(below, steps),
            Feed::Leaf { first, senders } => {
                steps.push(OpenStep::Leaves { first: *first, count: *senders, exchange: *exchange })
            }
        }
    }
}

/// A numbered stage as it opens: its specification with its inputs' exchanges and senders, its partitions, and the
/// exchange and destinations it sends to.
type PreparedStage = (StageSpec, Vec<SqlDestination>, (u32, Vec<SqlDestination>));

/// A numbered leaf as it opens: the leaf, its place, and the partitions of the stage it feeds.
type PreparedLeaf<'a> = (&'a LeafCut, &'a TablePlace, Vec<SqlDestination>);

/// What a numbered cut opens, by the number of the first partition of each stage and of the first fragment of each
/// leaf.
#[derive(Debug, Default)]
struct Prepared<'a> {
    stages: BTreeMap<u32, PreparedStage>,
    leaves: BTreeMap<u32, PreparedLeaf<'a>>,
}

impl Hub {
    /// Numbers `count` fragments or partitions: the number of the first.
    pub(super) fn reserve(&mut self, count: u32) -> u32 {
        let first = self.next_fragment;
        self.next_fragment = self.next_fragment.saturating_add(count);
        first
    }

    /// A new exchange that gathers at the coordinator what `senders` senders numbered from `first` send, batches of
    /// `schema`, each sender with `credit` bytes first: its receiver listens.
    pub(super) fn gather_into(
        &mut self,
        (senders, first): (u32, u32),
        schema: &teseladb_columns::datatypes::SchemaRef,
        credit: u64,
    ) -> Result<u32> {
        let exchange = self.exchange();
        // The fragments are numbered across the statement's exchanges.
        let receiver = ExchangeReceiver::try_new(exchange, senders, credit, Rc::clone(schema))?
            .with_first_sender(first);
        self.receivers.insert(exchange, receiver);
        let statement = self.statement;
        self.inbox.listen(Endpoint::Receiver { statement, exchange, partition: 0 });
        Ok(exchange)
    }

    /// The node that runs a fragment of `range`: the one placed, or, when that one was lost during the statement,
    /// another learner of the statement's tags when it reads learners (FR-081), else its range's leader as the routing
    /// table knows it now, or another of its voters (FR-055).
    fn range_node(&self, range: &RangePlace) -> Option<NodeId> {
        if !self.lost.contains(&range.node) {
            return Some(range.node);
        }
        let entry = self.routes.lookup(&range.start)?;
        // Of a statement that reads learners: another learner of its tags before the leader (FR-081).
        if let Some(reads) = &self.learners {
            let learners = self.routes.learners(entry.group);
            let usable = |node: NodeId| !self.lost.contains(&node);
            if let Some(node) = reads.node_for(self.me, (&entry, &learners), usable) {
                return Some(node);
            }
        }
        teseladb_sqlexec::attempt_node::next_attempt_node(
            entry.leader_hint,
            &entry.voters,
            &self.lost,
        )
    }

    /// Opens one fragment of `fragment` per range of `place`, numbered from `first`, sending through `exchange` to
    /// `outputs`; each gets the whole credit of every partition.
    pub(super) fn open_leaves(
        &mut self,
        opener: &Opener,
        place: &TablePlace,
        mut fragment: FragmentSpec,
        (exchange, first): (u32, u32),
        outputs: &[SqlDestination],
    ) -> Result<()> {
        fragment.statement = opener.statement.clone();
        fragment.client_batch_rows = opener.client_batch_rows;
        // A collection with released windows: each fragment reads the files the statement's mark takes beside its
        // range (025 FR-064).
        fragment.archive = place.archive;
        // A fragment that only counts its rows, or only takes `min` and `max` of columns, may send the count of its
        // range or the bounds of its blocks where they are exact; with the archive, the statistics of the row groups
        // of the files it takes whole (025 T240).
        fragment.statistics = match fragment.archive {
            false => {
                place.statistics
                    && (teseladb_sqlexec::statistics::counts_only(&fragment)
                        || teseladb_sqlexec::statistics::bounds_only(&fragment).is_some())
            }
            true => {
                place.archive_statistics
                    && teseladb_sqlexec::statistics::archive_shape(&fragment).is_some()
            }
        };
        // A probe side of a join with a broadcast build side sends to the partition on its own core.
        let local = fragment.clone();
        let places: Vec<(u32, u32)> =
            outputs.iter().map(|output| (node_u32(output.node), u32::from(output.core))).collect();
        for (index, range) in place.ranges.iter().enumerate() {
            let id = first.saturating_add(u32::try_from(index).unwrap_or(u32::MAX));
            let node = self.range_node(range).ok_or_else(|| {
                retryable(format!("no node left runs the range of fragment {id}"))
            })?;
            fragment.scan.start.clone_from(&range.start);
            fragment.scan.end.clone_from(&range.end);
            fragment.out.kind = teseladb_sqlexec::keyed::resolve_local(
                &local,
                &places,
                (node_u32(node), u32::from(range.core)),
            );
            let frame = opener.frame((self.statement, id), fragment.encode()?, (exchange, outputs));
            let (node, wire) = self.coordination.open(node, frame);
            self.senders.insert(id, node);
            self.peers.watch(node);
            self.starts.insert(id, range.start.clone());
            self.send(node, wire);
            for partition in 0..outputs.len() {
                let grant = CreditFrame { exchange, sender: id, attempt: 1, bytes: opener.bytes() };
                let partition = u32::try_from(partition).unwrap_or(u32::MAX);
                self.send(node, credit_to_wire(self.statement, partition, grant));
            }
        }
        Ok(())
    }

    /// Numbers the keyed stage `cut`, sending through `out` to `outputs`, after the stages that feed it (each on the
    /// same partitions, sending to this one) and the fragments of its leaves, without sending anything: what each
    /// opens goes to `prepared`. The numbers of its partitions and of what feeds them, and, when `stages` records
    /// them, its number there. The numbers are those [`Planned::keyed`] gives (`EXPLAIN` agrees with the run); the
    /// frames go out afterwards in [`opening_order`].
    fn number<'a>(
        &mut self,
        (opener, cut): (&'a Opener, &'a KeyedCut),
        (out, outputs): (u32, &[SqlDestination]),
        stages: &mut Option<SpreadStages>,
        prepared: &mut Prepared<'a>,
    ) -> Result<(Shape, Option<StageId>)> {
        let destinations: Vec<SqlDestination> = cut
            .partitions
            .iter()
            .map(|&(node, core)| SqlDestination {
                node: NodeId(u64::from(node)),
                core: u16::try_from(core).unwrap_or(0),
            })
            .collect();
        let partitions = u32::try_from(destinations.len()).unwrap_or(u32::MAX);
        let mut stage = cut.stage.clone();
        stage.credit = opener.credit;
        // The partitions see the statement as its leaves do (FR-040), and count when it is an `EXPLAIN ANALYZE`
        // (FR-039): `StageSpec::statement` is its first input's.
        stage.set_statement(&opener.statement, opener.client_batch_rows);
        stage.out.destinations =
            outputs.iter().map(|output| (node_u32(output.node), u32::from(output.core))).collect();
        let mut feeds = Vec::new();
        let mut inputs = Vec::new();
        for (index, input) in cut.inputs.iter().enumerate() {
            let exchange = self.exchange();
            let (first, senders) = match input {
                KeyedInput::Leaf(leaf) => {
                    let place = opener.placement.place_of(&leaf.scan.table).ok_or_else(|| {
                        SqlError::Internal(format!("no ranges of {}", leaf.scan.table))
                    })?;
                    let senders = u32::try_from(place.ranges.len()).unwrap_or(u32::MAX);
                    let first = self.reserve(senders);
                    self.keyed.insert(exchange, partitions);
                    let shown = leaf_stage(place, leaf.operators.clone(), first, exchange);
                    feeds.push((StageFeed::Leaf(shown), leaf_exchange(leaf)));
                    prepared.leaves.insert(first, (leaf, place, destinations.clone()));
                    inputs.push((exchange, Feed::Leaf { first, senders }));
                    (first, senders)
                }
                KeyedInput::Stage(below) => {
                    let (shape, id) = self.number(
                        (opener, &**below),
                        (exchange, &destinations),
                        stages,
                        prepared,
                    )?;
                    if let Some(id) = id {
                        feeds.push((StageFeed::Stage(id), stage_exchange(below)));
                    }
                    let numbers = (shape.first_partition, shape.partitions);
                    inputs.push((exchange, Feed::Stage(shape)));
                    numbers
                }
            };
            let item = stage
                .inputs
                .get_mut(index)
                .ok_or_else(|| SqlError::Internal("a keyed stage without its input".into()))?;
            item.exchange = exchange;
            item.first_sender = first;
            item.senders = senders;
        }
        let first_partition = self.reserve(partitions);
        // A hash join that drops unmatched probe rows over a probe side a leaf reads: its partitions send the bounds
        // of their build sides here, which go to that leaf's fragments once every partition sent them (025 FR-052).
        if let StageOp::HashJoin { kind, build, null_equal, null_aware, .. } = &stage.op
            && drops_unmatched_probe_rows(*kind, *build, *null_equal, *null_aware)
        {
            let probe = usize::from(*build == BuildSide::Left);
            if let (Some(KeyedInput::Leaf(_)), Some(input)) =
                (cut.inputs.get(probe), stage.inputs.get(probe))
            {
                self.keyed_bounds.push(KeyedBounds {
                    partitions: (first_partition..first_partition + partitions).collect(),
                    probe: input.first_sender..input.first_sender + input.senders,
                    heard: BTreeMap::new(),
                });
            }
        }
        let id = stages.as_mut().map(|stages| {
            stages.keyed(
                feeds,
                cut.partitions.clone(),
                (cut.operator.clone(), first_partition, out),
            )
        });
        prepared.stages.insert(first_partition, (stage, destinations, (out, outputs.to_vec())));
        Ok((Shape { first_partition, partitions, out, inputs }, id))
    }

    /// Sends what `step` of a numbered cut opens: the partitions of a stage, with the first credit of each from every
    /// destination it sends to, or the fragments of a leaf. What it opens goes to `opened`.
    fn open_step(
        &mut self,
        opener: &Opener,
        prepared: &Prepared<'_>,
        step: OpenStep,
        opened: &mut Opened,
    ) -> Result<()> {
        match step {
            OpenStep::Partitions { first, count } => {
                let (stage, destinations, (out, outputs)) =
                    prepared.stages.get(&first).ok_or_else(|| {
                        SqlError::Internal(format!(
                            "keyed stage {first} opened without its numbers"
                        ))
                    })?;
                if usize::try_from(count).ok() != Some(destinations.len()) {
                    return Err(SqlError::Internal(format!(
                        "keyed stage {first} numbered {count} partitions and has {}",
                        destinations.len()
                    )));
                }
                for (place, destination) in destinations.iter().enumerate() {
                    let partition = u32::try_from(place).unwrap_or(u32::MAX);
                    let mut spec = stage.clone();
                    spec.partition = partition;
                    spec.core = u32::from(destination.core);
                    // A local exchange goes to the partition of the same place of the next stage, on the same core.
                    spec.out.kind = resolve_stage_local(&stage.out, partition);
                    let id = first + partition;
                    let frame = opener.frame(
                        (self.statement, id),
                        spec.encode()?,
                        (*out, outputs.as_slice()),
                    );
                    let (node, wire) = self.coordination.open_stage(destination.node, frame);
                    self.senders.insert(id, node);
                    self.peers.watch(node);
                    self.send(node, wire);
                    // Its first credit from every destination it sends to.
                    for to in 0..outputs.len() {
                        let grant = CreditFrame {
                            exchange: *out,
                            sender: id,
                            attempt: 1,
                            bytes: opener.bytes(),
                        };
                        let to = u32::try_from(to).unwrap_or(u32::MAX);
                        self.send(node, credit_to_wire(self.statement, to, grant));
                    }
                    opened.members.insert(id);
                    opened.order.push(id);
                }
            }
            OpenStep::Leaves { first, count, exchange } => {
                let (leaf, place, destinations) = prepared.leaves.get(&first).ok_or_else(|| {
                    SqlError::Internal(format!("leaf {first} of a keyed cut without its numbers"))
                })?;
                self.open_leaves(
                    opener,
                    place,
                    leaf.spec.clone(),
                    (exchange, first),
                    destinations,
                )?;
                opened.members.extend(first..first.saturating_add(count));
                opened.order.extend(first..first.saturating_add(count));
            }
        }
        Ok(())
    }

    /// Opens the keyed cut `cut` and the exchange that gathers what its last stage gives at the coordinator: that
    /// exchange, and what it opened.
    pub(super) fn open_cut(
        &mut self,
        opener: &Opener,
        cut: &KeyedCut,
        stages: &mut Option<SpreadStages>,
    ) -> Result<(u32, Opened)> {
        let out = self.exchange();
        let statement = self.statement;
        self.inbox.listen(Endpoint::Receiver { statement, exchange: out, partition: 0 });
        let here = [SqlDestination { node: self.me, core: this_core() }];
        let mut prepared = Prepared::default();
        let (shape, _) = self.number((opener, cut), (out, &here), stages, &mut prepared)?;
        debug_assert_eq!(shape.out, out, "the last stage sends to the coordinator");
        let mut opened = Opened {
            // The leaf fragments of each input of the last stage, where a top-k over it sends its threshold; none for
            // an input another stage feeds.
            inputs: shape
                .inputs
                .iter()
                .map(|(_, feed)| match feed {
                    Feed::Leaf { first, senders } => *first..first.saturating_add(*senders),
                    Feed::Stage(_) => 0..0,
                })
                .collect(),
            ..Opened::default()
        };
        // Each receiver opens before its senders: a sender's first frames find it open on its node.
        for step in opening_order(&shape) {
            self.open_step(opener, &prepared, step, &mut opened)?;
        }
        let receiver = ExchangeReceiver::try_new(
            out,
            shape.partitions,
            opener.credit,
            Rc::clone(&cut.schema),
        )?
        .with_first_sender(shape.first_partition);
        self.receivers.insert(out, receiver);
        Ok((out, opened))
    }

    /// Opens again, on the partitions left, every keyed cut with a partition on a node lost, when none of its rows
    /// reached the coordinator yet and it was opened fewer than three times (FR-055): its old fragments and
    /// partitions end where they still run and are followed no more, and the coordinator gathers the new opening
    /// through a new exchange, so nothing of the old one counts. Any other cut is left as it is: the node's fall ends
    /// the statement with a retryable error. Not under a read preference that reads replicas.
    pub(super) fn reopen_trees(&mut self) {
        let Some(opener) = self.opener.clone() else { return };
        if self.prefer.is_some() {
            return;
        }
        let on_lost: BTreeSet<u32> =
            self.lost.iter().flat_map(|&node| self.coordination.stages_on(node)).collect();
        for index in 0..self.trees.len() {
            let Some(tree) = self.trees.get(index) else { continue };
            if tree.members.is_disjoint(&on_lost)
                || tree.delivered
                || tree.openings >= crate::sql_fragments::MAX_ATTEMPTS
            {
                continue;
            }
            let Some(partitions) = moved_partitions(&tree.partitions, &self.lost) else { continue };
            let (members, old_out) = (tree.members.clone(), tree.out);
            let old_inputs = tree.inputs.clone();
            let cut = tree.cut.on_partitions(&partitions);
            for &fragment in &members {
                if let Some(&node) = self.senders.get(&fragment)
                    && !self.lost.contains(&node)
                {
                    let end = SqlFrame::End {
                        statement: self.statement,
                        fragment: Some(fragment),
                        reason: SqlEndReason::Cancelled,
                        counters: Bytes::default(),
                    };
                    self.send(node, end);
                }
            }
            self.coordination.abandon(&members);
            self.receivers.remove(&old_out);
            // What the abandoned opening counted goes: `EXPLAIN ANALYZE` shows the opening that finishes.
            self.ends.retain(|fragment, _| !members.contains(fragment));
            match self.open_cut(&opener, &cut, &mut None) {
                Ok((out, opened)) => {
                    // The dynamic filters the old leaves had go to those that replace them (025 FR-052).
                    self.carry_filters(&replaced_fragments(&old_inputs, &opened.inputs));
                    if let Some(tree) = self.trees.get_mut(index) {
                        // Each new fragment counts as the one of the first opening it stands for.
                        for (&new, &first) in opened.order.iter().zip(&tree.first) {
                            self.aliases.insert(new, first);
                        }
                        tree.out = out;
                        tree.partitions = partitions;
                        tree.openings = tree.openings.saturating_add(1);
                        tree.members = opened.members;
                        // A top-k over the cut sends its threshold to the new leaves from now on.
                        tree.inputs = opened.inputs;
                    }
                    CUTS_REOPENED.fetch_add(1, Ordering::Relaxed);
                    metrics::fragment_retried();
                }
                Err(error) => self.fail(error),
            }
        }
    }

    /// Gives the new fragment of each pair of `replaced` (old, new) the dynamic filters kept for the old one, and
    /// sends them to it: they hold for it, which reads the same range at the same mark.
    fn carry_filters(&mut self, replaced: &[(u32, u32)]) {
        for &(old, new) in replaced {
            let Some(kept) = self.filters.get(&old).cloned() else { continue };
            if let Some(&node) = self.senders.get(&new) {
                for (column, filter) in &kept {
                    self.send(node, self.filter_frame(new, column, filter.clone()));
                }
            }
            self.filters.entry(new).or_default().extend(kept);
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::sql_exchange::{Route, Router, batch_to_wire};
    use teseladb_sqlexec::exchange::BatchFrame;

    const STATEMENT: u128 = 7;

    /// A frame of rows that sender `sender` of `exchange` sends to its partition `partition`.
    fn rows(exchange: u32, sender: u32, partition: u32) -> SqlFrame {
        let frame = BatchFrame {
            exchange,
            sender,
            attempt: 1,
            chunk: 0,
            seq: 0,
            last_of_chunk: true,
            last_of_sender: false,
            bytes: vec![0; 8],
        };
        batch_to_wire(STATEMENT, partition, &frame)
    }

    /// By the first partition of each stage: the exchanges it receives through and the one it sends through; and by
    /// exchange, how many partitions receive through it.
    fn collect(
        shape: &Shape,
        stages: &mut BTreeMap<u32, (Vec<u32>, u32)>,
        receivers: &mut BTreeMap<u32, u32>,
    ) {
        let receives = shape.inputs.iter().map(|(exchange, _)| *exchange).collect();
        stages.insert(shape.first_partition, (receives, shape.out));
        for (exchange, feed) in &shape.inputs {
            receivers.insert(*exchange, shape.partitions);
            if let Feed::Stage(below) = feed {
                collect(below, stages, receivers);
            }
        }
    }

    /// Lane R56: a cut of three stages, each with a leaf of its own and the lower two feeding the one above, numbered as
    /// `Hub::number` numbers it. Opened in [`opening_order`], with each opening's receivers registered on the node
    /// before the next opening sends, no sender's first frame finds its receiver missing: the node's queue of early
    /// frames stays empty.
    #[test]
    fn a_three_level_cut_opens_every_receiver_before_its_senders_and_no_early_frame_waits() {
        let bottom = Shape {
            first_partition: 2,
            partitions: 2,
            out: 2,
            inputs: vec![(3, Feed::Leaf { first: 0, senders: 2 })],
        };
        let middle = Shape {
            first_partition: 6,
            partitions: 2,
            out: 1,
            inputs: vec![(2, Feed::Stage(bottom)), (4, Feed::Leaf { first: 4, senders: 2 })],
        };
        let top = Shape {
            first_partition: 10,
            partitions: 2,
            out: 0,
            inputs: vec![(1, Feed::Stage(middle)), (5, Feed::Leaf { first: 8, senders: 2 })],
        };
        let steps = opening_order(&top);
        assert_eq!(
            steps,
            vec![
                OpenStep::Partitions { first: 10, count: 2 },
                OpenStep::Partitions { first: 6, count: 2 },
                OpenStep::Partitions { first: 2, count: 2 },
                OpenStep::Leaves { first: 0, count: 2, exchange: 3 },
                OpenStep::Leaves { first: 4, count: 2, exchange: 4 },
                OpenStep::Leaves { first: 8, count: 2, exchange: 5 },
            ],
            "each stage before the stages and leaves that send to it"
        );
        let (mut stages, mut receivers) = (BTreeMap::new(), BTreeMap::new());
        collect(&top, &mut stages, &mut receivers);
        // The coordinator gathers the last stage through one partition, open before anything else.
        receivers.insert(top.out, 1);
        let mut router = Router::default();
        let coordinator =
            Endpoint::Receiver { statement: STATEMENT, exchange: top.out, partition: 0 };
        router.register(coordinator, 0, 1);
        let mut mailbox = 2;
        let mut sent = 0;
        for step in steps {
            let (senders, exchange) = match step {
                OpenStep::Partitions { first, count } => {
                    let (receives, out) = stages.get(&first).cloned().expect("a numbered stage");
                    for partition in 0..count {
                        for &exchange in &receives {
                            let endpoint =
                                Endpoint::Receiver { statement: STATEMENT, exchange, partition };
                            assert!(
                                router.register(endpoint, 0, mailbox).is_empty(),
                                "nothing waited"
                            );
                            mailbox += 1;
                        }
                    }
                    (first..first + count, out)
                }
                OpenStep::Leaves { first, count, exchange } => (first..first + count, exchange),
            };
            // Each sender sends at once to every partition it sends to.
            let to = receivers.get(&exchange).copied().expect("a receiving stage");
            for sender in senders {
                for partition in 0..to {
                    let route = router.route(NodeId(1), rows(exchange, sender, partition));
                    assert!(
                        matches!(route, Route::To { .. }),
                        "sender {sender} of exchange {exchange} found no receiver: {route:?}"
                    );
                    sent += 1;
                }
            }
        }
        assert!(sent > 0);
        assert_eq!(router.held_frames(), 0, "no early frame waits");
        assert_eq!(router.dropped_frames(), 0);
    }
}
