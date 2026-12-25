//! The sessions that work for the statements of others, each in a thread of its own that waits for more when it ends.

use std::collections::{BTreeMap, VecDeque};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use teseladb_rel_core::SqlResult;
use teseladb_rel_session::channel::Stop;
use teseladb_rel_session::crew::{Address, Exchange, News, Terms};
use teseladb_rel_session::node::{Kind, Reach};
use teseladb_sqlwire::rel::PROTOCOL_3_0;
use teseladb_sqlwire::rel::cancel::LONG_KEY;

use super::peers::{Bell, Crew, Rope, lock};
use super::remote::Line;
use super::wire;

/// The only node.
const NODE: u64 = 1;
/// How often a session that waits looks whether it has to stop.
const LOOK: Duration = Duration::from_millis(5);
/// The numbers of the cores of the threads of the workers start here.
const CORES: u64 = 1 << 12;

/// A worker to start.
pub struct Job {
    pub own: Address,
    pub terms: Terms,
    pub backend: i32,
    pub bell: Arc<Bell>,
}

/// A box.
#[derive(Default)]
struct Slot {
    news: Mutex<VecDeque<News>>,
    came: Condvar,
    /// The session of a worker.
    backend: i32,
    /// Its place in its team, once it has its work.
    number: Mutex<Option<usize>>,
    /// Whether it counts among those that work.
    works: Mutex<bool>,
}

/// The boxes, and the threads that wait for a worker.
#[derive(Default)]
struct Open {
    next: u64,
    slots: BTreeMap<u64, Arc<Slot>>,
    busy: usize,
    idle: Vec<Sender<Job>>,
    threads: u64,
}

/// The boxes of the node, as any session reaches them.
#[derive(Clone)]
pub struct Boxes {
    open: Arc<Mutex<Open>>,
    line: Line,
    crew: Crew,
}

impl Boxes {
    pub fn new(line: Line, crew: Crew) -> Boxes {
        Boxes { open: Arc::default(), line, crew }
    }

    fn slot(&self, at: Address) -> Option<Arc<Slot>> {
        lock(&self.open).slots.get(&at.number).cloned()
    }

    fn add(&self, slot: Slot) -> Address {
        let mut open = lock(&self.open);
        open.next += 1;
        let number = open.next;
        open.slots.insert(number, Arc::new(slot));
        Address { node: NODE, number }
    }

    /// Gives a worker to a thread that waits, or to a new one.
    fn start(&self, job: Job) {
        let mut open = lock(&self.open);
        let mut job = Some(job);
        while let Some(thread) = job.is_some().then(|| open.idle.pop()).flatten() {
            // One that broke takes nothing.
            job = job.take().and_then(|job| thread.send(job).err()).map(|e| e.0);
        }
        let Some(job) = job else { return };
        open.threads += 1;
        let number = CORES + open.threads;
        drop(open);
        let (line, crew, boxes) = (self.line.clone(), self.crew.clone(), self.clone());
        let run = move || {
            let desk = wire::Desk::of_worker(line, crew, number, boxes.clone());
            let mut next = Some(job);
            while let Some(job) = next {
                let (own, leader) = (job.own, job.terms.leader);
                // Whoever hired it hears that it is gone if it breaks too.
                let ended = Ended { boxes: &boxes, own, leader };
                desk.work(job);
                drop(ended);
                let (give, take) = channel();
                lock(&boxes.open).idle.push(give);
                next = desk.next_of(&take);
            }
        };
        std::thread::Builder::new().stack_size(wire::STACK).spawn(run).expect("a thread");
    }
}

/// Tells that a worker is gone when it is dropped.
struct Ended<'a> {
    boxes: &'a Boxes,
    own: Address,
    leader: Address,
}

impl Drop for Ended<'_> {
    fn drop(&mut self) {
        self.boxes.is_free(self.own);
        let slot = lock(&self.boxes.open).slots.remove(&self.own.number);
        let number = slot.and_then(|slot| *lock(&slot.number));
        if let Some(number) = number {
            self.boxes.send(self.leader, News::Gone(number));
        }
    }
}

impl Exchange for Boxes {
    fn open(&self) -> Address {
        self.add(Slot::default())
    }

    fn close(&self, own: Address) {
        lock(&self.open).slots.remove(&own.number);
    }

    fn hire(&self, wanted: &[Option<u64>], terms: &Terms) -> SqlResult<Vec<Address>> {
        let mut team = Vec::new();
        for _ in wanted {
            {
                let mut open = lock(&self.open);
                if open.busy >= terms.most {
                    break;
                }
                open.busy += 1;
            }
            let bell = Arc::new(Bell::default());
            let backend = {
                let mut sessions = lock(&self.crew.sessions);
                let key = sessions.enter(PROTOCOL_3_0, [7; LONG_KEY], Rope(bell.clone()));
                sessions.note(key.backend.0, |a| {
                    (a.kind, a.database, a.user) = (Kind::Parallel, terms.database, terms.user);
                    a.leader = terms.backend;
                });
                key.backend.0
            };
            let own = self.add(Slot { backend, works: Mutex::new(true), ..Slot::default() });
            self.start(Job { own, terms: *terms, backend, bell });
            team.push(own);
        }
        Ok(team)
    }

    fn send(&self, to: Address, news: News) -> bool {
        let stops = matches!(news, News::Cancel);
        let backend = {
            let open = lock(&self.open);
            let Some(slot) = open.slots.get(&to.number) else { return false };
            if let News::Work(errand) = &news {
                *lock(&slot.number) = Some(errand.number);
            }
            lock(&slot.news).push_back(news);
            slot.came.notify_all();
            slot.backend
        };
        if stops && let Some(rope) = lock(&self.crew.sessions).reach(backend) {
            rope.stop(Stop::Cancel);
        }
        true
    }

    fn take(&self, own: Address) -> Option<News> {
        lock(&self.slot(own)?.news).pop_front()
    }

    fn wait(&self, own: Address) {
        let Some(slot) = self.slot(own) else { return };
        let news = lock(&slot.news);
        if news.is_empty() {
            drop(slot.came.wait_timeout(news, LOOK));
        }
    }

    fn is_free(&self, own: Address) {
        let Some(slot) = self.slot(own) else { return };
        if std::mem::take(&mut *lock(&slot.works)) {
            lock(&self.open).busy -= 1;
        }
    }
}
