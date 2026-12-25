//! The statements and their statistics. Each node has a table with those its sessions ran, and whoever reads puts the
//! tables together.

use teseladb_rel_core::usage::{BlockUsage, Usage};
use teseladb_rel_core::{HashMap, Oid};
use teseladb_rel_nodes::pipeline::Launches;
use teseladb_types::{DecodeError, Decoder, Encoder};

/// The score of a statement when it is seen for the first time, and what each run adds.
const SCORE: f64 = 1.0;
/// The middle score of the first tables.
const MEDIAN: f64 = 10.0;
/// What the scores are multiplied by each time some statements leave.
const DECAY: f64 = 0.99;
/// The same for the statements that have not ended for the first time.
const PENDING_DECAY: f64 = 0.5;
/// How many leave at once, in every hundred, and at least.
const LEAVE: (usize, usize) = (5, 10);
/// The format of the bytes.
const FORMAT: u8 = 2;

/// What tells a statement from the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key {
    /// Who ran it.
    pub user: Oid,
    /// Where.
    pub database: Oid,
    /// The identifier of the query.
    pub query: i64,
    /// Whether the client asked for it, and not another statement.
    pub top: bool,
}

/// What is measured of a statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Making its plan.
    Plan,
    /// Running it.
    Run,
}

/// The times of a stage, in milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Times {
    /// How many times it was done.
    pub calls: u64,
    /// The sum of the times.
    pub total: f64,
    /// The shortest one since they were last forgotten.
    pub min: f64,
    /// The longest one.
    pub max: f64,
    /// The mean.
    pub mean: f64,
    /// The sum of the squares of the distances to the mean.
    squares: f64,
}

impl Times {
    /// Adds one, by the method of Welford.
    fn add(&mut self, time: f64) {
        self.calls += 1;
        self.total += time;
        let before = self.mean;
        self.mean += (time - before) / self.calls as f64;
        self.squares += (time - before) * (time - self.mean);
        self.reach(time, time);
    }

    /// Makes the ends reach some others. Both are zero when they were forgotten.
    fn reach(&mut self, min: f64, max: f64) {
        if self.min == 0.0 && self.max == 0.0 {
            (self.min, self.max) = (min, max);
        } else if min != 0.0 || max != 0.0 {
            (self.min, self.max) = (self.min.min(min), self.max.max(max));
        }
    }

    /// The deviation of all of them.
    pub fn deviation(&self) -> f64 {
        if self.calls > 1 { (self.squares / self.calls as f64).sqrt() } else { 0.0 }
    }

    fn join(&mut self, other: &Times) {
        if other.calls == 0 {
            return;
        }
        let (here, there) = (self.calls as f64, other.calls as f64);
        let (all, apart) = (here + there, other.mean - self.mean);
        self.squares += other.squares + apart * apart * here * there / all;
        self.mean += apart * there / all;
        self.calls += other.calls;
        self.total += other.total;
        self.reach(other.min, other.max);
    }
}

/// A run, or the making of a plan.
#[derive(Clone, Copy, Debug, Default)]
pub struct Done {
    /// How long it took, in milliseconds.
    pub time: f64,
    /// The rows it gave or changed.
    pub rows: u64,
    /// What it read and wrote.
    pub usage: Usage,
    /// Its workers.
    pub launches: Launches,
    /// Whether it ran with a plan for any value of its parameters, or one for its values.
    pub generic: Option<bool>,
}

/// The statistics of a statement.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// Its text, with its constants replaced.
    pub text: Box<str>,
    /// How long its plans took.
    pub plans: Times,
    /// How long its runs took.
    pub runs: Times,
    /// The rows.
    pub rows: u64,
    /// What it read and wrote.
    pub usage: Usage,
    /// Its workers.
    pub launches: Launches,
    /// The runs with a plan for any value.
    pub generic: u64,
    /// The runs with a plan for some values.
    pub custom: u64,
    /// When it was first seen, in microseconds since 2000.
    pub since: i64,
    /// When its shortest and longest times were last forgotten.
    pub ends_since: i64,
    score: f64,
}

impl Entry {
    /// Whether nothing of it has ended yet.
    pub fn is_pending(&self) -> bool {
        self.plans.calls + self.runs.calls == 0
    }

    fn launch(&mut self, more: Launches) {
        self.launches.wanted += more.wanted;
        self.launches.launched += more.launched;
    }

    fn join(&mut self, other: &Entry) {
        self.plans.join(&other.plans);
        self.runs.join(&other.runs);
        self.rows += other.rows;
        self.usage = self.usage.plus(other.usage);
        self.launch(other.launches);
        self.generic += other.generic;
        self.custom += other.custom;
        self.since = self.since.min(other.since);
        self.ends_since = self.ends_since.min(other.ends_since);
        self.score += other.score;
    }
}

/// Which statements are forgotten: those of a user, a database and an identifier, each one if it is not 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Which {
    /// The user.
    pub user: Oid,
    /// The database.
    pub database: Oid,
    /// The identifier.
    pub query: i64,
}

impl Which {
    /// Whether a statement is of these.
    pub fn has(&self, key: &Key) -> bool {
        (self.user == Oid(0) || self.user == key.user)
            && (self.database == Oid(0) || self.database == key.database)
            && (self.query == 0 || self.query == key.query)
    }
}

/// What to forget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reset {
    /// Of which statements.
    pub which: Which,
    /// Only their shortest and longest times.
    pub only_ends: bool,
    /// When, in microseconds since 2000.
    pub at: i64,
    /// Whether no statement is left in any table, so that the statistics of the tables start again.
    pub all: bool,
}

/// The statements that a session or a node ran, or those of several nodes together.
#[derive(Clone, Debug, PartialEq)]
pub struct Statements {
    entries: HashMap<Key, Entry>,
    median: f64,
    /// How many times some of them had to leave.
    pub left: u64,
    /// Since when it counts, in microseconds since 2000.
    pub since: i64,
}

// Its numbers come from times and counts: none of them is not a number.
impl Eq for Statements {}

impl Statements {
    /// An empty table, from a moment on.
    pub fn new(since: i64) -> Statements {
        Statements { entries: HashMap::default(), median: MEDIAN, left: 0, since }
    }

    /// The statements, those that have not ended for the first time too.
    pub fn iter(&self) -> impl Iterator<Item = (&Key, &Entry)> {
        self.entries.iter()
    }

    /// Whether it has a statement.
    pub fn has(&self, key: &Key) -> bool {
        self.entries.contains_key(key)
    }

    /// Adds a statement whose first run has not ended, if it is not there, so that its text is kept.
    pub fn expect(&mut self, key: Key, text: impl FnOnce() -> Box<str>, max: usize, now: i64) {
        if !self.has(&key) {
            let score = self.make_room(max).unwrap_or(self.median);
            self.entries.insert(key, Entry::new(text(), score, now));
        }
    }

    /// Adds what a statement did.
    pub fn add(
        &mut self,
        key: Key,
        text: impl FnOnce() -> Box<str>,
        (stage, done): (Stage, &Done),
        max: usize,
        now: i64,
    ) {
        if !self.has(&key) {
            self.make_room(max);
        }
        let entry = self.entries.entry(key).or_insert_with(|| Entry::new(text(), SCORE, now));
        if entry.is_pending() {
            entry.score = SCORE;
        }
        match stage {
            Stage::Plan => entry.plans.add(done.time),
            Stage::Run => entry.runs.add(done.time),
        }
        entry.rows += done.rows;
        entry.usage = entry.usage.plus(done.usage);
        entry.launch(done.launches);
        entry.score += SCORE;
        match done.generic {
            Some(true) => entry.generic += 1,
            Some(false) => entry.custom += 1,
            None => {}
        }
    }

    /// Makes the least used ones leave while it is full. Gives the middle score if some did.
    fn make_room(&mut self, max: usize) -> Option<f64> {
        let mut median = None;
        while self.entries.len() >= max.max(1) {
            for entry in self.entries.values_mut() {
                entry.score *= if entry.is_pending() { PENDING_DECAY } else { DECAY };
            }
            let mut scores: Vec<_> = self.entries.iter().map(|(k, e)| (e.score, *k)).collect();
            scores.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            self.median = scores[scores.len() / 2].0;
            median = Some(self.median);
            let leave = (scores.len() * LEAVE.0 / 100).max(LEAVE.1);
            for (_, key) in scores.iter().take(leave) {
                self.entries.remove(key);
            }
            self.left += 1;
        }
        median
    }

    /// Forgets.
    pub fn reset(&mut self, reset: &Reset) {
        if reset.only_ends {
            let of = self.entries.iter_mut().filter(|(key, _)| reset.which.has(key));
            for (_, entry) in of {
                (entry.plans.min, entry.plans.max) = (0.0, 0.0);
                (entry.runs.min, entry.runs.max) = (0.0, 0.0);
                entry.ends_since = reset.at;
            }
            return;
        }
        self.entries.retain(|key, _| !reset.which.has(key));
        if reset.all {
            (self.left, self.since) = (0, reset.at);
        }
    }

    /// Adds those of another table.
    pub fn join(&mut self, other: Statements) {
        self.left += other.left;
        self.since = self.since.max(other.since);
        for (key, entry) in other.entries {
            match self.entries.get_mut(&key) {
                Some(own) => own.join(&entry),
                None => {
                    self.entries.insert(key, entry);
                }
            }
        }
    }

    /// Adds what a session ran since the last time, with room for no more than `max` statements.
    pub fn absorb(&mut self, ran: Statements, max: usize) {
        for (key, entry) in ran.entries {
            if let Some(own) = self.entries.get_mut(&key) {
                own.join(&entry);
            } else {
                self.make_room(max);
                self.entries.insert(key, entry);
            }
        }
    }

    /// Its bytes, for another node or to keep them while the server is stopped.
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        e.u8(FORMAT).u64(self.median.to_bits()).u64(self.left).i64(self.since);
        e.var(self.entries.len() as u64);
        let mut entries: Vec<_> = self.entries.iter().collect();
        entries.sort_by_key(|(key, _)| **key);
        for (key, entry) in entries {
            e.u32(key.user.0).u32(key.database.0).i64(key.query).bool(key.top).str(&entry.text);
            for t in [&entry.plans, &entry.runs] {
                e.u64(t.calls);
                [t.total, t.min, t.max, t.mean, t.squares].iter().for_each(|n| {
                    e.u64(n.to_bits());
                });
            }
            let usage = numbers(&entry.usage);
            let Launches { wanted, launched } = entry.launches;
            let counts = [entry.rows, entry.generic, entry.custom, wanted, launched];
            counts.iter().chain(&usage).for_each(|n| {
                e.u64(*n);
            });
            e.i64(entry.since).i64(entry.ends_since).u64(entry.score.to_bits());
        }
        e.finish()
    }

    /// Reads what [`Statements::encode`] wrote.
    ///
    /// # Errors
    ///
    /// The bytes are not of a table.
    pub fn decode(bytes: &[u8]) -> Result<Statements, DecodeError> {
        let mut d = Decoder::new(bytes);
        if d.u8()? != FORMAT {
            return Err(DecodeError::InvalidValue { offset: 0 });
        }
        let median = f64::from_bits(d.u64()?);
        let (left, since) = (d.u64()?, d.i64()?);
        let mut entries = HashMap::default();
        for _ in 0..d.var()? {
            let (user, database) = (Oid(d.u32()?), Oid(d.u32()?));
            let key = Key { user, database, query: d.i64()?, top: d.bool()? };
            let text = Box::from(d.str()?);
            let (plans, runs) = (get_times(&mut d)?, get_times(&mut d)?);
            let (rows, generic, custom) = (d.u64()?, d.u64()?, d.u64()?);
            let launches = Launches { wanted: d.u64()?, launched: d.u64()? };
            let usage = get_usage(&mut d)?;
            let (since, ends_since) = (d.i64()?, d.i64()?);
            let score = f64::from_bits(d.u64()?);
            let entry = Entry {
                text,
                plans,
                runs,
                rows,
                usage,
                launches,
                generic,
                custom,
                since,
                ends_since,
                score,
            };
            entries.insert(key, entry);
        }
        d.finish()?;
        Ok(Statements { entries, median, left, since })
    }
}

impl Entry {
    fn new(text: Box<str>, score: f64, now: i64) -> Entry {
        Entry {
            text,
            plans: Times::default(),
            runs: Times::default(),
            rows: 0,
            usage: Usage::default(),
            launches: Launches::default(),
            generic: 0,
            custom: 0,
            since: now,
            ends_since: now,
            score,
        }
    }
}

fn get_times(d: &mut Decoder<'_>) -> Result<Times, DecodeError> {
    let calls = d.u64()?;
    let mut next = || d.u64().map(f64::from_bits);
    let (total, min, max) = (next()?, next()?, next()?);
    Ok(Times { calls, total, min, max, mean: next()?, squares: next()? })
}

fn numbers(usage: &Usage) -> [u64; 22] {
    let block = |b: &BlockUsage| [b.hit, b.read, b.dirtied, b.written, b.read_time, b.write_time];
    let mut out = [0; 22];
    for (i, blocks) in [&usage.shared, &usage.local, &usage.temporary].into_iter().enumerate() {
        out[6 * i..][..6].copy_from_slice(&block(blocks));
    }
    out[18..].copy_from_slice(&[
        usage.log_records,
        usage.log_images,
        usage.log_bytes,
        usage.log_full,
    ]);
    out
}

fn get_usage(d: &mut Decoder<'_>) -> Result<Usage, DecodeError> {
    let mut blocks = || {
        Ok(BlockUsage {
            hit: d.u64()?,
            read: d.u64()?,
            dirtied: d.u64()?,
            written: d.u64()?,
            read_time: d.u64()?,
            write_time: d.u64()?,
        })
    };
    let (shared, local, temporary) = (blocks()?, blocks()?, blocks()?);
    Ok(Usage {
        shared,
        local,
        temporary,
        log_records: d.u64()?,
        log_images: d.u64()?,
        log_bytes: d.u64()?,
        log_full: d.u64()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(query: i64) -> Key {
        Key { user: Oid(10), database: Oid(5), query, top: true }
    }

    fn done(time: f64) -> Done {
        let usage = Usage { log_bytes: 7, ..Usage::default() };
        let launches = Launches { wanted: 2, launched: 1 };
        Done { time, rows: 2, usage, launches, generic: Some(time > 2.0) }
    }

    fn run(table: &mut Statements, query: i64, time: f64) {
        table.add(key(query), || "select $1".into(), (Stage::Run, &done(time)), 100, 50);
    }

    fn get(table: &Statements, query: i64) -> &Entry {
        &table.entries[&key(query)]
    }

    #[test]
    fn the_times_are_summed_up() {
        let mut table = Statements::new(1);
        for time in [2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0] {
            run(&mut table, 1, time);
        }
        let entry = get(&table, 1);
        let t = entry.runs;
        assert_eq!((t.calls, t.total, t.min, t.max, t.mean), (8, 40.0, 2.0, 9.0, 5.0));
        assert!((t.deviation() - 2.0).abs() < 1e-12);
        assert_eq!(
            (entry.rows, entry.generic, entry.custom, entry.usage.log_bytes),
            (16, 7, 1, 56)
        );
        assert_eq!(entry.plans, Times::default());
        assert_eq!(entry.launches, Launches { wanted: 16, launched: 8 });
    }

    #[test]
    fn two_tables_together_are_as_one() {
        let times = [1.5, 2.0, 8.0, 0.25, 3.0];
        let (mut one, mut a, mut b) = (Statements::new(1), Statements::new(1), Statements::new(9));
        for (i, time) in times.into_iter().enumerate() {
            run(&mut one, 1, time);
            run(if i % 2 == 0 { &mut a } else { &mut b }, 1, time);
        }
        run(&mut b, 2, 1.0);
        a.join(b);
        let (one, both) = (get(&one, 1).runs, get(&a, 1).runs);
        assert_eq!((one.calls, one.min, one.max), (both.calls, both.min, both.max));
        assert!((one.deviation() - both.deviation()).abs() < 1e-12);
        assert!((one.mean - both.mean).abs() < 1e-12);
        assert_eq!(get(&a, 1).launches, Launches { wanted: 10, launched: 5 });
        assert_eq!((a.entries.len(), a.since), (2, 9));
    }

    #[test]
    fn the_least_used_leave_when_it_is_full() {
        let mut table = Statements::new(1);
        for query in 0..100 {
            run(&mut table, query, 1.0);
        }
        for query in 10..100 {
            run(&mut table, query, 1.0);
        }
        table.expect(key(1000), || "select $1".into(), 100, 50);
        assert_eq!((table.entries.len(), table.left), (91, 1));
        assert!((10..100).all(|query| table.has(&key(query))));
        // The new one has the middle score, so that it is there when it ends.
        assert!((get(&table, 1000).score - 3.0 * DECAY).abs() < 1e-12);
        assert!(get(&table, 1000).is_pending());
    }

    #[test]
    fn some_can_be_forgotten() {
        let mut table = Statements::new(1);
        (1..5).for_each(|query| run(&mut table, query, 1.0));
        let which = Which { query: 2, ..Which::default() };
        table.reset(&Reset { which, only_ends: true, at: 70, all: false });
        let entry = get(&table, 2);
        assert_eq!(
            (entry.runs.min, entry.runs.max, entry.ends_since, entry.since),
            (0.0, 0.0, 70, 50)
        );
        run(&mut table, 2, 3.0);
        assert_eq!((get(&table, 2).runs.min, get(&table, 2).runs.max), (3.0, 3.0));
        table.reset(&Reset { which, only_ends: false, at: 71, all: false });
        assert_eq!((table.entries.len(), table.since), (3, 1));
        let other = Which { user: Oid(11), ..Which::default() };
        table.reset(&Reset { which: other, only_ends: false, at: 72, all: false });
        assert_eq!(table.entries.len(), 3);
        table.reset(&Reset { which: Which::default(), only_ends: false, at: 73, all: true });
        assert_eq!((table.entries.len(), table.since), (0, 73));
    }

    #[test]
    fn the_bytes_are_of_the_same_table() {
        let mut table = Statements::new(1);
        run(&mut table, -4, 1.25);
        table.expect(key(7), || "select 'ñ'".into(), 100, 50);
        let bytes = table.encode();
        assert_eq!(Statements::decode(&bytes).unwrap(), table);
        for cut in 0..bytes.len() {
            assert!(Statements::decode(&bytes[..cut]).is_err(), "{cut}");
        }
    }
}
