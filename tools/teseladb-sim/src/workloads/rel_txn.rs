//! `rel-txn` workload (033 SC-003): the transactions of SQL, as a node runs them, over two ranges with a replica in every
//! node. Each session runs on a thread of its own ([`crate::sql_session`]) transactions of the three levels that read and
//! append to lists, insert rows, lock them, undo savepoints and are prepared, and which another session may end. A node that crashes
//! takes its sessions with it. The history of all of them is what
//! [`check_levels`](crate::checkers::snapshot_isolation::check_levels) reads.

mod session;

use std::collections::BTreeMap;

use teseladb_raftlog::Completions;
use teseladb_rel_core::services::{Isolation, RowLock};
use teseladb_types::Nanos;

use self::session::{End, Fate, Plan, Report, Work, body, name};
use crate::checkers::Violation;
use crate::checkers::snapshot_isolation::{self, Level, MicroOp, Outcome, RealTime, Txn};
use crate::workloads::Workload;
use crate::workloads::rel_cluster::driver::{self, Driver, Setup};
use crate::world::World;

/// Keys: three in each range.
const KEYS: [&[u8]; 6] = [b"\x01a", b"\x01b", b"\x01c", b"\x01n", b"\x01o", b"\x01p"];
/// Two keys, one of each range, that transactions read together to write one of them.
const PAIR: [&[u8]; 2] = [KEYS[0], KEYS[3]];
const SESSIONS: usize = 5;
/// How often a transaction is of one range, so that it may commit with one entry.
const TOGETHER: f64 = 0.4;
/// Between the keys of the first range and the rest, with the records and the names of what is prepared.
const CUT: &[u8] = b"\x01m";
/// Most statements of a transaction.
const MOST: u64 = 5;
/// Most milliseconds a session thinks between two statements.
const THINKS_MS: u64 = 40;
/// How often it leaves its transaction open for longer, and for how many milliseconds at most: what it has in the memory of a
/// leader goes to the log because it is old, or its range has other leaders meanwhile.
const LEAVES: f64 = 0.03;
const LEFT_MS: u64 = 2_000;
/// And of those of a transaction over the pair.
const PAUSES_MS: u64 = 8;
/// How long a range has to do what a transaction asks for: as in the server.
const DEADLINE_MS: u64 = 30_000;

/// The key of a list that is not there yet, in the first range. Each number is for two statements, which mostly go at once:
/// both insert the row, as two sessions that insert one value of a unique index.
fn new_key(number: usize) -> Vec<u8> {
    format!("\x01new{number}").into_bytes()
}

/// The transaction a session runs.
#[derive(Debug)]
struct Running {
    level: Level,
    began: Nanos,
    works: Vec<Work>,
    gid: Option<String>,
    /// Whether it may have committed.
    ending: bool,
}

/// What the sessions do and what came of it.
#[derive(Debug, Default)]
struct Script {
    history: Vec<Txn>,
    levels: Vec<Level>,
    values: BTreeMap<Vec<u8>, i64>,
    running: BTreeMap<usize, Running>,
    /// The prepared transactions, by name, with their places in the history. One that may not be there is here too.
    prepared: BTreeMap<String, usize>,
    names: u64,
    /// The statements that inserted a row.
    inserts: usize,
    healed: bool,
}

fn outcome(fate: Fate) -> Outcome {
    match fate {
        Fate::Committed => Outcome::Committed,
        Fate::Aborted => Outcome::Aborted,
        Fate::Prepared | Fate::Unknown => Outcome::Unknown,
    }
}

impl Script {
    fn append(&mut self, key: Vec<u8>) -> Work {
        let value = self.values.entry(key.clone()).or_default();
        *value += 1;
        Work::Append(key, *value)
    }

    /// A statement over some of the keys.
    fn statement(
        &mut self,
        w: &mut World,
        keys: &[&[u8]],
        works: &mut Vec<Work>,
        saved: &mut bool,
    ) {
        let key = keys[w.rng.range(0, keys.len() as u64) as usize].to_vec();
        match w.rng.range(0, 12) {
            0..=3 => works.push(Work::Read(vec![key])),
            4 => works.push(Work::Read(KEYS.map(<[u8]>::to_vec).to_vec())),
            5 => {
                let lock = [RowLock::Share, RowLock::NoKeyUpdate, RowLock::Update];
                works.push(Work::Lock(key, lock[w.rng.range(0, 3) as usize]));
            }
            6 if *saved => {
                works.push(Work::Undo);
                *saved = false;
            }
            6 => {
                works.push(Work::Save);
                *saved = true;
            }
            7 if keys[0] == KEYS[0] => {
                let key = new_key(self.inserts / 2);
                self.inserts += 1;
                works.push(self.append(key));
            }
            _ => works.push(self.append(key)),
        }
        let most = if w.rng.chance(LEAVES) { LEFT_MS } else { THINKS_MS };
        works.push(Work::Think(w.rng.range(0, most)));
    }

    fn note(&mut self, ops: Vec<MicroOp>, how: Outcome, of: &Running, acked: Option<Nanos>) {
        let realtime = Some(RealTime { began: of.began.0, acked: acked.map(|at| at.0) });
        let id = self.history.len() as u64;
        self.history.push(Txn { id, ops, outcome: how, realtime });
        self.levels.push(of.level);
    }

    /// Someone ended a prepared transaction. One whose end is not known is tried again until nobody has its name.
    fn finished(&mut self, now: Nanos, gid: &str, fate: Fate) {
        if fate == Fate::Unknown {
            return;
        }
        let Some(txn) = self.prepared.remove(gid).and_then(|at| self.history.get_mut(at)) else {
            return;
        };
        // Whoever committed it before may not have heard: it says that it is there only once.
        txn.outcome = outcome(fate);
        if let Some(times) = txn.realtime.as_mut().filter(|_| fate == Fate::Committed) {
            times.acked = Some(now.0);
        }
    }

    fn finish(&self) -> Result<(), Violation> {
        if !self.history.iter().any(|t| t.outcome == Outcome::Committed) {
            return Err(Violation::liveness(snapshot_isolation::NAME, "no transaction committed"));
        }
        snapshot_isolation::check_levels(&self.history, |t| self.levels[t.id as usize])
    }

    /// Leaves the history in the trace, for whoever looks into what the checker found in it.
    fn tell(&self, w: &mut World) {
        let now = w.now();
        for t in &self.history {
            let (id, level, how) = (t.id, self.levels[t.id as usize], t.outcome);
            let times = t.realtime.map(|r| (r.began, r.acked));
            w.trace.note(now, &format!("rel-txn: {id} {level:?} {how:?} {times:?} {:?}", t.ops));
        }
    }
}

/// What a transaction appends and what it undoes, by its plan: nobody else tells it once its session is lost.
fn appends(works: &[Work]) -> (Vec<MicroOp>, Vec<MicroOp>) {
    let (mut ops, mut undone, mut saves) = (Vec::new(), Vec::new(), Vec::new());
    for work in works {
        match work {
            Work::Append(key, value) => ops.push(MicroOp::Append { key: name(key), value: *value }),
            Work::Save => saves.push(ops.len()),
            Work::Undo => undone.extend(ops.split_off(saves.pop().unwrap_or(ops.len()))),
            _ => {}
        }
    }
    (ops, undone)
}

impl driver::Script<Plan, Report> for Script {
    fn plan(&mut self, w: &mut World, seat: usize) -> Plan {
        if self.healed && !self.prepared.is_empty() {
            return Plan::FinishAll;
        }
        if !self.healed && !self.prepared.is_empty() && w.rng.chance(0.5) {
            let at = w.rng.range(0, self.prepared.len() as u64) as usize;
            if let Some(gid) = self.prepared.keys().nth(at).cloned() {
                return Plan::Finish(gid, w.rng.chance(0.8));
            }
        }
        let skewed = !self.healed && w.rng.chance(0.4);
        let together = !skewed && w.rng.chance(TOGETHER);
        let (isolation, level) = match w.rng.range(0, 4) {
            // Two of these at once are what only SERIALIZABLE forbids.
            _ if skewed => (Isolation::Serializable, Level::Serial),
            // One that is serializable has its record.
            at if together => match at % 2 {
                0 => (Isolation::ReadCommitted, Level::Statement),
                _ => (Isolation::RepeatableRead, Level::Snapshot),
            },
            0 => (Isolation::ReadCommitted, Level::Statement),
            1 => (Isolation::RepeatableRead, Level::Snapshot),
            _ => (Isolation::Serializable, Level::Serial),
        };
        let mut works = Vec::new();
        if self.healed {
            let new = (0..self.inserts.div_ceil(2)).map(new_key);
            works.push(Work::Read(KEYS.iter().map(|key| key.to_vec()).chain(new).collect()));
        } else if skewed {
            works.push(Work::Read(PAIR.map(<[u8]>::to_vec).to_vec()));
            works.push(Work::Think(w.rng.range(0, PAUSES_MS)));
            let key = PAIR[w.rng.range(0, 2) as usize].to_vec();
            works.push(self.append(key));
        } else {
            let mut saved = false;
            let (first, second) = KEYS.split_at(KEYS.len() / 2);
            let keys = match together {
                true => [first, second][w.rng.range(0, 2) as usize],
                false => &KEYS,
            };
            for _ in 0..w.rng.range(1, MOST + 1) {
                self.statement(w, keys, &mut works, &mut saved);
            }
        }
        let end = match w.rng.range(0, 12) {
            _ if self.healed => End::Commit,
            0 => End::Rollback,
            1 | 2 => {
                self.names += 1;
                End::Prepare(format!("p{}", self.names))
            }
            _ => End::Commit,
        };
        let gid = if let End::Prepare(gid) = &end { Some(gid.clone()) } else { None };
        let running = Running { level, began: w.now(), works: works.clone(), gid, ending: false };
        self.running.insert(seat, running);
        Plan::Run(isolation, works, end)
    }

    fn told(&mut self, w: &mut World, seat: usize, report: Report) {
        let now = w.now();
        match report {
            Report::New => {}
            Report::Ran(ops, undone, fate, why) => {
                if let Some(why) = why {
                    w.trace.note(now, &format!("rel-txn: session {seat} {fate:?}, {why}"));
                }
                let Some(running) = self.running.remove(&seat) else { return };
                if !undone.is_empty() {
                    self.note(undone, Outcome::Aborted, &running, None);
                }
                if let Some(gid) = running.gid.clone().filter(|_| fate != Fate::Aborted) {
                    self.prepared.insert(gid, self.history.len());
                }
                let acked = (fate == Fate::Committed).then_some(now);
                self.note(ops, outcome(fate), &running, acked);
            }
            Report::Finished(all) => {
                for (gid, fate) in all {
                    self.finished(now, &gid, fate);
                }
            }
        }
    }

    fn ending(&mut self, seat: usize) {
        if let Some(running) = self.running.get_mut(&seat) {
            running.ending = true;
        }
    }

    fn lost(&mut self, seat: usize) {
        let Some(running) = self.running.remove(&seat) else { return };
        let (ops, undone) = appends(&running.works);
        if !undone.is_empty() {
            self.note(undone, Outcome::Aborted, &running, None);
        }
        if let Some(gid) = running.gid.clone().filter(|_| running.ending) {
            self.prepared.insert(gid, self.history.len());
        }
        let how = if running.ending { Outcome::Unknown } else { Outcome::Aborted };
        self.note(ops, how, &running, None);
    }
}

/// The workload.
pub struct RelTxn {
    driver: Driver<Plan, Report>,
    script: Script,
}

impl RelTxn {
    /// The workload over `nodes` nodes of `cores` cores.
    pub fn boxed(nodes: u32, cores: u16) -> Box<dyn Workload> {
        let memory = (16 << 10, 64 << 10);
        let setup = Setup { cut: CUT, memory, stack: 4 << 20, deadline_ms: DEADLINE_MS, body };
        let driver = Driver::new(nodes, cores, SESSIONS, setup);
        Box::new(RelTxn { driver, script: Script::default() })
    }

    /// How many transactions of each level committed.
    fn committed(&self) -> [usize; 3] {
        [Level::Statement, Level::Snapshot, Level::Serial].map(|level| {
            let of = |t: &&Txn| {
                t.outcome == Outcome::Committed && self.script.levels[t.id as usize] == level
            };
            self.script.history.iter().filter(of).count()
        })
    }
}

impl Workload for RelTxn {
    fn name(&self) -> &'static str {
        "rel-txn"
    }

    fn cluster(&self) -> bool {
        true
    }

    fn start(&mut self, w: &mut World) {
        self.driver.start(w);
    }

    fn on_client(&mut self, w: &mut World, client: u32) {
        self.driver.on_turn(w, client as usize, &mut self.script);
    }

    fn on_completions(&mut self, w: &mut World, _node: u32, _core: u16, _c: Completions) {
        self.driver.pump(w, &mut self.script);
    }

    fn on_crash(&mut self, w: &mut World, node: u32) {
        self.on_completions(w, node, 0, Completions::default());
        self.driver.on_crash(w, node, &mut self.script);
    }

    fn on_restart(&mut self, w: &mut World, node: u32) -> Result<(), Violation> {
        self.driver.on_restart(w, node);
        Ok(())
    }

    fn on_heal(&mut self, _w: &mut World) {
        self.script.healed = true;
    }

    fn finish(&mut self, w: &mut World) -> Result<(), Violation> {
        self.driver.verdict("rel-txn")?;
        let now = w.now();
        let [statement, snapshot, serial] = self.committed();
        let (all, left) = (self.script.history.len(), self.script.prepared.len());
        w.trace.note(
            now,
            &format!(
                "rel-txn: of {all}, {statement} read committed, {snapshot} repeatable read and {serial} \
                 serializable; {left} prepared left; {:?}",
                self.driver.by_themselves
            ),
        );
        self.script.finish().inspect_err(|_| self.script.tell(w))
    }
}
