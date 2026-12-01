//! A statement spread over the cluster as the physical planner builds it: the operator that gathers what the
//! fragments send, the factories of leaves and scans for a run and for a plan, and the filters sent to fragments.

use super::*;

impl std::fmt::Debug for Gathered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gathered").field("exchange", &self.exchange).finish_non_exhaustive()
    }
}

impl Operator for Gathered {
    fn step(&mut self, budget: &mut Budget, _input: &mut Inputs, _env: &StatementEnv) -> Step {
        let mut hub = self.hub.borrow_mut();
        hub.pump();
        // The first failure ends the statement: the driver stops at it.
        if let Some(error) = hub.failed.take() {
            return Step::Failed(error);
        }
        // A keyed cut opened again gathers through its new exchange.
        let exchange = match self.tree.and_then(|tree| hub.trees.get(tree)) {
            Some(tree) => tree.out,
            None => self.exchange,
        };
        let Some(receiver) = hub.receivers.get_mut(&exchange) else {
            return Step::Failed(SqlError::Internal(format!("no receiver of exchange {exchange}")));
        };
        if let Some(batch) = receiver.take_batch() {
            budget.charge_units(1);
            ROWS_GATHERED.fetch_add(batch.num_rows() as u64, Ordering::Relaxed);
            hub.credits(exchange);
            // What takes this batch cannot take it again: the cut is not opened again.
            if let Some(tree) = self.tree.and_then(|tree| hub.trees.get_mut(tree)) {
                tree.delivered = true;
            }
            return Step::Output(batch);
        }
        if receiver.is_finished() {
            return Step::Done;
        }
        hub.starved = true;
        Step::Yield
    }

    fn schema(&self) -> teseladb_columns::datatypes::SchemaRef {
        Rc::clone(&self.schema)
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "Gather"
    }
}

impl Spread<'_> {
    pub(super) fn place_of(&self, table: &TableReference) -> Option<&TablePlace> {
        self.placement.place_of(table)
    }

    pub(super) fn fragments(&mut self, spec: &ScanSpec) -> Result<Option<Box<dyn Operator>>> {
        // A column whose type cannot travel, or no ranges: the table is read here.
        let placement = self.placement;
        let Some((place, fragment)) = placement.seam_fragment(spec, self.batch_rows) else {
            return Ok(None);
        };
        let operators = scan_operators(spec, &fragment);
        self.open(place, fragment, Rc::clone(&spec.schema), operators).map(Some)
    }

    /// Opens a fragment of `fragment` on each range of `place`, and the receiver at the coordinator of what they send,
    /// batches of `schema`; each fragment runs `operators`, as `EXPLAIN` shows them.
    pub(super) fn open(
        &mut self,
        place: &TablePlace,
        fragment: teseladb_sqlexec::fragment::FragmentSpec,
        schema: teseladb_columns::datatypes::SchemaRef,
        operators: Vec<OperatorSpec>,
    ) -> Result<Box<dyn Operator>> {
        let senders = u32::try_from(place.ranges.len()).unwrap_or(u32::MAX);
        let (first, exchange) = {
            let mut hub = self.hub.borrow_mut();
            let first = hub.reserve(senders);
            let exchange = hub.gather_into((senders, first), &schema, self.opener.credit)?;
            let here = [SqlDestination { node: hub.me, core: this_core() }];
            hub.open_leaves(&self.opener, place, fragment, (exchange, first), &here)?;
            (first, exchange)
        };
        self.last_leaves = Some(first..first.saturating_add(senders));
        if let Some(stages) = &mut self.stages {
            stages.leaf(leaf_stage(place, operators, first, exchange));
        }
        Ok(Box::new(Gathered { hub: Rc::clone(&self.hub), exchange, schema, tree: None }))
    }
}

/// What sends the bounds an operator of the coordinator gives (a join's build side, a top-k's threshold) to the leaf
/// fragments `fragments` that still read, as dynamic filters on the columns the bounds name (025 FR-052).
fn filters_to(hub: &Rc<RefCell<Hub>>, fragments: std::ops::Range<u32>) -> BoundsSink {
    let hub = Rc::clone(hub);
    BoundsSink(Rc::new(move |bounds: &[KeyBounds]| {
        // The operator runs in the statement's driver, never inside a step of a receiver that holds the hub.
        let Ok(mut hub) = hub.try_borrow_mut() else { return };
        for filter in bounds.iter().filter_map(DynamicFilter::of_bounds) {
            hub.send_filter(fragments.clone(), &filter);
        }
    }))
}

/// [`filters_to`] for a hash join, which calls it once, when its build side is whole: after the filters, the credit
/// held back from the fragments goes to them ([`Hub::bounds_went`]), also when no bound can travel.
fn bounds_to(hub: &Rc<RefCell<Hub>>, fragments: std::ops::Range<u32>) -> BoundsSink {
    let hub = Rc::clone(hub);
    BoundsSink(Rc::new(move |bounds: &[KeyBounds]| {
        use crate::sql_filter_trace::{Step, note};
        note(Step::BoundsProduced, 1);
        // The join runs in the statement's driver, never inside a step of a receiver that holds the hub.
        let Ok(mut hub) = hub.try_borrow_mut() else {
            note(Step::HubBusy, 1);
            return;
        };
        for key in bounds {
            match DynamicFilter::of_bounds(key) {
                Some(filter) => hub.send_filter(fragments.clone(), &filter),
                None => note(Step::BoundsUntravelled, 1),
            }
        }
        hub.bounds_went(fragments.clone());
    }))
}

/// [`filters_to`] the leaf fragments of input `input` of the last stage of the hub's keyed cut `tree`, those of its
/// opening when the bounds come: a cut opened again after a node fell (FR-055) gets them in its new leaves.
fn tree_filters_to(hub: &Rc<RefCell<Hub>>, (tree, input): (usize, usize)) -> BoundsSink {
    let hub = Rc::clone(hub);
    BoundsSink(Rc::new(move |bounds: &[KeyBounds]| {
        let Ok(mut hub) = hub.try_borrow_mut() else { return };
        let Some(fragments) = hub.trees.get(tree).and_then(|t| t.inputs.get(input)).cloned() else {
            return;
        };
        for filter in bounds.iter().filter_map(DynamicFilter::of_bounds) {
            hub.send_filter(fragments.clone(), &filter);
        }
    }))
}

/// The core of this node the coordinator runs on.
pub(super) fn this_core() -> u16 {
    u16::try_from(wait::this_shard().unwrap_or(0)).unwrap_or(0)
}

impl LeafFactory for Spread<'_> {
    fn place(&self, scan: &ScanSpec) -> Option<(String, i64)> {
        self.place_of(&scan.table).map(|place| (place.collection.clone(), place.schema_version))
    }

    fn gather(&mut self, cut: &LeafCut) -> Result<Box<dyn Operator>> {
        let place = self
            .place_of(&cut.scan.table)
            .cloned()
            .ok_or_else(|| SqlError::Internal(format!("no ranges of {}", cut.scan.table)))?;
        self.open(&place, cut.spec.clone(), Rc::clone(&cut.schema), cut.operators.clone())
    }

    /// The cores of the nodes that hold the ranges of `scans` ([`Placement::partitions_of`]).
    fn partitions(&self, scans: &[&ScanSpec]) -> Vec<(u32, u32)> {
        self.placement.partitions_of(scans)
    }

    /// Sends the bounds a hash join over the last leaf gathered here takes of its build side to that leaf's
    /// fragments, as dynamic filters (025 FR-052).
    fn last_gather_filters(&mut self) -> Option<BoundsSink> {
        let fragments = self.last_leaves.clone()?;
        Some(filters_to(&self.hub, fragments))
    }

    /// [`Spread::last_gather_filters`] for a hash join over the leaf: its fragments read their first credit and get
    /// no more until the join's bounds went to them, since the coordinator gives a sender its bytes back as soon as it
    /// holds them and would otherwise let them read everything before the build side is whole (025 FR-052).
    fn last_join_filters(&mut self) -> Option<BoundsSink> {
        let fragments = self.last_leaves.clone()?;
        self.hub.borrow_mut().hold_credit(fragments.clone());
        Some(bounds_to(&self.hub, fragments))
    }

    /// Sends the threshold a top-k over the keyed stage opened last takes to the fragments of that stage's input
    /// `input`, as dynamic filters (025 FR-052).
    fn last_keyed_filters(&mut self, input: usize) -> Option<BoundsSink> {
        let tree = self.last_tree?;
        let known = self.hub.borrow().trees.get(tree).is_some_and(|t| input < t.inputs.len());
        known.then(|| tree_filters_to(&self.hub, (tree, input)))
    }

    /// Whether every node reads chained keyed stages (025 FR-043, protocol 9).
    fn stage_chains(&self) -> bool {
        self.placement.stage_chains
    }

    /// Opens the partitions of `cut` on their nodes and cores, after the stages that feed it (each on the same
    /// partitions, sending to it), with the fragments of every leaf under them, which send to their stage as its spec
    /// says; the partitions of `cut` send to the coordinator, which gathers. The hub keeps the cut, to open it again
    /// on the partitions left when a node that runs some of them falls before any of its rows reached the coordinator.
    fn gather_keyed(&mut self, cut: &KeyedCut) -> Result<Box<dyn Operator>> {
        let opener = Rc::clone(&self.opener);
        let tree = {
            let mut hub = self.hub.borrow_mut();
            let (out, opened) = hub.open_cut(&opener, cut, &mut self.stages)?;
            hub.trees.push(StageTree {
                cut: cut.clone(),
                partitions: cut.partitions.clone(),
                out,
                openings: 1,
                delivered: false,
                members: opened.members,
                first: opened.order,
                // A top-k over the cut sends its threshold to the leaf fragments of the cut's last stage (025 FR-052).
                inputs: opened.inputs,
            });
            hub.trees.len() - 1
        };
        self.last_tree = Some(tree);
        KEYED_STAGES.fetch_add(u64::try_from(cut.stages().len()).unwrap_or(1), Ordering::Relaxed);
        Ok(Box::new(Gathered {
            hub: Rc::clone(&self.hub),
            exchange: 0,
            schema: Rc::clone(&cut.schema),
            tree: Some(tree),
        }))
    }
}

impl ScanFactory for Spread<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> Result<Box<dyn Operator>> {
        if spec.ranges.is_empty() {
            return self.local.scan(spec);
        }
        match self.fragments(spec)? {
            Some(gathered) => Ok(gathered),
            None => self.local.scan(spec),
        }
    }
}

/// An operator of `schema` that gives no rows: what [`Planned`] builds where [`Spread`] would read.
pub(super) fn nothing(schema: &teseladb_columns::datatypes::SchemaRef) -> Box<dyn Operator> {
    Box::new(BatchSource::new(Rc::clone(schema), Vec::new()))
}

impl Planned<'_> {
    /// A new exchange, numbered as the hub numbers them.
    pub(super) fn exchange(&mut self) -> u32 {
        let exchange = self.next_exchange;
        self.next_exchange += 1;
        exchange
    }

    /// Records the leaf of `place` whose fragments run `operators`, as [`Spread::open`] opens it.
    fn leaf(&mut self, place: &TablePlace, operators: Vec<OperatorSpec>) {
        let first = self.next_fragment;
        let exchange = self.exchange();
        self.next_fragment += u32::try_from(place.ranges.len()).unwrap_or(u32::MAX);
        self.stages.leaf(leaf_stage(place, operators, first, exchange));
    }
}

impl ScanFactory for Planned<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> Result<Box<dyn Operator>> {
        if !spec.ranges.is_empty() {
            let placement = self.placement;
            if let Some((place, fragment)) = placement.seam_fragment(spec, self.batch_rows) {
                self.leaf(place, scan_operators(spec, &fragment));
            }
        }
        Ok(nothing(&spec.schema))
    }
}

impl LeafFactory for Planned<'_> {
    fn place(&self, scan: &ScanSpec) -> Option<(String, i64)> {
        self.placement
            .place_of(&scan.table)
            .map(|place| (place.collection.clone(), place.schema_version))
    }

    fn gather(&mut self, cut: &LeafCut) -> Result<Box<dyn Operator>> {
        let placement = self.placement;
        let place = placement
            .place_of(&cut.scan.table)
            .ok_or_else(|| SqlError::Internal(format!("no ranges of {}", cut.scan.table)))?;
        self.leaf(place, cut.operators.clone());
        Ok(nothing(&cut.schema))
    }

    fn partitions(&self, scans: &[&ScanSpec]) -> Vec<(u32, u32)> {
        self.placement.partitions_of(scans)
    }

    fn stage_chains(&self) -> bool {
        self.placement.stage_chains
    }

    fn gather_keyed(&mut self, cut: &KeyedCut) -> Result<Box<dyn Operator>> {
        let out = self.exchange();
        self.keyed(cut, out)?;
        Ok(nothing(&cut.schema))
    }
}

impl Planned<'_> {
    /// Records the keyed stage `cut`, sending through `out`, after what feeds it, numbered as [`Hub::number`]
    /// numbers them: its number.
    pub(super) fn keyed(&mut self, cut: &KeyedCut, out: u32) -> Result<StageId> {
        let placement = self.placement;
        let mut feeds = Vec::new();
        for input in &cut.inputs {
            let exchange = self.exchange();
            match input {
                KeyedInput::Leaf(leaf) => {
                    let place = placement.place_of(&leaf.scan.table).ok_or_else(|| {
                        SqlError::Internal(format!("no ranges of {}", leaf.scan.table))
                    })?;
                    let first = self.next_fragment;
                    self.next_fragment += u32::try_from(place.ranges.len()).unwrap_or(u32::MAX);
                    let shown = leaf_stage(place, leaf.operators.clone(), first, exchange);
                    feeds.push((StageFeed::Leaf(shown), leaf_exchange(leaf)));
                }
                KeyedInput::Stage(below) => {
                    let id = self.keyed(below, exchange)?;
                    feeds.push((StageFeed::Stage(id), stage_exchange(below)));
                }
            }
        }
        let first = self.next_fragment;
        self.next_fragment += u32::try_from(cut.partitions.len()).unwrap_or(u32::MAX);
        Ok(self.stages.keyed(feeds, cut.partitions.clone(), (cut.operator.clone(), first, out)))
    }
}
