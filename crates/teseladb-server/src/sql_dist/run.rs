//! Running a spread statement: to its end ([`run`], [`run_counted`]) or opened for a cursor ([`open`],
//! [`SpreadRun`]), with its stages and its counters.

use super::*;

/// The wall-clock milliseconds of `control`'s deadline, as fragments look at it; none: never.
pub(super) fn deadline_ms(control: &Control) -> u64 {
    control.deadline().map_or(u64::MAX, |deadline| {
        let left = deadline.saturating_duration_since(Instant::now());
        crate::clock::wall_ms().saturating_add(u64::try_from(left.as_millis()).unwrap_or(u64::MAX))
    })
}

/// Every batch of `plan`, its scans of tables with ranges read by fragments on the nodes and cores of their ranges,
/// the rest made with `scans` and driven here, in the statement's engine thread.
///
/// # Errors
///
/// The error an operator or a fragment failed with; the statement's kill or deadline.
pub fn run(
    plan: &PhysicalPlan,
    scans: &mut dyn ScanFactory,
    env: &Rc<StatementEnv>,
    (control, options, temp): (&Control, StepOptions, Option<Arc<TempStore>>),
    placement: &Placement,
    sizes: (u64, u64),
) -> Result<Vec<Batch>> {
    let mut run = open(plan, scans, env, (control, temp), placement, sizes)?;
    let answer = run.all(control, options);
    run.finish(answer.as_ref().err());
    answer
}

/// [`run`] for `EXPLAIN ANALYZE` (FR-039): the same cut and the same fragments, every batch, and what each operator of
/// [`stages`] did: the coordinator's as it counted them, each leaf's and keyed stage's as their fragments and
/// partitions counted them where they ran and told it in their `SqlEnd`. A fragment of a node that sends no counters
/// (an older one) adds nothing.
///
/// # Errors
///
/// The error an operator or a fragment failed with; the statement's kill or deadline.
pub fn run_counted(
    plan: &PhysicalPlan,
    scans: &mut dyn ScanFactory,
    env: &Rc<StatementEnv>,
    (control, options, temp): (&Control, StepOptions, Option<Arc<TempStore>>),
    placement: &Placement,
    sizes: (u64, u64),
) -> Result<(Vec<Batch>, AnalyzeCounters)> {
    let opening = Opening { control, temp, placement, sizes, counted: true };
    let mut run = open_in(plan, scans, env, opening)?;
    let answer = run.all(control, options);
    if answer.is_ok() {
        run.wait_for_ends(control);
    }
    let counters = run.counters();
    run.finish(answer.as_ref().err());
    answer.map(|batches| (batches, counters))
}

/// What `EXPLAIN ANALYZE` shows of a spread run: each operator of the coordinator's stage (`stages`' last) as
/// `coordinator` counted it, with the coordinator's `coordinator_peak` of memory; each operator of a leaf or keyed
/// stage summed over the counters its fragments or partitions sent (`ends`, by their number), with the highest peak
/// of memory among them. A fragment that ended without counters (an older node) adds nothing.
pub fn counters_of(
    stages: &SpreadStages,
    coordinator: &PlanStats,
    ends: &BTreeMap<u32, Option<RemoteCounters>>,
    coordinator_peak: u64,
) -> AnalyzeCounters {
    let mut counters = AnalyzeCounters::default();
    let at = stages.coordinator();
    for (number, done) in coordinator.all().iter().enumerate() {
        counters.record(at, number, done);
    }
    counters.record_peak(at, coordinator_peak);
    for (stage, numbers) in stages.fragments() {
        for fragment in numbers {
            let Some(Some(remote)) = ends.get(&fragment) else { continue };
            for (number, done) in remote.operators.iter().enumerate() {
                counters.record(stage, number, done);
            }
            counters.record_peak(stage, remote.memory_peak);
        }
    }
    counters
}

/// The stages `plan` runs in when its tables are spread over the ranges of `placement`, as `EXPLAIN` shows them
/// (FR-039): the leaves and keyed stages [`run`] would open, by the same cut ([`instantiate_spread_counted`] with the
/// same decisions of where each table is), and the coordinator's operators. Nothing is opened nor sent.
///
/// # Errors
///
/// What building the plan's operators fails with.
pub fn stages(plan: &PhysicalPlan, placement: &Placement, batch_rows: u32) -> Result<StagedPlan> {
    let mut planned = Planned {
        placement,
        batch_rows,
        stages: SpreadStages::default(),
        next_fragment: 0,
        next_exchange: 0,
    };
    let counted = instantiate_spread_counted(plan, &mut planned, batch_rows)?;
    Ok(planned.stages.plan(counted.operators))
}

impl std::fmt::Debug for SpreadRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpreadRun").field("statement", &self.statement).finish_non_exhaustive()
    }
}

/// Opens `plan` at this coordinator ([`run`]'s first half): its leaf fragments started on the nodes and cores of
/// their ranges, the rest of its operators made with `scans`, nothing driven yet.
///
/// # Errors
///
/// The error of the plan's operators or of the temporary store; the fragments started are then ended.
pub fn open(
    plan: &PhysicalPlan,
    scans: &mut dyn ScanFactory,
    env: &Rc<StatementEnv>,
    (control, temp): (&Control, Option<Arc<TempStore>>),
    placement: &Placement,
    sizes: (u64, u64),
) -> Result<SpreadRun> {
    let opening = Opening { control, temp, placement, sizes, counted: false };
    open_in(plan, scans, env, opening)
}

/// [`open`], as `opening` says.
fn open_in(
    plan: &PhysicalPlan,
    scans: &mut dyn ScanFactory,
    env: &Rc<StatementEnv>,
    opening: Opening<'_>,
) -> Result<SpreadRun> {
    let Opening { control, temp, placement, sizes: (seed, credit), counted } = opening;
    // The coordinator's node in the id: the nodes accept the end of the whole statement only from it.
    let statement = sql_exchange::statement_id(placement.me, seed);
    let mut inbox = Inbox::open().map_err(|e| SqlError::Internal(e.to_string()))?;
    inbox.listen(Endpoint::Coordinator { statement });
    let opener = Rc::new(Opener {
        placement: placement.clone(),
        statement: StatementSpec {
            now_micros: env.now_micros(),
            seed: env.seed(),
            zone: env.time_zone().map(str::to_owned),
            replica: placement.replica,
            analyze: counted,
        },
        client_batch_rows: env
            .client_batch_rows
            .map(|rows| u32::try_from(rows).unwrap_or(u32::MAX)),
        deadline_ms: deadline_ms(control),
        credit,
    });
    let hub = Rc::new(RefCell::new(Hub {
        me: placement.me,
        statement,
        inbox,
        coordination: Coordination::new(statement),
        receivers: BTreeMap::new(),
        senders: BTreeMap::new(),
        next_exchange: 0,
        keyed: BTreeMap::new(),
        next_fragment: 0,
        opener: Some(Rc::clone(&opener)),
        trees: Vec::new(),
        credit: u32::try_from(credit).unwrap_or(u32::MAX),
        failed: None,
        starved: false,
        peers: Watch::default(),
        lost: BTreeSet::new(),
        routes: placement.routes.clone(),
        starts: BTreeMap::new(),
        prefer: placement.prefer.clone(),
        ends: BTreeMap::new(),
        filters: BTreeMap::new(),
        keyed_bounds: Vec::new(),
        held: held::HeldCredits::default(),
        learners: placement.learners.clone(),
        led_here: Arc::clone(&placement.led_here),
        aliases: BTreeMap::new(),
    }));
    let mut spread = Spread {
        local: scans,
        placement,
        hub: Rc::clone(&hub),
        opener,
        batch_rows: u32::try_from(env.batch_rows).unwrap_or(u32::MAX),
        stages: counted.then(SpreadStages::default),
        last_leaves: None,
        last_tree: None,
    };
    let batch_rows = spread.batch_rows;
    let built = if counted {
        instantiate_spread_counted(plan, &mut spread, batch_rows)
            .map(|built| (built.root, Some(built.stats)))
    } else {
        instantiate_spread(plan, &mut spread, batch_rows).map(|root| (root, None))
    };
    let recorded = spread.stages.take();
    let opened = built.and_then(|(root, stats)| {
        // The statement's store opens here, in its engine thread, which may wait for the shard's executor.
        let disk: Option<Box<dyn Disk>> = match &temp {
            Some(t) => {
                Some(ShardSpillDisk::new(t.root().to_path_buf()).disk().map_err(|e| {
                    SqlError::Internal(format!("the temporary store: {}", e.message))
                })?)
            }
            None => None,
        };
        Ok((root, stats, disk))
    });
    let (root, stats, disk) = match opened {
        Ok(parts) => parts,
        Err(error) => {
            hub.borrow_mut().end(end_reason(Some(&error)));
            sql_exchange::forget(statement);
            return Err(error);
        }
    };
    Ok(SpreadRun {
        root,
        env: Rc::clone(env),
        hub,
        statement,
        stepper: Stepper::new(),
        spill: SqlSpill::new(temp),
        disk,
        ended: false,
        counting: stats.zip(recorded).map(|(stats, stages)| Counting { stats, stages }),
    })
}

/// How the fragments of a statement learn its end: done, or failed with `error`, with the text it was raised with.
fn end_reason(error: Option<&SqlError>) -> SqlEndReason {
    match error {
        None => SqlEndReason::Done,
        Some(error) => SqlEndReason::Error {
            code: teseladb_sqlexec::error::code_of(error)
                .unwrap_or(teseladb_sqlexec::error::INTERNAL_ERROR),
            message: teseladb_sqlexec::error::message_of(error),
        },
    }
}

impl SpreadRun {
    /// The schema of its result.
    #[must_use]
    pub fn schema(&self) -> teseladb_columns::datatypes::SchemaRef {
        self.root.op().schema()
    }

    /// Every batch it gives, to its end ([`SpreadRun::next_batch`] until `None`).
    fn all(&mut self, control: &Control, options: StepOptions) -> Result<Vec<Batch>> {
        let mut out = Vec::new();
        while let Some(batch) = self.next_batch(control, options)? {
            out.push(batch);
        }
        Ok(out)
    }

    /// Waits, at most [`ENDS_WAIT`] and while the statement lives, until every fragment and partition it opened told
    /// its end: their counters come in it.
    fn wait_for_ends(&mut self, control: &Control) {
        let until = Instant::now() + ENDS_WAIT;
        loop {
            // Every fragment and partition it still follows ended: those of an abandoned opening of a keyed cut are
            // followed no more and never send their end (FR-055).
            let ended = !matches!(self.hub.borrow().coordination.verdict(), Verdict::Running);
            if ended || Instant::now() >= until || control.check().is_err() {
                return;
            }
            self.hub.borrow_mut().wait();
        }
    }

    /// What `EXPLAIN ANALYZE` shows of it ([`counters_of`]); nothing when it did not count.
    fn counters(&self) -> AnalyzeCounters {
        let Some(counting) = &self.counting else { return AnalyzeCounters::default() };
        let hub = self.hub.borrow();
        let peak = u64::try_from(self.env.memory.peak()).unwrap_or(u64::MAX);
        // A keyed cut opened again counts under its stages as the opening that finished counted.
        let ends = ends_by_first_opening(&hub.ends, &hub.aliases);
        counters_of(&counting.stages, &counting.stats, &ends, peak)
    }

    /// Drives the plan in this engine thread until its root gives a batch (`Some`) or ends (`None`), parking on the
    /// statement's inbox while its receivers wait. Its operators spill to the node's temporary store through the
    /// shard's executor, which the thread waits for parked (FR-035).
    ///
    /// # Errors
    ///
    /// The error an operator or a fragment failed with; the statement's kill or deadline.
    pub fn next_batch(&mut self, control: &Control, options: StepOptions) -> Result<Option<Batch>> {
        loop {
            control.check()?;
            let mut budget = Budget::new(options.units());
            let operator = self.stepper.operator(&self.root);
            let start = Instant::now();
            let (spill, disk) = (&mut self.spill, &mut self.disk);
            let advanced =
                self.stepper.advance(&mut self.root, &self.env, &mut budget, &mut |request| {
                    if let IoRequest::SpillWrite { chunk, .. } = &request {
                        metrics::spilled(operator, chunk.len() as u64);
                    }
                    sql_spill::execute_in(&mut *spill, disk.as_deref_mut(), request)
                })?;
            let elapsed = start.elapsed();
            if self.counting.is_some() {
                // The step's time goes to the operator that took it, under `EXPLAIN ANALYZE` (FR-039).
                let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
                self.stepper.charge(&self.root, micros);
            }
            metrics::step(operator, elapsed, options.budget);
            let given = match advanced {
                Advance::Batch(batch) => Some(batch),
                Advance::Done => return Ok(None),
                Advance::Stepped(_) => None,
            };
            let starved = std::mem::replace(&mut self.hub.borrow_mut().starved, false);
            if starved {
                self.hub.borrow_mut().wait();
            } else {
                wait::yield_if_asked();
            }
            if let Some(batch) = given {
                return Ok(Some(batch));
            }
        }
    }

    /// Ends the statement: its fragments learn it ended well, or failed with `error`, and its spill files go.
    pub fn finish(mut self, error: Option<&SqlError>) {
        self.end(end_reason(error));
    }

    fn end(&mut self, reason: SqlEndReason) {
        if std::mem::replace(&mut self.ended, true) {
            return;
        }
        self.hub.borrow_mut().end(reason);
        sql_exchange::forget(self.statement);
        match self.disk.as_mut() {
            Some(disk) => sql_spill::clear(&mut self.spill, &mut **disk),
            None => drop(self.spill.clear()),
        }
    }
}

impl Drop for SpreadRun {
    fn drop(&mut self) {
        // A cursor that let it go before its end: killed, timed out or failed.
        self.end(SqlEndReason::Cancelled);
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_statement_that_ended_well_tells_its_fragments_done() {
        assert!(matches!(end_reason(None), SqlEndReason::Done));
    }

    #[test]
    fn a_failed_statement_tells_its_fragments_its_code_and_message() {
        let killed = teseladb_sqlexec::error::interrupted("killed by the client");
        match end_reason(Some(&killed)) {
            SqlEndReason::Error { code, message } => {
                assert_eq!(code, teseladb_sqlexec::error::INTERRUPTED);
                assert!(message.contains("killed by the client"), "{message}");
            }
            other => panic!("not an error: {other:?}"),
        }
    }

    #[test]
    fn a_failure_without_a_code_ends_the_fragments_with_internal_error() {
        let plain = SqlError::Plan("no such column".into());
        match end_reason(Some(&plain)) {
            SqlEndReason::Error { code, .. } => {
                assert_eq!(code, teseladb_sqlexec::error::INTERNAL_ERROR);
            }
            other => panic!("not an error: {other:?}"),
        }
    }
}
