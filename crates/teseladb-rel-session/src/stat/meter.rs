//! What `/metrics` says of the sessions (039 FR-006, contract `backup-admin.md`): each one counts what it does until it
//! waits for its client, and its node adds it to what the others of the same database did.

use std::collections::BTreeMap;
use std::fmt::Write;

use teseladb_rel_core::{HashMap, Oid, Session, SqlError, states};

use crate::node::{Activity, State, activity};

/// The upper bounds of the buckets of the times, in microseconds, and as `/metrics` writes them.
const BOUNDS: [(i64, &str); 12] = [
    (100, "0.0001"),
    (500, "0.0005"),
    (1_000, "0.001"),
    (2_500, "0.0025"),
    (5_000, "0.005"),
    (10_000, "0.01"),
    (50_000, "0.05"),
    (100_000, "0.1"),
    (500_000, "0.5"),
    (1_000_000, "1"),
    (10_000_000, "10"),
    (60_000_000, "60"),
];
/// How many databases have their name in the metrics.
const NAMED: usize = 100;
/// The name of all the others together.
const OTHER: &str = "other";

/// How many times took how long.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Times {
    /// Those of each bucket, and at the end those of none.
    buckets: [u64; BOUNDS.len() + 1],
    sum: i64,
}

impl Times {
    /// Adds one, in microseconds.
    pub fn add(&mut self, time: i64) {
        let time = time.max(0);
        let place = BOUNDS.iter().position(|(bound, _)| time <= *bound).unwrap_or(BOUNDS.len());
        self.buckets[place] += 1;
        self.sum += time;
    }

    fn join(&mut self, other: &Times) {
        self.buckets.iter_mut().zip(&other.buckets).for_each(|(n, more)| *n += more);
        self.sum += other.sum;
    }

    /// Its series, with `labels` before that of the bucket.
    fn write(&self, out: &mut String, name: &str, labels: &str) {
        let (mut so_far, comma) = (0, if labels.is_empty() { "" } else { "," });
        for (place, n) in self.buckets.iter().enumerate() {
            so_far += n;
            let bound = BOUNDS.get(place).map_or("+Inf", |(_, text)| text);
            let _ = writeln!(out, "{name}_bucket{{{labels}{comma}le=\"{bound}\"}} {so_far}");
        }
        let labels = if labels.is_empty() { String::new() } else { format!("{{{labels}}}") };
        let (whole, rest) = (self.sum / 1_000_000, self.sum % 1_000_000);
        let _ = writeln!(out, "{name}_sum{labels} {whole}.{rest:06}");
        let _ = writeln!(out, "{name}_count{labels} {so_far}");
    }
}

/// What the sessions of a database did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meter {
    /// The statements that ended well, by their command.
    commands: BTreeMap<&'static str, u64>,
    times: Times,
    /// The errors, by the class of their code.
    errors: BTreeMap<String, u64>,
    commits: u64,
    rollbacks: u64,
    /// The errors that ask the client to try again: another transaction was first, or a deadlock.
    again: [u64; 2],
    temporary: u64,
    /// The tokens of the texts that a model embedded.
    embedded: u64,
}

impl Meter {
    fn join(&mut self, other: &Meter) {
        other.commands.iter().for_each(|(c, n)| *self.commands.entry(c).or_default() += n);
        other.errors.iter().for_each(|(c, n)| *self.errors.entry(c.clone()).or_default() += n);
        self.times.join(&other.times);
        self.commits += other.commits;
        self.rollbacks += other.rollbacks;
        self.again.iter_mut().zip(other.again).for_each(|(n, more)| *n += more);
        self.temporary += other.temporary;
        self.embedded += other.embedded;
    }
}

/// The slot of what the session did and its node does not have yet.
#[derive(Default)]
struct Own {
    database: String,
    meter: Meter,
    /// When the last statement ended.
    last: i64,
}

/// The session has its database, which nobody renames while it is there.
pub fn connected(s: &mut Session, name: &str) {
    s.slot::<Own>().database = name.to_owned();
    flush(s);
}

/// A statement ended well.
pub(crate) fn completed(s: &mut Session, command: &'static str) {
    let (now, message) = (s.env().now(), s.env().statement_start());
    let own = s.slot::<Own>();
    // Each of the statements of a message starts when the one before it ends.
    let since = own.last.max(message);
    own.last = now;
    own.meter.times.add(now - since);
    *own.meter.commands.entry(command).or_default() += 1;
}

/// The client was told of an error.
pub(crate) fn failed(s: &mut Session, e: &SqlError) {
    let meter = &mut s.slot::<Own>().meter;
    *meter.errors.entry(e.code.as_str()[..2].to_owned()).or_default() += 1;
    match e.code {
        states::T_R_SERIALIZATION_FAILURE => meter.again[0] += 1,
        states::T_R_DEADLOCK_DETECTED => meter.again[1] += 1,
        _ => {}
    }
}

/// A transaction ended.
pub(super) fn ended(s: &mut Session, commit: bool) {
    let meter = &mut s.slot::<Own>().meter;
    *if commit { &mut meter.commits } else { &mut meter.rollbacks } += 1;
}

/// So many bytes were written to temporary files.
pub(super) fn spilled(s: &mut Session, bytes: u64) {
    s.slot::<Own>().meter.temporary += bytes;
}

/// A model embedded a text of so many tokens.
pub fn embedded(s: &mut Session, tokens: u64) {
    s.slot::<Own>().meter.embedded += tokens;
}

/// Gives the node what the session did.
pub(super) fn flush(s: &mut Session) {
    let own = s.slot::<Own>();
    let meter = std::mem::take(&mut own.meter);
    // One without a database works for the node itself.
    if own.database.is_empty() {
        return;
    }
    let name = own.database.clone();
    activity::note(s, |a| a.meter = Some(Box::new((name, meter))));
}

/// What a node knows of all its sessions since it started.
#[derive(Clone, Debug, Default)]
pub struct Meters {
    databases: BTreeMap<String, Meter>,
    others: Meter,
    names: HashMap<Oid, String>,
    waits: Times,
}

impl Meters {
    /// Adds what a session of the database `oid` did.
    pub(crate) fn add(&mut self, oid: Oid, (name, meter): (String, Meter)) {
        // A name stays once it is given, so that the counters of no series go back.
        let room = self.databases.len() < NAMED && name != OTHER;
        let of = match self.databases.get_mut(&name) {
            Some(of) => of,
            None if room => self.databases.entry(name.clone()).or_default(),
            None => &mut self.others,
        };
        of.join(&meter);
        if self.names.get(&oid) != Some(&name) {
            self.names.insert(oid, name);
        }
    }

    /// Adds a wait for a lock, in milliseconds.
    pub(crate) fn waited(&mut self, ms: u64) {
        self.waits.add(i64::try_from(ms).unwrap_or(i64::MAX / 1000).saturating_mul(1000));
    }

    fn label(&self, oid: Oid) -> &str {
        let name = self.names.get(&oid).map_or("", String::as_str);
        if name.is_empty() || self.databases.contains_key(name) { name } else { OTHER }
    }

    /// The text of `/metrics`, with the sessions there are now.
    pub(crate) fn render<'a>(&self, sessions: impl Iterator<Item = &'a Activity>) -> String {
        let mut open: BTreeMap<(&str, &str), u64> = BTreeMap::new();
        for a in sessions {
            *open.entry((self.label(a.database), state_name(a.state))).or_default() += 1;
        }
        let mut out = String::new();
        head(&mut out, "teseladb_sql_connections", "gauge", "Sessions, by what they do.");
        for ((database, state), n) in open {
            let database = quoted(database);
            let labels = format!("database={database},state=\"{state}\"");
            let _ = writeln!(out, "teseladb_sql_connections{{{labels}}} {n}");
        }
        let named = self.databases.iter().map(|(name, m)| (quoted(name), m));
        let others = (self.others != Meter::default()).then(|| (quoted(OTHER), &self.others));
        let all: Vec<(String, &Meter)> = named.chain(others).collect();
        let all = || all.iter().map(|(name, m)| (name.as_str(), *m));
        let name = "teseladb_sql_statements_total";
        head(&mut out, name, "counter", "Statements that ended well, by their command.");
        for (d, m) in all() {
            for (command, n) in &m.commands {
                let _ = writeln!(out, "{name}{{database={d},command=\"{command}\"}} {n}");
            }
        }
        let name = "teseladb_sql_statement_seconds";
        head(&mut out, name, "histogram", "Time of the statements that ended well.");
        all().for_each(|(d, m)| m.times.write(&mut out, name, &format!("database={d}")));
        let name = "teseladb_sql_errors_total";
        head(&mut out, name, "counter", "Errors, by the class of their code.");
        for (d, m) in all() {
            for (class, n) in &m.errors {
                let _ = writeln!(out, "{name}{{database={d},class=\"{class}\"}} {n}");
            }
        }
        let name = "teseladb_sql_transactions_total";
        head(&mut out, name, "counter", "Transactions that ended.");
        for (d, m) in all() {
            let _ = writeln!(out, "{name}{{database={d},outcome=\"commit\"}} {}", m.commits);
            let _ = writeln!(out, "{name}{{database={d},outcome=\"rollback\"}} {}", m.rollbacks);
        }
        let name = "teseladb_sql_retries_total";
        let help = "Transactions that their client was asked to try again.";
        head(&mut out, name, "counter", help);
        for (place, reason) in ["serialization", "deadlock"].into_iter().enumerate() {
            let n: u64 = all().map(|(_, m)| m.again[place]).sum();
            let _ = writeln!(out, "{name}{{reason=\"{reason}\"}} {n}");
        }
        let name = "teseladb_sql_lock_wait_seconds";
        head(&mut out, name, "histogram", "Time that the sessions waited for a lock.");
        self.waits.write(&mut out, name, "");
        let name = "teseladb_sql_temp_bytes_total";
        head(&mut out, name, "counter", "Bytes written to temporary files.");
        for (d, m) in all() {
            let _ = writeln!(out, "{name}{{database={d}}} {}", m.temporary);
        }
        let name = "teseladb_sql_embedded_tokens_total";
        head(&mut out, name, "counter", "Tokens of the texts that a model embedded.");
        for (d, m) in all() {
            let _ = writeln!(out, "{name}{{database={d}}} {}", m.embedded);
        }
        out
    }
}

fn head(out: &mut String, name: &str, kind: &str, help: &str) {
    let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}");
}

/// A name between quotes: a database may have any character in its own.
fn quoted(name: &str) -> String {
    let name = name.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
    format!("\"{name}\"")
}

/// The states of `pg_stat_activity`.
fn state_name(state: State) -> &'static str {
    match state {
        State::Starting => "starting",
        State::Idle => "idle",
        State::Running => "active",
        State::IdleInTransaction => "idle in transaction",
        State::FastPath => "fastpath function call",
        State::IdleInTransactionAborted => "idle in transaction (aborted)",
        State::Disabled => "disabled",
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn meter(command: &'static str, time: i64) -> Meter {
        let mut m = Meter::default();
        m.commands.insert(command, 1);
        m.times.add(time);
        m.commits = 1;
        m
    }

    fn has(text: &str, line: &str) {
        assert!(text.lines().any(|l| l == line), "{line} in\n{text}");
    }

    #[test]
    fn a_time_is_in_every_bucket_that_reaches_it() {
        let mut times = Times::default();
        [100, 101, 70_000_000, -5].into_iter().for_each(|t| times.add(t));
        let mut out = String::new();
        times.write(&mut out, "t", "a=\"b\"");
        has(&out, "t_bucket{a=\"b\",le=\"0.0001\"} 2");
        has(&out, "t_bucket{a=\"b\",le=\"0.0005\"} 3");
        has(&out, "t_bucket{a=\"b\",le=\"60\"} 3");
        has(&out, "t_bucket{a=\"b\",le=\"+Inf\"} 4");
        has(&out, "t_sum{a=\"b\"} 70.000201");
        has(&out, "t_count{a=\"b\"} 4");
    }

    #[test]
    fn what_the_sessions_of_a_database_did_goes_together() {
        let mut all = Meters::default();
        all.add(Oid(5), ("shop".into(), meter("SELECT", 200)));
        let mut second = meter("SELECT", 900);
        second.errors.insert("23".into(), 2);
        (second.rollbacks, second.again, second.temporary) = (3, [4, 5], 8192);
        second.embedded = 12;
        all.add(Oid(5), ("shop".into(), second));
        all.waited(1500);
        let one = Activity { database: Oid(5), state: State::Idle, ..Activity::default() };
        let text = all.render([&one, &one].into_iter());
        has(&text, "teseladb_sql_connections{database=\"shop\",state=\"idle\"} 2");
        has(&text, "teseladb_sql_statements_total{database=\"shop\",command=\"SELECT\"} 2");
        has(&text, "teseladb_sql_statement_seconds_count{database=\"shop\"} 2");
        has(&text, "teseladb_sql_errors_total{database=\"shop\",class=\"23\"} 2");
        has(&text, "teseladb_sql_transactions_total{database=\"shop\",outcome=\"commit\"} 2");
        has(&text, "teseladb_sql_transactions_total{database=\"shop\",outcome=\"rollback\"} 3");
        has(&text, "teseladb_sql_retries_total{reason=\"serialization\"} 4");
        has(&text, "teseladb_sql_retries_total{reason=\"deadlock\"} 5");
        has(&text, "teseladb_sql_lock_wait_seconds_sum 1.500000");
        has(&text, "teseladb_sql_lock_wait_seconds_bucket{le=\"10\"} 1");
        has(&text, "teseladb_sql_temp_bytes_total{database=\"shop\"} 8192");
        has(&text, "teseladb_sql_embedded_tokens_total{database=\"shop\"} 12");
        assert!(!text.contains(OTHER), "{text}");
    }

    #[test]
    fn a_hundred_databases_have_their_name_and_the_rest_share_one() {
        let mut all = Meters::default();
        for i in 0..NAMED + 3 {
            let oid = Oid(u32::try_from(i).unwrap());
            all.add(oid, (format!("d{i}"), meter("SELECT", 1)));
        }
        all.add(Oid(0), ("d0".into(), meter("SELECT", 1)));
        let last = Activity { database: Oid(102), ..Activity::default() };
        let text = all.render([&last].into_iter());
        has(&text, "teseladb_sql_statements_total{database=\"d0\",command=\"SELECT\"} 2");
        has(&text, "teseladb_sql_statements_total{database=\"other\",command=\"SELECT\"} 3");
        has(&text, "teseladb_sql_connections{database=\"other\",state=\"starting\"} 1");
        assert!(!text.contains("\"d101\""));
    }

    #[test]
    fn no_series_is_written_twice_whatever_the_databases_are_called() {
        let mut all = Meters::default();
        all.add(Oid(1), ("other".into(), meter("SELECT", 1)));
        all.add(Oid(2), ("a\"b\\c\nd".into(), meter("SELECT", 1)));
        for i in 0..NAMED {
            all.add(Oid(9), (format!("d{i}"), meter("SELECT", 1)));
        }
        let text = all.render(std::iter::empty());
        // The one called so, and the last, which had no room.
        has(&text, "teseladb_sql_statements_total{database=\"other\",command=\"SELECT\"} 2");
        has(
            &text,
            "teseladb_sql_statements_total{database=\"a\\\"b\\\\c\\nd\",command=\"SELECT\"} 1",
        );
        let mut series: Vec<_> = text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| l.rsplit_once(' ').unwrap().0)
            .collect();
        let n = series.len();
        series.sort_unstable();
        series.dedup();
        assert_eq!(series.len(), n);
    }
}
