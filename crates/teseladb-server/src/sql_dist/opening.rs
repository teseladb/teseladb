//! How the hub opens a statement's fragments: the leaves of each table, the trees of keyed stages and their cuts,
//! and the trees opened again when a node is lost.

use super::*;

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

    /// Opens the keyed stage `cut` on its partitions, sending through `out` to `outputs`, after the stages that feed
    /// it (each on the same partitions, sending to this one) and with the fragments of its leaves: the number of its
    /// first partition, how many it has and, when `stages` records them, its number there. What it opens goes to
    /// `opened`.
    fn open_tree(
        &mut self,
        opener: &Opener,
        cut: &KeyedCut,
        (out, outputs): (u32, &[SqlDestination]),
        stages: &mut Option<SpreadStages>,
        opened: &mut Opened,
    ) -> Result<(u32, u32, Option<StageId>)> {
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
        let mut leaves = Vec::new();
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
                    leaves.push((leaf, place, exchange, first));
                    (first, senders)
                }
                KeyedInput::Stage(below) => {
                    let (first, senders, id) =
                        self.open_tree(opener, below, (exchange, &destinations), stages, opened)?;
                    if let Some(id) = id {
                        feeds.push((StageFeed::Stage(id), stage_exchange(below)));
                    }
                    (first, senders)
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
        // The leaf fragments of each input, where a top-k over this stage sends its threshold; none for an input
        // another stage feeds. The outermost stage of a cut is opened last, so its inputs are what stays.
        opened.inputs = cut
            .inputs
            .iter()
            .zip(&stage.inputs)
            .map(|(kind, input)| match kind {
                KeyedInput::Leaf(_) => input.first_sender..input.first_sender + input.senders,
                KeyedInput::Stage(_) => 0..0,
            })
            .collect();
        for (place, destination) in destinations.iter().enumerate() {
            let partition = u32::try_from(place).unwrap_or(u32::MAX);
            let mut spec = stage.clone();
            spec.partition = partition;
            spec.core = u32::from(destination.core);
            // A local exchange goes to the partition of the same place of the next stage, on the same core.
            spec.out.kind = resolve_stage_local(&stage.out, partition);
            let id = first_partition + partition;
            let frame = opener.frame((self.statement, id), spec.encode()?, (out, outputs));
            let (node, wire) = self.coordination.open_stage(destination.node, frame);
            self.senders.insert(id, node);
            self.peers.watch(node);
            self.send(node, wire);
            // Its first credit from every destination it sends to.
            for to in 0..outputs.len() {
                let grant =
                    CreditFrame { exchange: out, sender: id, attempt: 1, bytes: opener.bytes() };
                let to = u32::try_from(to).unwrap_or(u32::MAX);
                self.send(node, credit_to_wire(self.statement, to, grant));
            }
            opened.members.insert(id);
            opened.order.push(id);
        }
        for (leaf, place, exchange, first) in leaves {
            self.open_leaves(opener, place, leaf.spec.clone(), (exchange, first), &destinations)?;
            let count = u32::try_from(place.ranges.len()).unwrap_or(u32::MAX);
            opened.members.extend(first..first.saturating_add(count));
            opened.order.extend(first..first.saturating_add(count));
        }
        let id = stages.as_mut().map(|stages| {
            stages.keyed(
                feeds,
                cut.partitions.clone(),
                (cut.operator.clone(), first_partition, out),
            )
        });
        Ok((first_partition, partitions, id))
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
        let mut opened = Opened::default();
        let (first, count, _) = self.open_tree(opener, cut, (out, &here), stages, &mut opened)?;
        let receiver =
            ExchangeReceiver::try_new(out, count, opener.credit, Rc::clone(&cut.schema))?
                .with_first_sender(first);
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
