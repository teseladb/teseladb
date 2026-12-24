//! The plans of an addition that ask for their rows without waiting for them. Translated from executor/execAsync.c and the
//! asynchronous part of executor/nodeAppend.c of the reference (see NOTICE).

use std::rc::Rc;
use std::time::Duration;

use teseladb_rel_core::remote::{Network, Remote, SharedRemote};
use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_nodes::{Bitmapset, Plan};

use super::PlanNode;
use crate::foreign::{AtHand, ScanThere};
use crate::state::{EState, Slot};

/// What a plan answers when it is asked for a row.
pub(super) enum Response {
    Row(Slot),
    End,
    /// It has asked for it, or it will when it can.
    Pending,
}

/// What a plan with a pending request gives when the wait is prepared.
pub(super) enum Waiting {
    /// It did not have to wait.
    Answer(Response),
    /// The connection to wait for; `None` when it is not its turn.
    For(Option<SharedRemote>),
}

/// How many additions there were in the session, to give each one its number.
#[derive(Default)]
struct Appends(usize);

impl PlanNode {
    fn far(&self) -> SqlResult<ScanThere> {
        let missing = || SqlError::internal("the plan does not give its rows asynchronously");
        self.kind.asynchronous().ok_or_else(missing)
    }

    /// A row if there is one here. When there is none, asks for more in the name of an addition, if it is given.
    fn produce(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        ask: Option<usize>,
    ) -> SqlResult<Response> {
        if let Some(row) = self.kind.next(s, es, Direction::Forward)? {
            return Ok(Response::Row(row));
        }
        let far = self.far()?;
        // One that knows nothing of this waited for its rows, and has no more.
        if far.borrow().at_hand() != AtHand::Nothing {
            return Ok(Response::End);
        }
        if let Some(append) = ask {
            far.borrow_mut().ask(s, append)?;
        }
        Ok(Response::Pending)
    }

    fn measured<T>(
        &mut self,
        s: &mut Session,
        es: &EState,
        act: impl FnOnce(&mut Self, &mut Session) -> SqlResult<T>,
        has_row: impl FnOnce(&T) -> bool,
    ) -> SqlResult<T> {
        if !std::mem::replace(&mut self.started, true) {
            self.clock = es.clock();
        }
        if let Some(stats) = &mut self.stats {
            stats.start(s);
        }
        let found = act(self, s);
        if let Some(stats) = &mut self.stats {
            stats.stop(s, u64::from(found.as_ref().is_ok_and(has_row)));
        }
        found
    }

    /// Asks for a row (`ExecAsyncRequest`).
    pub(super) fn request(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        append: usize,
    ) -> SqlResult<Response> {
        let is_row = |r: &Response| matches!(r, Response::Row(_));
        self.measured(s, es, |plan, s| plan.produce(s, es, Some(append)), is_row)
    }

    /// Says what it waits for (`ExecAsyncConfigureWait`). `others` says whether there is something else to do or to wait for.
    pub(super) fn configure_wait(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        append: usize,
        others: bool,
    ) -> SqlResult<Waiting> {
        let act = |plan: &mut PlanNode, s: &mut Session| loop {
            // Rows that came while another plan of the same connection was served.
            let far = plan.far()?;
            if far.borrow().at_hand() != AtHand::Nothing {
                match plan.produce(s, es, None)? {
                    Response::Pending => {}
                    answer => return Ok(Waiting::Answer(answer)),
                }
            }
            let connection = far.borrow_mut().wait_for(s, append, others)?;
            if connection.is_some() || far.borrow().at_hand() == AtHand::Nothing {
                return Ok(Waiting::For(connection));
            }
        };
        self.measured(s, es, act, |w| matches!(w, Waiting::Answer(Response::Row(_))))
    }

    /// Its connection has something to read (`ExecAsyncNotify`).
    pub(super) fn notify(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        append: usize,
    ) -> SqlResult<Response> {
        let act = |plan: &mut PlanNode, s: &mut Session| {
            plan.far()?.borrow_mut().arrived(s)?;
            plan.produce(s, es, Some(append))
        };
        self.measured(s, es, act, |r| matches!(r, Response::Row(_)))
    }
}

/// The asynchronous plans of an addition and what they were asked for.
pub(super) struct Asynchronous {
    /// Its number, by which the wrappers know whose the requests are.
    append: usize,
    /// Its asynchronous plans.
    plans: Bitmapset,
    /// Those with a request that has no answer.
    pending: Bitmapset,
    /// Those that answered and can be asked again.
    ready: Bitmapset,
    /// The rows that were not given yet.
    results: Vec<Slot>,
    /// How many plans have not ended.
    remain: usize,
    /// Whether the other plans have ended.
    pub others_done: bool,
    pub begun: bool,
}

type Plans = [Option<PlanNode>];

impl Asynchronous {
    /// Those of an addition; `None` when it has none.
    pub fn new(s: &mut Session, plans: Bitmapset) -> Option<Asynchronous> {
        if plans.is_empty() {
            return None;
        }
        let count = s.slot::<Appends>();
        count.0 += 1;
        Some(Asynchronous {
            append: count.0,
            plans,
            pending: Bitmapset::new(),
            ready: Bitmapset::new(),
            results: Vec::new(),
            remain: 0,
            others_done: false,
            begun: false,
        })
    }

    /// Those of some plans that are not asynchronous (`classify_matching_subplans`).
    pub fn without(&self, valid: &Bitmapset) -> Bitmapset {
        valid.difference(&self.plans)
    }

    /// Whether there is nothing more to do with these plans.
    pub fn is_over(&self) -> bool {
        self.remain == 0
    }

    /// Whether one of these plans can be served before the others.
    pub fn is_first(&self) -> bool {
        self.others_done || !self.ready.is_empty()
    }

    /// Asks all the plans that can have rows (`ExecAppendAsyncBegin`).
    pub fn begin(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        plans: &mut Plans,
        valid: &Bitmapset,
    ) -> SqlResult<()> {
        let ours = valid.intersect(&self.plans);
        self.others_done = valid.is_empty();
        self.remain = ours.len();
        ours.iter().try_for_each(|at| self.request(s, es, plans, at))
    }

    /// The next row of any of them (`ExecAppendAsyncGetNext`). `None` when the other plans have to go on.
    pub fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        plans: &mut Plans,
    ) -> SqlResult<Option<Option<Slot>>> {
        if let Some(row) = self.take(s, es, plans)? {
            return Ok(Some(Some(row)));
        }
        while self.remain > 0 {
            s.check()?;
            self.wait(s, es, plans)?;
            if let Some(row) = self.take(s, es, plans)? {
                return Ok(Some(Some(row)));
            }
            if !self.others_done {
                break;
            }
        }
        Ok(self.others_done.then_some(None))
    }

    /// A row that is here, after asking again the plans that can be asked (`ExecAppendAsyncRequest`).
    fn take(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        plans: &mut Plans,
    ) -> SqlResult<Option<Slot>> {
        if self.results.is_empty() {
            for at in std::mem::take(&mut self.ready).iter() {
                self.request(s, es, plans, at)?;
            }
        }
        Ok(self.results.pop())
    }

    /// Waits until a plan has something, or only looks when the other plans have not ended (`ExecAppendAsyncEventWait`).
    pub fn wait(&mut self, s: &mut Session, es: &Rc<EState>, plans: &mut Plans) -> SqlResult<()> {
        let mut waiting: Vec<(usize, SharedRemote)> = Vec::new();
        for at in self.pending.clone().iter() {
            let others = !self.ready.is_empty() || !waiting.is_empty();
            match one(plans, at)?.configure_wait(s, es, self.append, others)? {
                Waiting::Answer(answer) => self.respond(at, answer),
                Waiting::For(Some(connection)) => waiting.push((at, connection)),
                Waiting::For(None) => {}
            }
        }
        let mut limit = (!self.others_done).then_some(Duration::ZERO);
        while !waiting.is_empty()
            && let Some(first) = first_of(s, &waiting, limit)?
        {
            let (at, _) = waiting.remove(first);
            let answer = one(plans, at)?.notify(s, es, self.append)?;
            self.respond(at, answer);
            // The others are served too if they have something.
            limit = Some(Duration::ZERO);
        }
        Ok(())
    }

    fn request(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        plans: &mut Plans,
        at: usize,
    ) -> SqlResult<()> {
        let answer = one(plans, at)?.request(s, es, self.append)?;
        self.respond(at, answer);
        Ok(())
    }

    /// Takes the answer of a plan (`ExecAsyncAppendResponse`).
    fn respond(&mut self, at: usize, answer: Response) {
        self.pending.remove(at);
        match answer {
            Response::Pending => {
                self.pending.insert(at);
            }
            Response::End => self.remain -= 1,
            Response::Row(row) => {
                self.results.push(row);
                self.ready.insert(at);
            }
        }
    }

    /// Ends the pending requests, before the plans start again (`ExecAppendAsyncReset`).
    pub fn reset(&mut self, s: &mut Session, es: &Rc<EState>, plans: &mut Plans) -> SqlResult<()> {
        self.others_done = true;
        loop {
            // A wrapper can leave out a wait when there is something else to do.
            self.results.clear();
            self.ready = Bitmapset::new();
            if self.pending.is_empty() {
                break;
            }
            s.check()?;
            self.wait(s, es, plans)?;
        }
        (self.remain, self.others_done, self.begun) = (0, false, false);
        Ok(())
    }
}

fn one(plans: &mut Plans, at: usize) -> SqlResult<&mut PlanNode> {
    let missing = || SqlError::internal("an asynchronous plan was left out");
    plans.get_mut(at).and_then(Option::as_mut).ok_or_else(missing)
}

/// The place of the first connection with something to read, as far as the limit lets it wait.
fn first_of(
    s: &mut Session,
    waiting: &[(usize, SharedRemote)],
    limit: Option<Duration>,
) -> SqlResult<Option<usize>> {
    let mut open = Vec::with_capacity(waiting.len());
    for (at, (_, connection)) in waiting.iter().enumerate() {
        let connection = connection.borrow_mut();
        if connection.is_none() {
            // It was closed: its plan says how.
            return Ok(Some(at));
        }
        open.push(connection);
    }
    let network = Network::of(s)?;
    let mut of: Vec<&mut dyn Remote> = Vec::with_capacity(open.len());
    for connection in &mut open {
        if let Some(connection) = connection.as_mut() {
            of.push(&mut **connection);
        }
    }
    network.wait(s, &mut of, limit)
}

/// Whether a plan asks for its rows without waiting. In the second look at a row they all wait.
pub(super) fn is_asynchronous(es: &EState, plan: &Plan) -> bool {
    plan.async_capable && es.recheck.borrow().is_none()
}
