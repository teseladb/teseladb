//! A part of a plan that other sessions run too, of this node or of others (FR-010). Translated from
//! executor/execParallel.c, executor/tqueue.c and access/transam/parallel.c of the reference (see NOTICE).

mod mesh;
mod near;
mod part;
mod wire;
mod worker;

use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

use teseladb_rel_core::bytes::ByteReader;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::session::SystemUser;
use teseladb_rel_core::usage::Usage;
use teseladb_rel_core::{Row, Session, SqlError, SqlResult, record, states};
use teseladb_rel_nodes::exchange::{Arrival, Carrier, Team};
use teseladb_rel_nodes::instrument::{Facts, NodeReport, Report};
use teseladb_rel_nodes::pipeline::Launches;
use teseladb_rel_nodes::{Bitmapset, CmdType, Node, PlannedStmt, to_text};

use crate::rows::decode;
use crate::state::{EState, Slot};

pub use mesh::SharedPort;
pub(crate) use mesh::{Mesh, head, rows_frame};
pub(crate) use part::{Flow, Part, Share};
pub(crate) use wire::END;
use wire::{ERROR, End, Fragment, NOTICE, ROWS, Wire, learn_records, whole};
pub use worker::{notice_frame, run_fragment};

/// The frames of a worker that were not read yet.
#[derive(Default)]
struct Stream {
    /// Each one with where its first row is.
    frames: VecDeque<(Vec<u8>, usize)>,
    /// Where the next row starts in the first one.
    at: usize,
    ended: bool,
}

/// What the workers of a `Gather` have to know.
pub(crate) struct Order<'a> {
    pub workers: i32,
    pub init_param: &'a Bitmapset,
    pub bound: Option<u64>,
    /// Whether one worker runs the whole part of the plan and nobody else does.
    pub single_copy: bool,
}

/// The workers of a `Gather`, seen from the session of the statement.
#[derive(Default)]
pub(crate) struct Workers {
    /// The statement they run, when there may be any.
    stmt: Option<String>,
    team: Option<Box<dyn Team>>,
    streams: Vec<Stream>,
    /// The one that is being read.
    next: usize,
    pub launched: u64,
    /// What each worker did of each node.
    reports: BTreeMap<i32, Vec<NodeReport>>,
}

/// The statement of the workers: a part of the plan with the subplans they may run (`ExecSerializePlan`).
fn statement(es: &EState, tree: &Node) -> String {
    let stmt = &es.stmt;
    let subplan = |plan: &Node| {
        if plan.plan().is_some_and(|p| p.parallel_safe) { plan.clone() } else { Node::Null }
    };
    to_text(&PlannedStmt {
        command_type: CmdType::CmdSelect,
        query_id: stmt.query_id,
        plan_id: stmt.plan_id,
        can_set_tag: true,
        plan_tree: Some(tree.clone()),
        part_prune_infos: stmt.part_prune_infos.clone(),
        rtable: stmt.rtable.clone(),
        unprunable_relids: stmt.unprunable_relids.clone(),
        perm_infos: stmt.perm_infos.clone(),
        result_relation_relids: stmt.result_relation_relids.clone(),
        subplans: stmt.subplans.iter().map(subplan).collect(),
        row_mark_relids: stmt.row_mark_relids.clone(),
        param_exec_types: stmt.param_exec_types.clone(),
        ..PlannedStmt::default()
    })
}

fn lost() -> SqlError {
    SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, "lost connection to parallel worker")
}

/// Says that a message is of a worker (`ProcessParallelMessage`).
fn of_worker(s: &Session, mut message: SqlError) -> SqlError {
    if s.guc.get("debug_parallel_query") != Some("regress") {
        message.fields.context.push("parallel worker".to_owned());
    }
    message.severity = message.severity.min(Severity::Error);
    message
}

impl Workers {
    /// The workers of a part of the plan.
    pub fn new(s: &mut Session, es: &EState, tree: &Node) -> Workers {
        let any = es.stmt.parallel_mode_needed && s.slot::<Carrier>().0.is_some();
        Workers { stmt: any.then(|| statement(es, tree)), ..Workers::default() }
    }

    /// Starts them. Gives whether this session runs the part of the plan too, whose part of the rows it leaves in `flow`.
    pub fn launch(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        flow: &Flow,
        order: &Order<'_>,
    ) -> SqlResult<bool> {
        self.stop(s)?;
        (self.streams, self.next, self.launched) = (Vec::new(), 0, 0);
        flow.change(Part::WHOLE, Vec::new());
        let wanted = usize::try_from(order.workers).unwrap_or(0);
        if wanted == 0 || !es.parallel.get() || flow.alone.get() {
            return Ok(true);
        }
        // Those that could not be had count as wanted too.
        let before = es.launches.get();
        es.launches.set(Launches { wanted: before.wanted + wanted as u64, ..before });
        let (Some(stmt), Some(launch)) = (&self.stmt, s.slot::<Carrier>().0) else {
            return Ok(true);
        };
        // They may read other parameters, and those run other subplans.
        let mut given = (Vec::new(), Row::default());
        for id in order.init_param.iter() {
            given.0.push(id as i32);
            given.1.0.push(es.param(s, id as i32)?);
        }
        let Some(shared) = s.txn().share(s)? else { return Ok(true) };
        // The workers that send rows to each other do not see this session.
        let leads = !order.single_copy
            && !flow.apart.get()
            && s.guc.on("parallel_leader_participation", true);
        let nodes = near::nodes(s, flow, wanted, leads)?;
        let Some(mut team) = launch(s, &nodes)? else { return Ok(true) };
        let count = team.size().min(wanted);
        if count == 0 {
            return Ok(true);
        }
        let first = u32::from(leads);
        let of = if order.single_copy { 1 } else { count as u32 + first };
        let divisions =
            if of > 1 { near::divide(s, flow, &*team, count, leads)? } else { Vec::new() };
        flow.change(Part { at: 0, of }, divisions.clone());
        let (param_types, params) = es.params.iter().cloned().unzip();
        let system_user = s.slot::<SystemUser>().0.clone();
        let settings = s.guc.iter().map(|(name, value)| (name.to_owned(), value.to_owned()));
        let mut fragment = Fragment {
            stmt: stmt.clone(),
            param_types,
            params: Row(params),
            given,
            shared,
            users: (s.user, s.session_user),
            system_user,
            settings: settings.collect(),
            bound: order.bound,
            measure: es.measure,
            part: (0, of),
            divisions,
            records: (0, record::known_after(s, 0).iter().map(|desc| (**desc).clone()).collect()),
        };
        let mut work = Vec::with_capacity(count);
        for at in 0..count as u32 {
            fragment.part.0 = if order.single_copy { 0 } else { at + first };
            fragment.records.0 = record::reserve_numbers(s);
            let mut bytes = Vec::new();
            fragment.put(&mut bytes);
            work.push(bytes);
        }
        team.start(s, work)?;
        self.team = Some(team);
        self.streams.resize_with(count, Stream::default);
        self.launched = count as u64;
        // The subplans of its parameters may have had others meanwhile.
        let before = es.launches.get();
        es.launches.set(Launches { launched: before.launched + self.launched, ..before });
        Ok(leads)
    }

    pub fn count(&self) -> usize {
        self.streams.len()
    }

    /// Whether every worker ended and its rows were read.
    fn is_done(&self) -> bool {
        self.streams.iter().all(|stream| stream.ended && stream.frames.is_empty())
    }

    /// Takes something that came. `false` when there was nothing.
    fn receive(&mut self, s: &mut Session, wait: bool) -> SqlResult<bool> {
        let Some(team) = &mut self.team else { return Ok(false) };
        let (from, frame) = match team.receive(s, wait)? {
            Arrival::Nothing => return Ok(false),
            Arrival::Gone(from) => {
                let ended = self.streams.get(from).is_some_and(|stream| stream.ended);
                return if ended { Ok(true) } else { Err(lost()) };
            }
            Arrival::Frame(from, frame) => (from, frame),
        };
        let stream = self.streams.get_mut(from).ok_or_else(lost)?;
        match frame.split_first() {
            Some((&ROWS, rest)) => {
                let mut r = ByteReader::new(rest);
                learn_records(s, &mut r)?;
                let first = 1 + r.position();
                stream.frames.push_back((frame, first));
            }
            Some((&END, rest)) => {
                stream.ended = true;
                let (nodes, usage) = whole::<End>(rest)?;
                let all = s.slot::<Usage>();
                *all = all.plus(usage);
                for (id, report) in nodes {
                    let of_node = self.reports.entry(id).or_default();
                    of_node.resize_with(of_node.len().max(from + 1), NodeReport::default);
                    add(&mut of_node[from], report);
                }
            }
            Some((&ERROR, rest)) => {
                let error = whole(rest)?;
                return Err(of_worker(s, error));
            }
            Some((&NOTICE, rest)) => {
                let notice = whole(rest)?;
                s.notice(of_worker(s, notice));
            }
            _ => return Err(lost()),
        }
        Ok(true)
    }

    /// The next row of a worker, of those that came.
    fn row(&mut self, s: &mut Session, from: usize) -> SqlResult<Option<Slot>> {
        let stream = &mut self.streams[from];
        let Some((frame, first)) = stream.frames.front() else { return Ok(None) };
        stream.at = stream.at.max(*first);
        let mut r = ByteReader::new(&frame[stream.at..]);
        let row = decode(&mut r)?;
        stream.at += r.position();
        let size = frame.len();
        if stream.at >= size {
            stream.frames.pop_front();
            stream.at = 0;
            if let Some(team) = &mut self.team {
                team.grant(s, from, size as u64)?;
            }
        }
        Ok(Some(row))
    }

    /// The next row of any worker (`gather_readnext`). `None` when they all ended or, without `wait`, when there is none
    /// now.
    pub fn next(&mut self, s: &mut Session, wait: bool) -> SqlResult<Option<Slot>> {
        loop {
            for i in 0..self.count() {
                // It goes on with the same one while it has rows.
                let from = (self.next + i) % self.count();
                if let Some(row) = self.row(s, from)? {
                    self.next = from;
                    return Ok(Some(row));
                }
            }
            if self.is_done() || !self.receive(s, wait)? {
                return Ok(None);
            }
        }
    }

    /// The next row of a worker, waiting for it. What comes from the others meanwhile is kept: it is never more than their
    /// windows.
    pub fn next_of(&mut self, s: &mut Session, from: usize) -> SqlResult<Option<Slot>> {
        loop {
            if let Some(row) = self.row(s, from)? {
                return Ok(Some(row));
            }
            if self.streams[from].ended || !self.receive(s, true)? {
                return Ok(None);
            }
        }
    }

    /// Ends the workers when no more rows are wanted, and waits for what they say of what they did
    /// (`ExecParallelFinish`).
    pub fn stop(&mut self, s: &mut Session) -> SqlResult<()> {
        let Some(team) = &mut self.team else { return Ok(()) };
        if self.streams.iter().any(|stream| !stream.ended) {
            team.stop(s)?;
        }
        loop {
            self.streams.iter_mut().for_each(|stream| stream.frames.clear());
            if self.is_done() {
                break;
            }
            self.receive(s, true)?;
        }
        self.team = None;
        Ok(())
    }

    /// Cancels the workers, after an error.
    pub fn cancel(&mut self) {
        self.team = None;
    }

    /// Adds what the workers did to what the nodes of this session did.
    pub fn add_to(&self, report: &mut Report) {
        for (id, workers) in &self.reports {
            let node = report.nodes.entry(*id).or_default();
            workers.iter().for_each(|worker| add(node, worker.clone()));
            node.workers.clone_from(workers);
        }
    }
}

/// Adds the counts of a node in another session, or in another turn of the same worker (`InstrAggNode`).
pub(crate) fn add(all: &mut NodeReport, one: NodeReport) {
    all.loops += one.loops;
    all.rows += one.rows;
    all.startup += one.startup;
    all.total += one.total;
    all.usage = all.usage.plus(one.usage);
    let Facts { filtered, second, searches, kept, detail } = one.facts;
    all.facts.filtered[0] += filtered[0];
    all.facts.filtered[1] += filtered[1];
    all.facts.second += second;
    all.facts.searches += searches;
    if all.loops == one.loops {
        // This one had not run it.
        (all.facts.kept, all.facts.detail) = (all.facts.kept.take().or(kept), detail);
    }
}
