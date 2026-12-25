//! The sessions that work for the statements of others (035 FR-010): the boxes of the node, where any of its shards leaves
//! something for a session, and what goes to those of other nodes.
//!
//! The boxes are behind one lock, which is taken for an instant. What a shard has for another node goes in a lane of its own, one
//! piece after another, so that it comes in order and once whatever is lost on the way.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use teseladb_io::engine::wait::{self, Waiter};
use teseladb_rel_core::{SqlResult, states};
use teseladb_rel_nodes::exchange::Carrier;
use teseladb_rel_session::channel::Stop;
use teseladb_rel_session::crew::{self, Address, Exchange, Landing, Lane, News, Terms};
use teseladb_rel_session::node::{Answer, Ask, Kind, Reach};
use teseladb_types::NodeId;

use super::conn::Conn;
use super::peers::{Asked, ask_one, ask_until, may_be_there, others};
use super::ranges::PAUSE;
use super::side::Side;
use super::{RelNode, now, outside, side};

/// How often a session that waits for its box looks whether it has to stop.
const LOOK: Duration = Duration::from_millis(500);
/// What the numbers of the boxes of a start leave for those of the start before, which come from the milliseconds of the clock.
const STARTS: u32 = 20;

/// Whose a box is.
enum Of {
    /// Of a session that hired others, whose boxes are these.
    Leader(Vec<Address>),
    /// Of one that was hired.
    Worker {
        leader: Address,
        /// Its place in its team, once it has its work.
        number: Option<usize>,
        /// Whether it counts among those that work.
        works: bool,
    },
}

/// A box.
struct Slot {
    of: Of,
    /// The session, once it is known.
    backend: i32,
    news: VecDeque<News>,
    came: Arc<Waiter>,
}

/// The boxes of a node.
struct Open {
    next: u64,
    slots: BTreeMap<u64, Slot>,
    /// How many sessions work for others.
    busy: usize,
}

impl Open {
    fn add(&mut self, of: Of, backend: i32) -> u64 {
        self.next += 1;
        let slot = Slot { of, backend, news: VecDeque::new(), came: Arc::default() };
        self.slots.insert(self.next, slot);
        self.next
    }

    /// The session of a box did its work.
    fn is_free(&mut self, number: u64) {
        if let Some(Slot { of: Of::Worker { works, .. }, .. }) = self.slots.get_mut(&number)
            && std::mem::take(works)
        {
            self.busy -= 1;
        }
    }
}

/// What the shards of a node have of the teams.
pub(super) struct Crews {
    open: Mutex<Open>,
    /// What came from each shard of each other node.
    landings: Mutex<BTreeMap<(u64, u32), Landing>>,
    /// The shard of the last worker.
    last: AtomicU32,
}

impl Crews {
    /// Those of a node that starts at a moment, in milliseconds.
    pub(super) fn new(started_ms: u64) -> Crews {
        let open = Open { next: started_ms << STARTS, slots: BTreeMap::new(), busy: 0 };
        Crews { open: Mutex::new(open), landings: Mutex::default(), last: AtomicU32::new(0) }
    }

    fn open(&self) -> MutexGuard<'_, Open> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A session has to look whether it goes on.
    pub(super) fn rouse(&self, backend: i32) {
        let open = self.open();
        open.slots.values().filter(|slot| slot.backend == backend).for_each(|s| s.came.notify());
    }
}

/// Leaves something in a box of this node; whether it is there.
fn deliver(node: &RelNode, to: u64, news: News) -> bool {
    let (came, stops) = {
        let mut open = node.crews.open();
        let Some(slot) = open.slots.get_mut(&to) else { return false };
        let stops = match (&news, &mut slot.of) {
            (News::Ping, _) => return true,
            (News::Work(errand), Of::Worker { number, .. }) => {
                *number = Some(errand.number);
                None
            }
            (News::Cancel, Of::Worker { .. }) => Some(slot.backend),
            _ => None,
        };
        slot.news.push_back(news);
        (slot.came.clone(), stops)
    };
    came.notify();
    // It may be far from looking at its box.
    if let Some(backend) = stops
        && let Some(session) = node.sessions().reach(backend)
    {
        session.stop(Stop::Cancel);
    }
    true
}

/// Tells the boxes of this node that those of others that meet a condition are gone.
fn lost(node: &RelNode, is_gone: impl Fn(Address) -> bool) {
    let mut told = Vec::new();
    for (number, slot) in &node.crews.open().slots {
        match &slot.of {
            Of::Leader(team) => {
                let gone = team.iter().enumerate().filter(|(_, at)| is_gone(**at));
                told.extend(gone.map(|(worker, _)| (*number, News::Gone(worker))));
            }
            Of::Worker { leader, .. } if is_gone(*leader) => told.push((*number, News::Cancel)),
            Of::Worker { .. } => {}
        }
    }
    told.into_iter().for_each(|(number, news)| {
        deliver(node, number, news);
    });
}

fn close(node: &RelNode, boxes: &[u64]) {
    let mut open = node.crews.open();
    boxes.iter().for_each(|number| {
        open.slots.remove(number);
    });
}

/// What a shard has for another node.
struct Road {
    lane: RefCell<Lane>,
    /// Whether something sends it.
    sends: Cell<bool>,
}

/// The lanes of a shard.
#[derive(Default)]
pub(super) struct Roads(RefCell<BTreeMap<NodeId, Rc<Road>>>);

/// Leaves something in a box, and closes one of this node once it is there. `false` if it is known that it is not.
fn send(side: &Rc<Side>, to: Address, news: News, closes: Option<u64>) -> bool {
    if to.node == side.node.handle.node.0 {
        let found = deliver(&side.node, to.number, news);
        close(&side.node, closes.as_slice());
        return found;
    }
    let node = NodeId(to.node);
    let road = side.roads.0.borrow_mut().entry(node).or_insert_with(new_road).clone();
    road.lane.borrow_mut().push(to.number, &news, closes);
    if !road.sends.replace(true) {
        let side = side.clone();
        crate::engine_jobs::spawn(move || send_all(&side, node, &road));
    }
    true
}

fn new_road() -> Rc<Road> {
    // Two starts of a node are never at the same microsecond.
    let lane = RefCell::new(Lane::new(now().unsigned_abs()));
    Rc::new(Road { lane, sends: Cell::new(false) })
}

/// Sends what waits in a lane, in an engine thread.
fn send_all(side: &Rc<Side>, node: NodeId, road: &Road) {
    let next = || road.lane.borrow_mut().to_send();
    while let Some((lane, piece, bytes)) = next() {
        let from = (side.node.handle.node.0, side.shard);
        let ask = Ask::Boxes { from, at: (lane, piece), bytes }.encode();
        let closed = loop {
            match ask_one(side, node, &ask, &|| Ok(())) {
                Ok(Asked::Answered(answer)) => match *answer {
                    Answer::Boxes(closed) => break Some(closed),
                    _ => break None,
                },
                Ok(Asked::Nothing) => break None,
                _ if side.node.is_stopping() => break None,
                _ if !may_be_there(side, node).unwrap_or(true) => break None,
                _ => wait::sleep(PAUSE),
            }
        };
        if let Some(closed) = closed {
            close(&side.node, &road.lane.borrow_mut().went());
            if !closed.is_empty() {
                lost(&side.node, |at| at.node == node.0 && closed.contains(&at.number));
            }
        } else {
            close(&side.node, &road.lane.borrow_mut().clear());
            lost(&side.node, |at| at.node == node.0);
        }
    }
    road.sends.set(false);
}

/// Takes what a shard of another node sends to the boxes of this one, and gives those that are not there.
pub(super) fn land(node: &RelNode, from: (u64, u32), at: (u64, u64), bytes: &[u8]) -> Vec<u64> {
    let mut landings = node.crews.landings.lock().unwrap_or_else(PoisonError::into_inner);
    let landing = landings.entry(from).or_default();
    landing.take(at, bytes, |to, news| deliver(node, to, news)).unwrap_or_else(|e| {
        let what = "What another node sent to the workers cannot be read";
        crate::log::defer_failure(crate::log::Level::Error, what, &e);
        Vec::new()
    })
}

/// Asks the boxes of other nodes that those of this one depend on whether they are still there.
pub(super) fn look_after(side: &Rc<Side>) {
    let here = side.node.handle.node.0;
    let mut far: Vec<Address> = Vec::new();
    for slot in side.node.crews.open().slots.values() {
        match &slot.of {
            Of::Leader(team) => far.extend(team),
            Of::Worker { leader, .. } => far.push(*leader),
        }
    }
    far.retain(|at| at.node != here);
    far.sort_unstable();
    far.dedup();
    far.into_iter().for_each(|at| {
        send(side, at, News::Ping, None);
    });
}

/// Starts sessions of this node that work for another one, as many as there may be up to a number, and gives their boxes.
pub(super) fn engage(side: &Side, terms: &Terms, count: usize) -> Vec<u64> {
    let node = &side.node;
    if node.is_stopping() || !node.ready.load(Ordering::Acquire) {
        return Vec::new();
    }
    let mut boxes = Vec::new();
    for _ in 0..count {
        let number = {
            let mut open = node.crews.open();
            if open.busy >= terms.most {
                break;
            }
            open.busy += 1;
            let of = Of::Worker { leader: terms.leader, number: None, works: true };
            open.add(of, 0)
        };
        let (own, terms) = (Address { node: node.handle.node.0, number }, *terms);
        let count = teseladb::engine::core::smp::Smp::count();
        let mut shard = node.crews.last.fetch_add(1, Ordering::Relaxed) % count;
        if shard == side.shard && terms.leader.node == own.node {
            // The session of the statement works in this one.
            shard = node.crews.last.fetch_add(1, Ordering::Relaxed) % count;
        }
        let backend = side.start_session(
            shard,
            |a| {
                (a.kind, a.database, a.user) = (Kind::Parallel, terms.database, terms.user);
                (a.leader, a.started) = (terms.backend, now());
            },
            move |s, conn| {
                // One that works for others has none.
                *s.slot::<Carrier>() = Carrier::default();
                let boxes = Rc::new(Boxes::of(conn));
                match crew::work(s, boxes, own, &terms) {
                    Err(e) if e.code != states::QUERY_CANCELED => outside::log(&e),
                    _ => {}
                }
            },
            move || ended(own),
        );
        if let Some(slot) = node.crews.open().slots.get_mut(&number) {
            slot.backend = backend;
        }
        boxes.push(number);
    }
    boxes
}

/// The session of a worker is gone, however it ended: the one that hired it hears of it.
fn ended(own: Address) {
    let Some(side) = side::here() else { return };
    let gone = {
        let mut open = side.node.crews.open();
        open.is_free(own.number);
        match open.slots.get(&own.number).map(|slot| &slot.of) {
            Some(Of::Worker { leader, number: Some(number), .. }) => Some((*leader, *number)),
            _ => {
                // What it is given from here on finds no box.
                open.slots.remove(&own.number);
                None
            }
        }
    };
    if let Some((leader, number)) = gone {
        send(&side, leader, News::Gone(number), Some(own.number));
    }
}

/// The boxes, as a session of the node reaches them.
pub(super) struct Boxes {
    side: Rc<Side>,
    conn: Rc<Conn>,
}

impl Boxes {
    pub(super) fn of(conn: &Rc<Conn>) -> Boxes {
        Boxes { side: conn.side.clone(), conn: conn.clone() }
    }

    /// Hires sessions in a node, up to a number.
    fn hire_in(&self, node: u64, terms: &Terms, count: usize) -> SqlResult<Vec<Address>> {
        let boxes = if node == self.side.node.handle.node.0 {
            engage(&self.side, terms, count)
        } else {
            let ask = Ask::Hire(*terms, count).encode();
            match ask_until(&self.side, NodeId(node), &ask, &|| self.conn.check()) {
                Ok(Some(Answer::Boxes(boxes))) => boxes,
                Ok(_) => Vec::new(),
                Err(_) => {
                    // One that does not answer gives none; the statement may have been stopped too.
                    self.conn.check()?;
                    Vec::new()
                }
            }
        };
        Ok(boxes.into_iter().map(|number| Address { node, number }).collect())
    }
}

impl Exchange for Boxes {
    fn open(&self) -> Address {
        let number = self.side.node.crews.open().add(Of::Leader(Vec::new()), self.conn.backend());
        Address { node: self.side.node.handle.node.0, number }
    }

    fn close(&self, own: Address) {
        close(&self.side.node, &[own.number]);
    }

    fn hire(&self, wanted: &[Option<u64>], terms: &Terms) -> SqlResult<Vec<Address>> {
        let here = self.side.node.handle.node.0;
        let mut places: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
        for (place, node) in wanted.iter().enumerate() {
            places.entry(node.unwrap_or(here)).or_default().push(place);
        }
        let mut team: Vec<Option<Address>> = vec![None; wanted.len()];
        let mut left: Vec<usize> = Vec::new();
        let mut full = Vec::new();
        for (node, places) in places {
            let hired = self.hire_in(node, terms, places.len())?;
            if hired.len() < places.len() {
                full.push(node);
            }
            left.extend(&places[hired.len().min(places.len())..]);
            places.iter().zip(hired).for_each(|(place, at)| team[*place] = Some(at));
        }
        if !left.is_empty() {
            let more = others(&self.side, &|| self.conn.check())?.into_iter().map(|node| node.0);
            for node in [here].into_iter().chain(more).filter(|node| !full.contains(node)) {
                if left.is_empty() {
                    break;
                }
                let hired = self.hire_in(node, terms, left.len())?;
                for at in hired {
                    if let Some(place) = left.pop() {
                        team[place] = Some(at);
                    }
                }
            }
        }
        let team: Vec<Address> = team.into_iter().flatten().collect();
        if let Some(slot) = self.side.node.crews.open().slots.get_mut(&terms.leader.number) {
            slot.of = Of::Leader(team.clone());
        }
        Ok(team)
    }

    fn send(&self, to: Address, news: News) -> bool {
        send(&self.side, to, news, None)
    }

    fn take(&self, own: Address) -> Option<News> {
        self.side.node.crews.open().slots.get_mut(&own.number)?.news.pop_front()
    }

    fn wait(&self, own: Address) {
        let came = self.side.node.crews.open().slots.get(&own.number).map(|s| s.came.clone());
        if let Some(came) = came {
            self.conn.aside(|| came.wait(Some(Instant::now() + LOOK)));
        }
    }

    fn is_free(&self, own: Address) {
        self.side.node.crews.open().is_free(own.number);
    }
}
