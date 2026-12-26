//! The rows that several threads of a node lock and write by themselves while the leader of their range does what it is
//! asked for on its own (033 FR-021): no sum of a counter is lost, and nobody finds half of a transaction.

mod txn_node;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use teseladb_hlc::Hlc;
use teseladb_lsm::ViewCache;
use teseladb_range::host::{Reply, TxnOp, TxnReq};
use teseladb_range::intents::{IntentOp, TxnId};
use teseladb_range::rows::{
    Expect, Left, LockMode, RowEnd, RowOp, RowReply, RowWrite, Sight, Writer,
};
use teseladb_range::view::RangeViews;
use teseladb_types::Nanos;
use txn_node::*;

const ZERO: Hlc = Hlc { physical: 0, logical: 0 };
const MODE: LockMode = LockMode::NoKeyUpdate;
const THREADS: u64 = 4;
/// The transactions of each thread, and the counters they add to.
const EACH: u64 = 2_000;
const COUNTERS: u8 = 3;
const TICK: Nanos = Nanos::from_millis(10);

/// A request for the leader, and where its answer goes.
type Request = (RowOp, Sender<RowReply>);

/// The time of the node, which goes on by itself.
#[derive(Clone, Copy)]
struct Clock {
    from: Nanos,
    began: Instant,
}

impl Clock {
    fn now(&self) -> Nanos {
        self.from + Nanos(u64::try_from(self.began.elapsed().as_nanos()).unwrap())
    }
}

/// A session of the node.
struct Session<'a> {
    views: RangeViews,
    cache: ViewCache,
    leader: Sender<Request>,
    clock: Clock,
    /// What it did by itself, and what it asked for.
    counts: &'a [AtomicU64; 2],
}

impl Session<'_> {
    fn ask(&self, op: RowOp) -> RowReply {
        let (answer, answers) = channel();
        self.leader.send((op, answer)).expect("the leader is there");
        answers.recv().expect("it answers")
    }

    /// Writes or locks, by itself if it can.
    fn hold(&mut self, op: RowOp) -> RowReply {
        let clock = self.clock;
        let wall = WALL + clock.now().0 / 1_000_000;
        let view = self.views.get(G);
        let held = view.map(|view| view.hold(&mut self.cache, &op, || clock.now(), wall));
        let own = matches!(held, Some(Ok(_)));
        self.counts[usize::from(!own)].fetch_add(1, Ordering::Relaxed);
        match held {
            Some(Ok(reply)) => reply,
            _ => self.ask(op),
        }
    }

    /// Adds one to two counters, or finds that it could not.
    fn add(&mut self, txn: TxnId, keys: &[Vec<u8>]) -> bool {
        let by = |order: u32, had: Vec<Left>| Writer {
            txn,
            order,
            undone: Vec::new(),
            keep: Vec::new(),
            in_memory: true,
            had,
        };
        let left = |key: &Vec<u8>, order: Option<u32>| Left { key: key.clone(), mode: MODE, order };
        let lock = RowOp::Lock {
            by: by(1, Vec::new()),
            mode: MODE,
            keys: keys.to_vec(),
            expect: vec![Expect::Any; keys.len()],
            give: true,
        };
        let undo = |s: &Self| {
            s.ask(RowOp::Release { txn, end: RowEnd::Aborted, keys: keys.to_vec() });
            false
        };
        let RowReply::Locked(_, refused, sights) = self.hold(lock) else { return undo(self) };
        if !refused.is_empty() {
            return undo(self);
        }
        let mut writes = Vec::new();
        for (at, sight) in sights {
            let Sight::Value { value, own: false, .. } = sight else { return undo(self) };
            let n = value.map_or(0, |v| u64::from_be_bytes(v.try_into().expect("a counter")));
            let value = (n + 1).to_be_bytes().to_vec();
            let op = IntentOp::Put { value_type: DOC, value };
            writes.push(RowWrite {
                key: keys[at as usize].clone(),
                op,
                expect: Expect::Any,
                mode: MODE,
            });
        }
        assert_eq!(writes.len(), keys.len(), "it is told of each one");
        let had = keys.iter().map(|k| left(k, None)).collect();
        let RowReply::Written(_) = self.hold(RowOp::Write { by: by(2, had), writes }) else {
            return undo(self);
        };
        let left = keys.iter().map(|k| left(k, Some(2))).collect();
        match self.ask(RowOp::Commit { txn, left, undone: Vec::new(), floor: ZERO }) {
            RowReply::Committed(Some(_)) => true,
            RowReply::Committed(None) => false,
            other => panic!("{other:?}"),
        }
    }
}

fn counter(n: u8) -> Vec<u8> {
    [A, &[n]].concat()
}

/// Answers the sessions until they end.
fn lead(n: &mut Node, requests: &Receiver<Request>, clock: Clock, ends: &AtomicBool) {
    let mut asked = Vec::new();
    let mut ticks = clock.now();
    while !ends.load(Ordering::SeqCst) || !asked.is_empty() {
        n.now = clock.now();
        let (now, wall) = (n.now, n.wall());
        match now < ticks {
            true => n.core.on_clock(now, wall),
            false => {
                n.core.on_tick(now, wall);
                ticks = now + TICK;
            }
        }
        while let Ok((op, answer)) = requests.try_recv() {
            let req = TxnReq { g: G, op: TxnOp::Rows(Box::new(op)), wc: MAJORITY };
            asked.push((n.host.txn(&mut n.core, req, now, wall), answer));
        }
        n.host.read_outside(G, now);
        n.turn();
        for (id, reply) in std::mem::take(&mut n.replies) {
            let at = asked.iter().position(|(asked, _)| *asked == id).expect("somebody asked");
            let Ok(Reply::Rows(reply)) = reply else { panic!("{reply:?}") };
            asked.swap_remove(at).1.send(*reply).expect("it waits for its answer");
        }
    }
}

#[test]
fn sessions_that_add_to_the_same_counters_lose_none() {
    let mut n = Node::new();
    let clock = Clock { from: n.now, began: Instant::now() };
    let (leader, requests) = channel();
    let (ends, counts) = (AtomicBool::new(false), [const { AtomicU64::new(0) }; 2]);
    let views = n.host.views();
    let done = std::thread::scope(|scope| {
        let sessions: Vec<_> = (0..THREADS)
            .map(|thread| {
                let (views, leader, counts) = (views.clone(), leader.clone(), &counts);
                scope.spawn(move || {
                    let cache = ViewCache::default();
                    let mut s = Session { views, cache, leader, clock, counts };
                    let mut done = [0_u64; COUNTERS as usize];
                    for i in 0..EACH {
                        let first = (i + thread) % u64::from(COUNTERS);
                        let second = (first + 1) % u64::from(COUNTERS);
                        let mut pair = [first.min(second) as u8, first.max(second) as u8];
                        pair.sort_unstable();
                        let txn = TxnId(u128::from(thread) << 64 | u128::from(i + 1));
                        if s.add(txn, &pair.map(counter)) {
                            pair.iter().for_each(|c| done[usize::from(*c)] += 1);
                        }
                    }
                    done
                })
            })
            .collect();
        let ends = &ends;
        let waiter = scope.spawn(move || {
            let mut done = [0_u64; COUNTERS as usize];
            for session in sessions {
                let of_one = session.join().expect("a session ends");
                done.iter_mut().zip(of_one).for_each(|(all, one)| *all += one);
            }
            ends.store(true, Ordering::SeqCst);
            done
        });
        lead(&mut n, &requests, clock, ends);
        waiter.join().expect("it ends")
    });
    let own = counts[0].load(Ordering::Relaxed);
    let asked = counts[1].load(Ordering::Relaxed);
    println!("{done:?} sums; {own} requests done by themselves and {asked} asked for");
    for c in 0..COUNTERS {
        let value = n.get(&counter(c)).map_or(0, |v| u64::from_be_bytes(v.try_into().unwrap()));
        assert_eq!(value, done[usize::from(c)], "counter {c}");
        assert!(value > 0, "someone adds to it");
    }
    assert!(own > 0, "some do it by themselves");
}
