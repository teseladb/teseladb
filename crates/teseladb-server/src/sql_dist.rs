//! A statement whose tables are spread over ranges on several cores and nodes (025 FR-039, FR-044, FR-046): the
//! coordinator's half (`lanes/B4`'s `Runner::ranges` and `Runner::run_plan` seam).
//!
//! [`placement`] reads, in the command's backend, where each table of the statement is: the ranges of its documents
//! (each partition of a collection spread over cores, cut by the ranges of the routing table) with the node that
//! leads each. [`run`] makes the plan's operators at the coordinator, except each scan of a table with ranges, which
//! becomes the receiver of an exchange that gathers the leaf fragments of its ranges: each fragment reads its range on
//! its node and core at the statement's mark, applies the scan's filter there when a fragment can carry it (the plan
//! applies it again), and sends the columns the plan reads. The fragments' attempts are followed by
//! [`Coordination`]; the operators are driven here, in the statement's engine thread, which parks on the statement's
//! inbox while every receiver waits for rows.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use teseladb_io::engine::wait;
use teseladb_io::peer::{SqlBatchBody, SqlDestination, SqlEndReason, SqlFragment, SqlFrame};
use teseladb_keys::Hlc;
use teseladb_meta::catalog::Namespace;
use teseladb_raftlog::Disk;
use teseladb_sql::catalog::TableName;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::{Advance, Node, Stepper};
use teseladb_sqlexec::exchange::{CreditFrame, ExchangeReceiver};
use teseladb_sqlexec::fragment::StatementSpec;
use teseladb_sqlexec::fragment_plan::scan_fragment;
use teseladb_sqlexec::leaf::{LeafCut, LeafFactory, instantiate_spread};
use teseladb_sqlexec::operator::{Batch, Inputs, IoRequest, Operator, StatementEnv, Step};
use teseladb_sqlexec::physical_planner::{OperatorSpec, PhysicalPlan, ScanFactory, ScanSpec};
use teseladb_sqlexec::stage::RangeInfo;
use teseladb_sqlplan::common::{Result, SqlError, TableReference};
use teseladb_types::{Bytes, NodeId};
use teseladb_wire::commands::Backend;
use teseladb_wire::commands::sql::SqlJob;

use crate::backend::ServerBackend;
use crate::spill::{ShardSpillDisk, SpillDisk, TempStore};
use crate::sql::driver::{Control, StepOptions};
use crate::sql::metrics;
use crate::sql::spill::{self as sql_spill, SqlSpill};
use crate::sql_exchange::{self, Endpoint, Inbox, batch_from_wire, credit_to_wire};
use crate::sql_fragments::{Coordination, Verdict};

/// How long the coordinator parks at most while its receivers wait: it looks at the statement's kill and deadline
/// again after it.
const WAIT: Duration = Duration::from_millis(100);

/// A range of a table: its number, the node that leads it and its keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangePlace {
    /// The range's group.
    pub id: u64,
    /// The node that leads it, as the routing table knows it.
    pub node: NodeId,
    /// The first key of the table in it.
    pub start: Vec<u8>,
    /// The key after the table's last in it.
    pub end: Vec<u8>,
}

/// A table of a statement and where it is.
#[derive(Debug, Clone)]
struct TablePlace {
    collection: String,
    schema_version: i64,
    ranges: Vec<RangePlace>,
}

/// Where the tables of a statement are, who runs it and at which mark its fragments read.
#[derive(Debug, Clone, Default)]
pub struct Placement {
    me: NodeId,
    tables: BTreeMap<TableName, TablePlace>,
    database: String,
    user: Option<(String, String)>,
    mark: Hlc,
}

impl Placement {
    /// The ranges of `table`, as the statement names it, as the physical planner takes them.
    pub fn ranges(&self, table: &TableReference) -> Vec<RangeInfo> {
        let Some(place) = table_of(table, &self.database).and_then(|name| self.tables.get(&name))
        else {
            return Vec::new();
        };
        place
            .ranges
            .iter()
            .map(|range| RangeInfo { id: range.id, node: node_u32(range.node), rows: 0 })
            .collect()
    }

    /// Whether `plan` reads a table with ranges.
    pub fn spreads(&self, plan: &PhysicalPlan) -> bool {
        matches!(&plan.op, OperatorSpec::Scan(scan) if !scan.ranges.is_empty())
            || plan.inputs.iter().any(|input| self.spreads(input))
    }
}

fn node_u32(node: NodeId) -> u32 {
    u32::try_from(node.0).unwrap_or(u32::MAX)
}

fn table_of(reference: &TableReference, database: &str) -> Option<TableName> {
    let parts: Vec<&str> = match reference.schema() {
        Some(schema) => vec![schema, reference.table()],
        None => vec![reference.table()],
    };
    TableName::resolve(&parts, database)
}

/// The ranges of the keys `[start, end)` as `backend`'s routing table cuts them.
fn ranges_of(backend: &ServerBackend, me: NodeId, start: &[u8], end: &[u8]) -> Vec<RangePlace> {
    let mut out = Vec::new();
    let mut from = start.to_vec();
    while from.as_slice() < end {
        let Some(entry) = backend.routes().lookup(&from) else { break };
        let stop = if entry.end.is_empty() || entry.end.as_slice() > end {
            end.to_vec()
        } else {
            entry.end.clone()
        };
        let node = entry.leader_hint.or_else(|| entry.voters.first().copied()).unwrap_or(me);
        out.push(RangePlace { id: entry.group.0, node, start: from.clone(), end: stop.clone() });
        if stop.as_slice() <= from.as_slice() {
            break;
        }
        from = stop;
    }
    out
}

/// Where the tables of `job` are, read with `backend` (the command's), with the mark its reads are at.
pub fn placement(backend: &mut ServerBackend, job: &SqlJob) -> Placement {
    let me = backend.node_id();
    let mut tables = BTreeMap::new();
    for table in &job.tables {
        let ns = Namespace { db: table.name.database.clone(), coll: table.name.collection.clone() };
        let Ok(Some(entry)) = backend.collection(&ns) else { continue };
        let (start, end) = teseladb_wire::commands::query::documents_of(&entry);
        let spans = teseladb_wire::commands::partition_spans(backend, &start, &end)
            .unwrap_or_else(|| vec![(start, end)]);
        let ranges =
            spans.iter().flat_map(|(start, end)| ranges_of(backend, me, start, end)).collect();
        let schema_version =
            table.schema.as_ref().map_or(0, |kept| i64::try_from(kept.version).unwrap_or(i64::MAX));
        let collection = table.name.namespace();
        tables.insert(table.name.clone(), TablePlace { collection, schema_version, ranges });
    }
    Placement {
        me,
        tables,
        database: job.database.clone(),
        user: job.user.as_ref().map(|user| (user.user.clone(), user.db.clone())),
        mark: statement_mark(backend),
    }
}

/// The one mark every fragment of a statement reads its range at (FR-023, T075): the command's when its read concern
/// gives one (`afterClusterTime`, `atClusterTime`, `snapshot`), else the node's clock now, which has seen the cluster
/// time the client sent and every commit of this node, as an aggregation over several ranges would read.
fn statement_mark(backend: &ServerBackend) -> Hlc {
    backend.read_mark().map_or_else(|| backend.cluster_mark(), |mark| mark.at)
}

/// What the coordinator of a statement keeps of its fragments.
struct Hub {
    me: NodeId,
    statement: u128,
    inbox: Inbox,
    coordination: Coordination,
    receivers: BTreeMap<u32, ExchangeReceiver>,
    /// The node of each fragment's attempt, to send its credit to.
    senders: BTreeMap<u32, NodeId>,
    failed: Option<SqlError>,
    starved: bool,
}

impl Hub {
    fn send(&self, to: NodeId, frame: SqlFrame) {
        sql_exchange::send(self.me, to, frame);
    }

    fn fail(&mut self, error: SqlError) {
        if self.failed.is_none() {
            self.failed = Some(error);
        }
    }

    /// The credits receiver `exchange` gives back, to their senders.
    fn credits(&mut self, exchange: u32) {
        let Some(receiver) = self.receivers.get_mut(&exchange) else { return };
        for credit in receiver.credits() {
            if let Some(&node) = self.senders.get(&credit.sender) {
                sql_exchange::send(self.me, node, credit_to_wire(self.statement, 0, credit));
            }
        }
    }

    /// Sends what the coordination of the fragments asks for; a new attempt gets the whole credit of its receiver.
    fn carry(&mut self, out: Vec<(NodeId, SqlFrame)>) {
        for (to, frame) in out {
            if let SqlFrame::Fragment(fragment) = &frame {
                self.senders.insert(fragment.fragment, to);
                let next = self
                    .receivers
                    .get_mut(&fragment.exchange)
                    .map(|receiver| receiver.next_attempt(fragment.fragment));
                self.send(to, frame);
                if let Some(credit) = next {
                    self.send(to, credit_to_wire(self.statement, 0, credit));
                }
                continue;
            }
            self.send(to, frame);
        }
    }

    fn take(&mut self, from: NodeId, frame: SqlFrame) {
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
        let out = self.coordination.on_frame(from, &frame, &|_| None);
        self.carry(out);
        if let Verdict::Failed(error) = self.coordination.verdict() {
            self.fail(SqlError::External(Box::new(error)));
        }
    }

    /// Takes every frame that came.
    fn pump(&mut self) {
        while let Some((from, frame)) = self.inbox.try_recv() {
            self.take(from, frame);
        }
    }

    /// Parks until a frame comes or `WAIT` passes.
    fn wait(&mut self) {
        if let Some((from, frame)) = self.inbox.recv_until(Instant::now() + WAIT) {
            self.take(from, frame);
        }
        self.pump();
    }

    /// Ends every fragment still running.
    fn end(&mut self, reason: SqlEndReason) {
        let out = self.coordination.kill(reason);
        for (to, frame) in out {
            self.send(to, frame);
        }
    }
}

/// The rows the coordinators of this node took from their fragments since it started.
static ROWS_GATHERED: AtomicU64 = AtomicU64::new(0);

/// The rows the statements this node coordinated took from their fragments since it started: what crossed their
/// exchanges into the coordinator.
pub fn rows_gathered() -> u64 {
    ROWS_GATHERED.load(Ordering::Relaxed)
}

/// The receiver of the exchange that gathers the fragments of one leaf.
struct Gathered {
    hub: Rc<RefCell<Hub>>,
    exchange: u32,
    schema: teseladb_columns::datatypes::SchemaRef,
}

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
        let Some(receiver) = hub.receivers.get_mut(&self.exchange) else {
            return Step::Failed(SqlError::Internal(format!(
                "no receiver of exchange {}",
                self.exchange
            )));
        };
        if let Some(batch) = receiver.take_batch() {
            budget.charge_units(1);
            ROWS_GATHERED.fetch_add(batch.num_rows() as u64, Ordering::Relaxed);
            hub.credits(self.exchange);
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

/// The scans of a spread statement: a table with ranges is read by its fragments, any other by `local`.
struct Spread<'a> {
    local: &'a mut dyn ScanFactory,
    placement: &'a Placement,
    hub: Rc<RefCell<Hub>>,
    statement: StatementSpec,
    deadline_ms: u64,
    credit: u64,
    batch_rows: u32,
    next_fragment: u32,
}

impl Spread<'_> {
    fn place_of(&self, table: &TableReference) -> Option<&TablePlace> {
        table_of(table, &self.placement.database)
            .and_then(|name| self.placement.tables.get(&name))
            .filter(|place| !place.ranges.is_empty())
    }

    fn fragments(&mut self, spec: &ScanSpec) -> Result<Option<Box<dyn Operator>>> {
        let Some(place) = self.place_of(&spec.table).cloned() else { return Ok(None) };
        let fragment =
            match scan_fragment(spec, &place.collection, place.schema_version, self.batch_rows) {
                Ok(fragment) => fragment,
                // A column whose type cannot travel: the table is read here.
                Err(_) => return Ok(None),
            };
        self.open(&place, fragment, Rc::clone(&spec.schema)).map(Some)
    }

    /// Opens a fragment of `fragment` on each range of `place`, and the receiver at the coordinator of what they send,
    /// batches of `schema`.
    fn open(
        &mut self,
        place: &TablePlace,
        mut fragment: teseladb_sqlexec::fragment::FragmentSpec,
        schema: teseladb_columns::datatypes::SchemaRef,
    ) -> Result<Box<dyn Operator>> {
        fragment.statement = self.statement.clone();
        let mut hub = self.hub.borrow_mut();
        let exchange = u32::try_from(hub.receivers.len()).unwrap_or(u32::MAX);
        let senders = u32::try_from(place.ranges.len()).unwrap_or(u32::MAX);
        // The fragments are numbered across the statement's exchanges: this exchange's are the next `senders`.
        let receiver =
            ExchangeReceiver::try_new(exchange, senders, self.credit, Rc::clone(&schema))?
                .with_first_sender(self.next_fragment);
        let credit = u32::try_from(receiver.initial_credit()).unwrap_or(u32::MAX);
        hub.receivers.insert(exchange, receiver);
        let statement = hub.statement;
        hub.inbox.listen(Endpoint::Receiver { statement, exchange, partition: 0 });
        let core = u16::try_from(wait::this_shard().unwrap_or(0)).unwrap_or(0);
        let (user, auth_db) = self.placement.user.clone().unwrap_or_default();
        for range in &place.ranges {
            let id = self.next_fragment;
            self.next_fragment += 1;
            fragment.scan.start.clone_from(&range.start);
            fragment.scan.end.clone_from(&range.end);
            let frame = SqlFragment {
                statement: hub.statement,
                fragment: id,
                attempt: 1,
                mark: self.placement.mark,
                deadline_ms: self.deadline_ms,
                user: user.clone(),
                auth_db: auth_db.clone(),
                tenant: 0,
                spec: Bytes::from_vec(fragment.encode()?),
                pieces: Vec::new(),
                exchange,
                outputs: vec![SqlDestination { node: hub.me, core }],
            };
            let (node, wire) = hub.coordination.open(range.node, frame);
            hub.senders.insert(id, node);
            hub.send(node, wire);
            let grant = CreditFrame { exchange, sender: id, attempt: 1, bytes: credit };
            hub.send(node, credit_to_wire(hub.statement, 0, grant));
        }
        drop(hub);
        Ok(Box::new(Gathered { hub: Rc::clone(&self.hub), exchange, schema }))
    }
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
        self.open(&place, cut.spec.clone(), Rc::clone(&cut.schema))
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

/// The wall-clock milliseconds of `control`'s deadline, as fragments look at it; none: never.
fn deadline_ms(control: &Control) -> u64 {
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
    let mut out = Vec::new();
    let answer = loop {
        match run.next_batch(control, options) {
            Ok(Some(batch)) => out.push(batch),
            Ok(None) => break Ok(out),
            Err(e) => break Err(e),
        }
    };
    run.finish(answer.as_ref().err());
    answer
}

/// A plan spread over ranges, running at its coordinator: its operators, the exchanges that gather its fragments and
/// the statement's spill store, driven a batch at a time in the statement's engine thread. A cursor keeps it between
/// two of its asks (FR-025, FR-038): the fragments wait meanwhile for the credit its receivers give as they read.
/// Dropped before its end, it ends its fragments as cancelled and removes its spill files.
pub struct SpreadRun {
    root: Node,
    env: Rc<StatementEnv>,
    hub: Rc<RefCell<Hub>>,
    statement: u128,
    stepper: Stepper,
    spill: SqlSpill,
    disk: Option<Box<dyn Disk>>,
    ended: bool,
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
    (seed, credit): (u64, u64),
) -> Result<SpreadRun> {
    let statement = (u128::from(placement.me.0) << 64) | u128::from(seed);
    let mut inbox = Inbox::open().map_err(|e| SqlError::Internal(e.to_string()))?;
    inbox.listen(Endpoint::Coordinator { statement });
    let hub = Rc::new(RefCell::new(Hub {
        me: placement.me,
        statement,
        inbox,
        coordination: Coordination::new(statement),
        receivers: BTreeMap::new(),
        senders: BTreeMap::new(),
        failed: None,
        starved: false,
    }));
    let mut spread = Spread {
        local: scans,
        placement,
        hub: Rc::clone(&hub),
        statement: StatementSpec {
            now_micros: env.now_micros(),
            seed: env.seed(),
            zone: env.time_zone().map(str::to_owned),
        },
        deadline_ms: deadline_ms(control),
        credit,
        batch_rows: u32::try_from(env.batch_rows).unwrap_or(u32::MAX),
        next_fragment: 0,
    };
    let batch_rows = spread.batch_rows;
    let opened = instantiate_spread(plan, &mut spread, batch_rows).and_then(|root| {
        // The statement's store opens here, in its engine thread, which may wait for the shard's executor.
        let disk: Option<Box<dyn Disk>> = match &temp {
            Some(t) => {
                Some(ShardSpillDisk::new(t.root().to_path_buf()).disk().map_err(|e| {
                    SqlError::Internal(format!("the temporary store: {}", e.message))
                })?)
            }
            None => None,
        };
        Ok((root, disk))
    });
    let (root, disk) = match opened {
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
    })
}

/// How the fragments of a statement learn its end: done, or failed with `error`.
fn end_reason(error: Option<&SqlError>) -> SqlEndReason {
    match error {
        None => SqlEndReason::Done,
        Some(error) => SqlEndReason::Error {
            code: teseladb_sqlexec::error::code_of(error)
                .unwrap_or(teseladb_sqlexec::error::INTERNAL_ERROR),
            message: error.to_string(),
        },
    }
}

impl SpreadRun {
    /// The schema of its result.
    #[must_use]
    pub fn schema(&self) -> teseladb_columns::datatypes::SchemaRef {
        self.root.op().schema()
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
            metrics::step(operator, start.elapsed(), options.budget);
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
