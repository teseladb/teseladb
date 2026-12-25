//! `online-ddl` workload (032 SC-002): indexes of a table that are made, made again and dropped with `CONCURRENTLY` while
//! others change its rows, over the whole relational layer, from the text of the statements down to two ranges with a
//! replica in every node. A node that crashes takes its sessions with it, and leaves at any step the index one of them
//! was making. Every reader compares, at one snapshot, the rows of the table with those that each index gives.

mod session;

use std::collections::BTreeMap;

use teseladb_raftlog::Completions;
use teseladb_rel_core::Oid;
use teseladb_types::Nanos;

use self::session::{DATABASE, Failure, Plan, RENEWS, Report, Rows, Work, body};
use crate::checkers::Violation;
use crate::workloads::Workload;
use crate::workloads::rel_cluster::driver::{self, Driver, Setup};
use crate::world::World;

const NAME: &str = "online-ddl";
const SESSIONS: usize = 5;
/// The first range has the catalogs and the rows of the table, and the second one the entries of its indexes, when the
/// table has the first identifier of all.
const CUT: &[u8] = b"\x06\0\0\0\x05\0\0\x40\0\0\0\0\x01";
/// The rows the table begins with, and the highest of their keys that is ever used.
const ROWS: u64 = 40;
const KEYS: u64 = 60;
/// The values of the column of the index that is not unique.
const VALUES: u64 = 9;
/// Most statements of a transaction that writes.
const MOST: u64 = 4;
/// Most milliseconds between two of them.
const THINKS_MS: u64 = 60;
/// Of every so many milliseconds, those in which transactions that write begin. A reader cannot tell a write of just after
/// its snapshot from one of before, with the clocks of two nodes, and gives an error: only in the rest does it read.
const WRITERS_MS: (u64, u64) = (1300, 2000);
/// When a run without faults, which nothing heals, is over its changes: both indexes are made after it, and the steps that a
/// run has by default end some seconds later.
const CALM: Nanos = Nanos::from_secs(6);
/// The indexes, with what makes each one.
const INDEXES: [(&str, &str); 2] = [
    ("t_n", "create index concurrently t_n on t (n)"),
    ("t_u", "create unique index concurrently t_u on t (u)"),
];
const TABLE_ONLY: &str = "set local enable_seqscan = on; set local enable_indexscan = off; \
     set local enable_indexonlyscan = off; set local enable_bitmapscan = off";
const INDEXES_ONLY: &str = "set local enable_seqscan = off; set local enable_indexscan = on; \
     set local enable_indexonlyscan = on; set local enable_bitmapscan = on";
/// What a reader asks: the table, the indexes that may be read, and the same rows by them.
const READS: [&str; 5] = [
    "select id, n, u from t",
    "select c.relname from pg_index i join pg_class c on c.oid = i.indexrelid \
     where i.indisvalid and not i.indisprimary and i.indrelid = 't'::regclass",
    "select id, n, u from t where n >= 0",
    "select id, n, u from t where u >= 0",
    "select n from t where n >= 0",
];

/// The errors that no statement of these may give: a value that nobody repeats is found twice, or an index has not what it
/// should have.
const WRONG: [&str; 3] = ["23505", "XX001", "XX002"];

/// What a session is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Doing {
    Found,
    Make,
    Write,
    /// Changes an index, to the state it leaves it in.
    Change(usize, State),
    Read,
}

/// What is known of an index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Absent,
    Public,
    /// Someone was changing it and was lost.
    Halfway,
}

/// What the sessions do and what came of it.
#[derive(Debug)]
struct Script {
    founded: bool,
    made: bool,
    healed: bool,
    /// Whether the table was there at the last fault. A cluster whose creation was cut has to undo it first, row by row, and
    /// the rest of the run may not be enough for that and for the indexes.
    due: bool,
    doing: BTreeMap<usize, Doing>,
    indexes: [State; 2],
    /// The last value given of the column of the unique index.
    last: u64,
    /// When each core last looked at its leases, and the changes it had been told of.
    tended: BTreeMap<usize, (Nanos, u64)>,
    writes: usize,
    changes: usize,
    /// The readers that had each index to read, and those of after the last fault that had both.
    reads: [usize; 2],
    audits: usize,
    wrong: Option<String>,
}

fn sql(text: impl Into<String>) -> Work {
    Work::Sql(text.into())
}

impl Script {
    fn new() -> Script {
        Script {
            founded: false,
            made: false,
            healed: false,
            due: false,
            doing: BTreeMap::new(),
            indexes: [State::Absent; 2],
            last: ROWS,
            tended: BTreeMap::new(),
            writes: 0,
            changes: 0,
            reads: [0; 2],
            audits: 0,
            wrong: None,
        }
    }

    /// There are no more faults.
    fn calm(&mut self) {
        (self.healed, self.due) = (true, self.made);
    }

    fn is_doing(&self, what: impl Fn(&Doing) -> bool) -> bool {
        self.doing.values().any(what)
    }

    fn write(&mut self, w: &mut World) -> Plan {
        let level = ["read committed", "repeatable read"][w.rng.range(0, 2) as usize];
        let mut works = vec![sql(format!("begin isolation level {level}"))];
        for _ in 0..w.rng.range(1, MOST + 1) {
            let (id, n) = (w.rng.range(1, KEYS + 1), w.rng.range(0, VALUES));
            let text = match w.rng.range(0, 6) {
                0 => format!("delete from t where id = {id}"),
                1 => format!("update t set n = {n} where id = {id}"),
                2 => {
                    self.last += 1;
                    format!("update t set u = {} where id = {id}", self.last)
                }
                _ => {
                    self.last += 1;
                    let u = self.last;
                    format!(
                        "insert into t values ({id}, {n}, {u}) \
                         on conflict (id) do update set n = excluded.n, u = excluded.u"
                    )
                }
            };
            works.push(sql(text));
            works.push(Work::Think(w.rng.range(0, THINKS_MS)));
        }
        works.push(sql(if w.rng.chance(0.1) { "rollback" } else { "commit" }));
        Plan::Run(works)
    }

    fn read(w: &mut World) -> Plan {
        let think = |w: &mut World| Work::Think(w.rng.range(0, THINKS_MS));
        let mut works = vec![sql("begin isolation level repeatable read"), sql(TABLE_ONLY)];
        works.extend([sql(READS[0]), think(w), sql(READS[1]), sql(INDEXES_ONLY)]);
        for text in &READS[2..] {
            works.extend([sql(*text), think(w)]);
        }
        works.push(sql("commit"));
        Plan::Run(works)
    }

    /// The next change of an index, and how it leaves it.
    fn change(&self, w: &mut World) -> Option<(Doing, Plan)> {
        let at = match self.indexes.iter().position(|s| *s != State::Public) {
            // After the last fault every index ends up made.
            Some(at) if self.healed => at,
            None if self.healed => return None,
            _ => w.rng.range(0, INDEXES.len() as u64) as usize,
        };
        let (name, makes) = INDEXES[at];
        let (after, text) = match self.indexes[at] {
            State::Absent => (State::Public, makes.to_owned()),
            State::Halfway => (State::Absent, format!("drop index concurrently if exists {name}")),
            State::Public if w.rng.chance(0.4) => {
                (State::Public, format!("reindex index concurrently {name}"))
            }
            State::Public => (State::Absent, format!("drop index concurrently {name}")),
        };
        Some((Doing::Change(at, after), Plan::Run(vec![sql(text)])))
    }

    /// What a reader saw.
    fn compare(&mut self, rows: &[Rows]) {
        // The rows of what has some, in the order it was asked.
        let [_, _, table, public, _, by_n, by_u, only_n, _] = rows else { return };
        let sorted = |rows: &Rows| {
            let mut rows = rows.clone();
            rows.sort_unstable();
            rows
        };
        let whole = sorted(table);
        let values = sorted(&table.iter().map(|row| vec![row[1].clone()]).collect());
        for (read, expected) in [(by_n, &whole), (by_u, &whole), (only_n, &values)] {
            let read = sorted(read);
            if read != *expected && self.wrong.is_none() {
                let only = |a: &Rows, b: &Rows| -> Rows {
                    a.iter().filter(|row| !b.contains(row)).cloned().collect()
                };
                self.wrong = Some(format!(
                    "with the indexes {public:?}, the table has {} rows and they give {}; only in the \
                     table {:?}, only in them {:?}",
                    expected.len(),
                    read.len(),
                    only(expected, &read),
                    only(&read, expected),
                ));
            }
        }
        for (at, (name, _)) in INDEXES.iter().enumerate() {
            let there = public.iter().any(|row| row[0].as_deref() == Some(name));
            self.reads[at] += usize::from(there);
        }
        self.audits += usize::from(self.healed && public.len() == INDEXES.len());
    }

    fn failed(&mut self, doing: Doing, why: &Failure) {
        if WRONG.contains(&why.code.as_str()) && self.wrong.is_none() {
            self.wrong = Some(format!("{doing:?} failed: {} {}", why.code, why.message));
        }
        if let Doing::Change(at, _) = doing {
            self.indexes[at] = State::Halfway;
        }
    }
}

impl driver::Script<Plan, Report> for Script {
    fn plan(&mut self, w: &mut World, seat: usize, _: bool) -> Plan {
        let (doing, plan) = if !self.founded {
            if self.is_doing(|d| *d == Doing::Found) {
                return Plan::Tend;
            }
            (Doing::Found, Plan::Found)
        } else if !self.made {
            if self.is_doing(|d| *d == Doing::Make) {
                return Plan::Tend;
            }
            let rows: Vec<String> =
                (1..=ROWS).map(|i| format!("({i}, {}, {i})", i % VALUES)).collect();
            let works = vec![
                sql("create table if not exists t (id int primary key, n int, u int)"),
                sql(format!("insert into t values {} on conflict do nothing", rows.join(", "))),
            ];
            (Doing::Make, Plan::Run(works))
        } else {
            if w.heal_at.is_none() && w.now() >= CALM && !self.healed {
                self.calm();
            }
            let writers = w.now().as_millis() % WRITERS_MS.1 < WRITERS_MS.0;
            let free = !self.is_doing(|d| matches!(d, Doing::Change(..)));
            let changes = free && (self.healed || w.rng.chance(0.5));
            match changes.then(|| self.change(w)).flatten() {
                Some(change) => change,
                // A change waits for every transaction that is older: nobody begins one until they are made.
                None if self.healed && self.indexes != [State::Public; 2] => return Plan::Tend,
                None if self.healed || !writers || w.rng.chance(0.4) => {
                    (Doing::Read, Script::read(w))
                }
                None => (Doing::Write, self.write(w)),
            }
        };
        self.doing.insert(seat, doing);
        plan
    }

    fn aside(&mut self, w: &mut World, seat: usize, changes: &dyn Fn(Oid) -> u64) -> Option<Plan> {
        let told = changes(Oid::INVALID) + changes(DATABASE);
        let (at, seen) = self.tended.get(&seat).copied().unwrap_or_default();
        let due = w.now().saturating_since(at) > Nanos::from_micros(RENEWS.unsigned_abs());
        (self.founded && (due || told != seen)).then(|| {
            self.tended.insert(seat, (w.now(), told));
            Plan::Tend
        })
    }

    fn told(&mut self, w: &mut World, seat: usize, report: Report) {
        let Some(doing) = (match report {
            Report::New | Report::Tended => return,
            _ => self.doing.remove(&seat),
        }) else {
            return;
        };
        let now = w.now();
        let (rows, why) = match report {
            Report::Founded(done) => (Vec::new(), done.err()),
            Report::Ran(rows, why) => (rows, why),
            Report::New | Report::Tended => return,
        };
        if let Some(why) = why {
            let (code, message) = (&why.code, &why.message);
            w.trace.note(now, &format!("{NAME}: session {seat} {doing:?}, {code} {message}"));
            return self.failed(doing, &why);
        }
        w.trace.note(now, &format!("{NAME}: session {seat} {doing:?} done"));
        match doing {
            Doing::Found => self.founded = true,
            Doing::Make => self.made = true,
            Doing::Write => self.writes += 1,
            Doing::Change(at, after) => {
                self.indexes[at] = after;
                self.changes += 1;
            }
            Doing::Read => self.compare(&rows),
        }
    }

    fn ending(&mut self, _: usize) {}

    fn lost(&mut self, seat: usize) {
        self.tended.remove(&seat);
        if let Some(Doing::Change(at, _)) = self.doing.remove(&seat) {
            self.indexes[at] = State::Halfway;
        }
    }
}

/// The workload.
pub struct OnlineDdl {
    driver: Driver<Plan, Report>,
    script: Script,
}

impl OnlineDdl {
    /// The workload over `nodes` nodes of `cores` cores.
    pub fn boxed(nodes: u32, cores: u16) -> Box<dyn Workload> {
        let setup = Setup { cut: CUT, memory: (1 << 20, 16 << 20), stack: 64 << 20, body };
        let driver = Driver::new(nodes, cores, SESSIONS, setup);
        Box::new(OnlineDdl { driver, script: Script::new() })
    }
}

impl Workload for OnlineDdl {
    fn name(&self) -> &'static str {
        NAME
    }

    fn cluster(&self) -> bool {
        true
    }

    fn heals_for(&self, sim_time: Nanos) -> Nanos {
        // Both indexes may have to be dropped and made, and each change waits several times for the others.
        crate::HEAL_PERIOD.max(Nanos(sim_time.0 / 2))
    }

    fn start(&mut self, w: &mut World) {
        self.driver.start(w);
    }

    fn on_client(&mut self, w: &mut World, client: u32) {
        self.driver.on_turn(w, client as usize, &mut self.script);
    }

    fn on_completions(&mut self, w: &mut World, _node: u32, _core: u16, _c: Completions) {
        for (node, core, op, r) in std::mem::take(&mut w.events) {
            self.driver.on_done(w, (node, core), op, r);
        }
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
        self.script.calm();
    }

    fn finish(&mut self, w: &mut World) -> Result<(), Violation> {
        if let Some(detail) = self.driver.failed.take() {
            return Err(Violation::safety(NAME, detail));
        }
        let (now, s) = (w.now(), &mut self.script);
        w.trace.note(
            now,
            &format!(
                "{NAME}: {} writers, {} changes of the indexes, {:?} readers of each one and {} of both at \
                 the end",
                s.writes, s.changes, s.reads, s.audits
            ),
        );
        if let Some(detail) = s.wrong.take() {
            return Err(Violation::safety(NAME, detail));
        }
        if s.due && s.audits == 0 && s.indexes != [State::Public; 2] {
            let detail = format!("the indexes are not there after the last fault: {s:?}");
            return Err(Violation::liveness(NAME, detail));
        }
        Ok(())
    }
}
