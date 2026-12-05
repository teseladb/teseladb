//! The `sql` workload (025 FR-040, FR-088, T082 and T083): each client turn draws a collection at a mark, ranges
//! that cut it, and a statement from the families whose semantics agree
//! with an aggregation's (groups with their sums, counts, extremes and means; the first rows of an order; a filter);
//! the statement runs over its ranges' fragments read at the mark, with steps of a drawn budget, and must give the
//! rows the reference aggregation gives over the documents at the same mark (`sql_equivalence`). The same statement
//! with `random()` and `now()` gives the same rows twice under the same seed, and `now()` is the statement's
//! instant (FR-040).
//!
//! The fragments' reads are modelled here: each turn also draws a write after the statement's mark, and each
//! fragment reads its range at the mark the node's fragment path picks, `teseladb_sqlexec::fragment_mark::
//! fragment_read_mark` (the `SqlFragment` frame carries the statement's). The faulty variant
//! `sql_fragment_other_mark` makes the first fragment read after the write, which `sql_equivalence` catches (T083).
//!
//! Half the turns draw writes in flight instead (`sql_marks`): the statement takes its mark as the node does, from
//! the closed marks of the leaders' views, at a mark the followers serve, or as a `linearizable` statement over leaders
//! whose clocks run ahead, or after a quiet spell longer than the span the views close idle ranges at the clock for
//! after a statement asked (with writes answered and in flight and leaders changed during the spell), and its
//! fragments read the views, the followers or the leaders as the node's functions say. The aggregation runs over
//! what the statement must see. It catches `sql_view_serves_above_closed`, `sql_mark_below_answered_write`,
//! `sql_replica_mark_below_after`, `sql_linearizable_at_coordinator_clock` and `sql_closed_mark_stale_after_idle`.
//! One family of statements orders groups by their `max` under a limit, the shape of a top-k aggregation.
//!
//! A share of the turns draws a statement of the vector family instead ([`vector`], 026 FR-060): the nearest rows by
//! `vec_l2_distance` under a limit, through the table's vector index or by the exact order, against the `$vectorSearch`
//! with `exact` over the documents at the same mark.

mod vector;

use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{ArrayRef, Float64Array, Int64Array, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_exec::reference::Reference;
use teseladb_raftlog::Completions;
use teseladb_sqlexec::fragment_mark::fragment_read_mark;
use teseladb_sqlexec::memory::MemoryCatalogue;
use teseladb_sqlexec::operator::StatementEnv;
use teseladb_sqlexec::stage::RangeInfo;
use teseladb_sqlplan::common::ScalarValue;
use teseladb_types::Nanos;

use crate::checkers::Violation;
use crate::checkers::sql_equivalence::{CHECKER, Cell, compare, mql_rows, sql_rows};
use crate::workloads::{Workload, sql_marks};
use crate::world::{Event, World};

/// Clients drawing statements.
const CLIENTS: u32 = 4;
/// Documents of a drawn collection at most.
const MAX_DOCS: u64 = 60;
/// Ranges a collection is cut into at most.
const MAX_RANGES: u64 = 5;
/// The instant of the first statement, in microseconds since 1970; the simulated time is added to it.
const EPOCH_MICROS: i64 = 1_700_000_000_000_000;
/// The share of turns that draw a statement under writes in flight (`sql_marks`).
const MARKS_SHARE: f64 = 0.5;
/// The share of the other turns that draw a statement of the vector family.
const VECTOR_SHARE: f64 = 0.3;

/// The `sql` workload.
#[derive(Debug, Default)]
pub struct Sql {
    /// Statements checked.
    checked: u64,
    /// Of them, statements checked under writes in flight (`sql_marks`).
    marked: u64,
    /// Of them, statements of the vector family.
    nearest: u64,
    /// The first difference found.
    failed: Option<Violation>,
}

/// A statement and its equivalent aggregation, with the fields of its documents in the order of the columns.
pub(crate) struct Pair {
    pub(crate) sql: String,
    pub(crate) stages: Vec<Document>,
    pub(crate) fields: &'static [&'static str],
}

impl Sql {
    /// A new workload (it runs no cluster: the ranges are cut from the drawn documents).
    pub fn boxed(_nodes: u32, _cores: u16) -> Box<dyn Workload> {
        Box::new(Sql::default())
    }

    fn fail(&mut self, detail: String) {
        if self.failed.is_none() {
            self.failed = Some(Violation::safety(CHECKER, detail));
        }
    }

    fn next_turn(w: &mut World, client: u32) {
        let at = w.now() + Nanos::from_millis(w.rng.range(20, 80));
        w.schedule(at, Event::Client { client });
    }

    /// One turn: a statement against its aggregation at a mark drawn under writes in flight, or a statement against
    /// its aggregation with the reproducibility of the clock and the seed.
    fn turn(&mut self, w: &mut World) {
        if w.rng.chance(MARKS_SHARE) {
            return self.marks_turn(w);
        }
        if w.rng.chance(VECTOR_SHARE) {
            return self.vector_turn(w);
        }
        let before = documents(w);
        // A write after the statement's mark: its fragments must not see it.
        let after = later(w, &before);
        let cuts = ranges(w, before.len());
        let pair = statement(w);
        let seed = w.rng.range(0, u64::MAX);
        let units = [None, Some(1), Some(7), Some(97)][w.rng.range(0, 4) as usize];
        let now = EPOCH_MICROS + (w.now().as_nanos() / 1_000) as i64;
        let env = StatementEnv::new(now, seed, MemoryAccount::new(1 << 30));
        let catalogue = match catalogue([&before, &after], &cuts) {
            Ok(catalogue) => catalogue,
            Err(error) => return self.fail(error),
        };
        self.checked += 1;
        let got = catalogue
            .run_in(&pair.sql, units, &env)
            .map_err(|error| format!("{}: {error}", pair.sql))
            .and_then(|(batches, _)| sql_rows(&batches));
        let want = Reference::new(seed)
            .with_collection("c", before.clone())
            .evaluate("c", &pair.stages)
            .map(|docs| mql_rows(&docs, pair.fields))
            .map_err(|error| format!("{:?}: {error:?}", pair.stages));
        match (got, want) {
            (Ok(got), Ok(want)) => {
                if let Err(detail) = compare(&pair.sql, &got, &want) {
                    return self.fail(detail);
                }
            }
            (got, want) => {
                return self.fail(format!("{}: statement {got:?}, aggregation {want:?}", pair.sql));
            }
        }
        if let Err(detail) = reproducible(&catalogue, &env, units) {
            self.fail(detail);
        }
    }

    /// A turn of the vector family: the nearest rows of the statement, its fragments reading at its mark with a write
    /// after it, must be those of its `$vectorSearch` over the documents at the mark.
    fn vector_turn(&mut self, w: &mut World) {
        let before = vector::documents(w);
        let after = vector::later(w, &before);
        let cuts = ranges(w, before.len());
        let nearest = vector::statement(w);
        let units = [None, Some(1), Some(7), Some(97)][w.rng.range(0, 4) as usize];
        let env = StatementEnv::new(EPOCH_MICROS, 7, MemoryAccount::new(1 << 30));
        let catalogue = match vector::catalogue([&before, &after], &cuts, nearest.indexed) {
            Ok(catalogue) => catalogue,
            Err(error) => return self.fail(error),
        };
        self.checked += 1;
        self.nearest += 1;
        let got = catalogue
            .run_in(&nearest.sql, units, &env)
            .map_err(|error| format!("{}: {error}", nearest.sql))
            .and_then(|(batches, _)| sql_rows(&batches))
            .and_then(|rows| {
                rows.iter()
                    .map(|row| match row.as_slice() {
                        [Cell::Int(id)] => Ok(*id),
                        other => Err(format!("{}: a row {other:?}", nearest.sql)),
                    })
                    .collect::<Result<Vec<i64>, String>>()
            });
        let checked = got.and_then(|got| vector::check(&nearest, &got, &before));
        if let Err(detail) = checked {
            let how = if nearest.indexed { "through the index" } else { "by the exact order" };
            self.fail(format!("{how}: {detail}"));
        }
    }

    /// A turn under writes in flight (`sql_marks`): the statement over what its fragments read at the mark it took
    /// must give the rows of its aggregation over what it must see.
    fn marks_turn(&mut self, w: &mut World) {
        let before = documents(w);
        let cuts = ranges(w, before.len());
        let pair = statement(w);
        let marked = sql_marks::draw(w, &before, &cuts);
        let units = [None, Some(1), Some(7), Some(97)][w.rng.range(0, 4) as usize];
        let now = EPOCH_MICROS + (w.now().as_nanos() / 1_000) as i64;
        let env = StatementEnv::new(now, 7, MemoryAccount::new(1 << 30));
        // Every fragment reads what `sql_marks` says it reads, at the statement's mark or after it alike.
        let catalogue = match catalogue([&marked.read, &marked.read], &cuts) {
            Ok(catalogue) => catalogue,
            Err(error) => return self.fail(error),
        };
        self.checked += 1;
        self.marked += 1;
        let got = catalogue
            .run_in(&pair.sql, units, &env)
            .map_err(|error| format!("{}: {error}", pair.sql))
            .and_then(|(batches, _)| sql_rows(&batches));
        let want = Reference::new(7)
            .with_collection("c", marked.truth.clone())
            .evaluate("c", &pair.stages)
            .map(|docs| mql_rows(&docs, pair.fields))
            .map_err(|error| format!("{:?}: {error:?}", pair.stages));
        let context = format!("{:?} statement at mark {}", marked.kind, marked.mark);
        match (got, want) {
            (Ok(got), Ok(want)) => {
                if let Err(detail) = compare(&pair.sql, &got, &want) {
                    self.fail(format!("{context}: {detail}"));
                }
            }
            (got, want) => {
                self.fail(format!(
                    "{context}: {}: statement {got:?}, aggregation {want:?}",
                    pair.sql
                ));
            }
        }
    }
}

/// A collection of drawn documents: `_id`, a group `g`, a number `n` and, in most, a float `x`.
pub(crate) fn documents(w: &mut World) -> Vec<Document> {
    let n = w.rng.range(0, MAX_DOCS + 1);
    (0..n)
        .map(|i| {
            let group = ["a", "b", "c"][w.rng.range(0, 3) as usize];
            let mut d = Document::new()
                .with("_id", i as i64)
                .with("g", group)
                .with("n", w.rng.range(0, 20) as i64);
            if w.rng.chance(0.8) {
                d.push("x", w.rng.range(0, 1000) as f64 / 8.0);
            }
            d
        })
        .collect()
}

/// The documents after a write that came after the statement's mark: the first and some others have `n` raised by
/// 100. What a fragment reading at a later mark sees.
fn later(w: &mut World, before: &[Document]) -> Vec<Document> {
    before
        .iter()
        .enumerate()
        .map(|(i, d)| {
            if i == 0 || w.rng.chance(0.3) {
                let n = match d.get("n") {
                    Some(Value::Int64(n)) => *n,
                    _ => 0,
                };
                let mut changed = Document::new();
                for (key, value) in d.iter() {
                    changed
                        .push(key, if key == "n" { Value::Int64(n + 100) } else { value.clone() });
                }
                changed
            } else {
                d.clone()
            }
        })
        .collect()
}

/// The places where the documents are cut into ranges, in order, ending with their count.
pub(crate) fn ranges(w: &mut World, docs: usize) -> Vec<usize> {
    let n = w.rng.range(1, MAX_RANGES + 1) as usize;
    let mut marks: Vec<usize> = (1..n).map(|_| w.rng.range(0, docs as u64 + 1) as usize).collect();
    marks.sort_unstable();
    marks.push(docs);
    marks
}

/// A statement from the families where the semantics of the two languages agree, and its aggregation.
pub(crate) fn statement(w: &mut World) -> Pair {
    let stage = |name: &str, v: Value| Document::new().with(name, v);
    let least = w.rng.range(0, 15) as i64;
    let filtered = w.rng.chance(0.5);
    let condition = if filtered { format!(" WHERE n >= {least}") } else { String::new() };
    let mut stages = Vec::new();
    if filtered {
        stages.push(stage(
            "$match",
            Value::Document(Document::new().with("n", Document::new().with("$gte", least))),
        ));
    }
    match w.rng.range(0, 4) {
        0 => {
            let group = Document::new()
                .with("_id", "$g")
                .with("s", Document::new().with("$sum", "$n"))
                .with("c", Document::new().with("$sum", 1i64))
                .with("lo", Document::new().with("$min", "$n"))
                .with("hi", Document::new().with("$max", "$n"))
                .with("av", Document::new().with("$avg", "$n"))
                .with("xl", Document::new().with("$min", "$x"))
                .with("xh", Document::new().with("$max", "$x"));
            stages.push(stage("$group", Value::Document(group)));
            stages.push(stage("$sort", Value::Document(Document::new().with("_id", 1))));
            Pair {
                sql: format!(
                    "SELECT g, sum(n), count(*), min(n), max(n), avg(n), min(x), max(x) FROM c{condition} \
                     GROUP BY g ORDER BY g"
                ),
                stages,
                fields: &["_id", "s", "c", "lo", "hi", "av", "xl", "xh"],
            }
        }
        1 => {
            let limit = w.rng.range(1, 15) as i64;
            stages.push(stage(
                "$sort",
                Value::Document(Document::new().with("n", -1).with("_id", 1)),
            ));
            stages.push(stage("$limit", Value::Int64(limit)));
            Pair {
                sql: format!("SELECT _id, n FROM c{condition} ORDER BY n DESC, _id LIMIT {limit}"),
                stages,
                fields: &["_id", "n"],
            }
        }
        2 => {
            // The first groups by their `max`: a top-k aggregation (lane R7), whose partial halves keep only their
            // candidates when the statement is spread. `_id` is unique, so no two groups tie.
            let limit = w.rng.range(1, 8) as i64;
            let group =
                Document::new().with("_id", "$n").with("m", Document::new().with("$max", "$_id"));
            stages.push(stage("$group", Value::Document(group)));
            stages.push(stage("$sort", Value::Document(Document::new().with("m", -1))));
            stages.push(stage("$limit", Value::Int64(limit)));
            Pair {
                sql: format!(
                    "SELECT n, max(_id) FROM c{condition} GROUP BY n \
                     ORDER BY max(_id) DESC LIMIT {limit}"
                ),
                stages,
                fields: &["_id", "m"],
            }
        }
        _ => {
            stages.push(stage("$sort", Value::Document(Document::new().with("_id", 1))));
            Pair {
                sql: format!("SELECT _id, g, x FROM c{condition} ORDER BY _id"),
                stages,
                fields: &["_id", "g", "x"],
            }
        }
    }
}

/// The schema of the collection as its fragments read it.
pub(crate) fn schema() -> SchemaRef {
    Rc::new(Schema::new(vec![
        Field::new("_id", DataType::Int64, false),
        Field::new("g", DataType::Utf8, true),
        Field::new("n", DataType::Int64, true),
        Field::new("x", DataType::Float64, true),
    ]))
}

/// The rows of `docs` as a batch of [`schema`].
pub(crate) fn batch(docs: &[Document]) -> Result<RecordBatch, String> {
    let int = |d: &Document, key: &str| match d.get(key) {
        Some(Value::Int64(v)) => Some(*v),
        _ => None,
    };
    let columns: Vec<ArrayRef> = vec![
        Rc::new(Int64Array::from_iter_values(docs.iter().map(|d| int(d, "_id").unwrap_or(0)))),
        Rc::new(StringArray::from_iter(docs.iter().map(|d| match d.get("g") {
            Some(Value::String(g)) => Some(g.clone()),
            _ => None,
        }))),
        Rc::new(Int64Array::from_iter(docs.iter().map(|d| int(d, "n")))),
        Rc::new(Float64Array::from_iter(docs.iter().map(|d| match d.get("x") {
            Some(Value::Double(x)) => Some(*x),
            _ => None,
        }))),
    ];
    RecordBatch::try_new(schema(), columns).map_err(|error| format!("a batch: {error}"))
}

/// What the fragment `index` of a range reads: its documents at the mark the node's fragment path picks
/// (`fragment_read_mark`), the statement's (0) or the one after the later write (1).
fn fragment_rows(
    marks: [&[Document]; 2],
    index: usize,
    range: std::ops::Range<usize>,
) -> &[Document] {
    let mark = fragment_read_mark(0_usize, index, |mark| mark + 1);
    &marks[mark.min(1)][range]
}

/// The catalogue with the collection `c`, each range read by its fragment.
fn catalogue(marks: [&[Document]; 2], cuts: &[usize]) -> Result<MemoryCatalogue, String> {
    let mut batches = Vec::new();
    let mut infos = Vec::new();
    let mut from = 0;
    for (index, &to) in cuts.iter().enumerate() {
        let rows = fragment_rows(marks, index, from..to.max(from));
        batches.push(batch(rows)?);
        infos.push(RangeInfo { id: index as u64 + 1, node: 0, rows: rows.len() as u64 });
        from = to.max(from);
    }
    Ok(MemoryCatalogue::new().with_table("c", schema(), batches, infos))
}

/// The same statement with `random()` and `now()` twice under the same seed gives the same rows, and `now()` is the
/// statement's instant.
fn reproducible(
    catalogue: &MemoryCatalogue,
    env: &StatementEnv,
    units: Option<u64>,
) -> Result<(), String> {
    let sql = "SELECT _id, random(), now() FROM c ORDER BY _id";
    let run = || {
        catalogue
            .run_in(sql, units, env)
            .map_err(|error| format!("{sql}: {error}"))
            .and_then(|(batches, _)| sql_rows(&batches).map(|rows| (rows, batches)))
    };
    let (first, batches) = run()?;
    let (second, _) = run()?;
    if first != second {
        return Err(format!("{sql}: two runs with seed {} differ", env.seed()));
    }
    for batch in &batches {
        for row in 0..batch.num_rows() {
            let now = ScalarValue::try_from_array(batch.column(2).as_ref(), row)
                .map_err(|error| format!("{sql}: {error}"))?;
            let micros = match now {
                ScalarValue::TimestampNanosecond(Some(v), _) => v / 1_000,
                ScalarValue::TimestampMicrosecond(Some(v), _) => v,
                other => return Err(format!("{sql}: now() gave {other:?}")),
            };
            if micros != env.now_micros() {
                return Err(format!(
                    "{sql}: now() is {micros}, the statement's instant {}",
                    env.now_micros()
                ));
            }
        }
    }
    Ok(())
}

impl Workload for Sql {
    fn name(&self) -> &'static str {
        "sql"
    }

    fn cluster(&self) -> bool {
        false
    }

    fn start(&mut self, w: &mut World) {
        for client in 0..CLIENTS {
            Self::next_turn(w, client);
        }
    }

    fn on_client(&mut self, w: &mut World, client: u32) {
        if self.failed.is_none() {
            self.turn(w);
        }
        Self::next_turn(w, client);
    }

    fn on_completions(&mut self, _w: &mut World, _node: u32, _core: u16, _c: Completions) {}

    fn on_crash(&mut self, _w: &mut World, _node: u32) {}

    fn on_restart(&mut self, _w: &mut World, _node: u32) -> Result<(), Violation> {
        self.failed.clone().map_or(Ok(()), Err)
    }

    fn on_heal(&mut self, _w: &mut World) {}

    fn finish(&mut self, _w: &mut World) -> Result<(), Violation> {
        if let Some(v) = self.failed.clone() {
            return Err(v);
        }
        if self.checked == 0 {
            return Err(Violation::liveness(CHECKER, "no statement was checked"));
        }
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn statements_agree_with_their_aggregations_at_the_mark() {
        let mut w = World::new(7, 1, 1, false);
        let mut sql = Sql::default();
        for _ in 0..60 {
            sql.turn(&mut w);
        }
        assert_eq!(sql.checked, 60);
        assert!(sql.marked > 10 && sql.marked < 50, "{} under writes in flight", sql.marked);
        assert!(sql.nearest > 3 && sql.nearest < 20, "{} of the vector family", sql.nearest);
        assert_eq!(sql.finish(&mut w), Ok(()));
    }

    #[test]
    fn a_fragment_that_reads_after_the_mark_is_caught() {
        let mut w = World::new(11, 1, 1, false);
        let before = vec![
            Document::new().with("_id", 0i64).with("g", "a").with("n", 1i64),
            Document::new().with("_id", 1i64).with("g", "b").with("n", 2i64),
        ];
        let after = later(&mut w, &before);
        // What the faulty fragment reads: the first range after the write.
        let stale = MemoryCatalogue::new().with_table(
            "c",
            schema(),
            vec![batch(&after[..1]).expect("a batch"), batch(&before[1..]).expect("a batch")],
            vec![RangeInfo { id: 1, node: 0, rows: 1 }, RangeInfo { id: 2, node: 0, rows: 1 }],
        );
        let env = StatementEnv::new(EPOCH_MICROS, 3, MemoryAccount::new(1 << 30));
        let sql = "SELECT g, sum(n), count(*), min(n), max(n), avg(n), min(x), max(x) FROM c GROUP BY g ORDER BY g";
        let (batches, _) = stale.run_in(sql, Some(7), &env).expect("a run");
        let stages = vec![
            Document::new().with(
                "$group",
                Document::new()
                    .with("_id", "$g")
                    .with("s", Document::new().with("$sum", "$n"))
                    .with("c", Document::new().with("$sum", 1i64))
                    .with("lo", Document::new().with("$min", "$n"))
                    .with("hi", Document::new().with("$max", "$n"))
                    .with("av", Document::new().with("$avg", "$n"))
                    .with("xl", Document::new().with("$min", "$x"))
                    .with("xh", Document::new().with("$max", "$x")),
            ),
            Document::new().with("$sort", Document::new().with("_id", 1)),
        ];
        let want =
            Reference::new(3).with_collection("c", before).evaluate("c", &stages).expect("docs");
        let got = sql_rows(&batches).expect("rows");
        let want = mql_rows(&want, &["_id", "s", "c", "lo", "hi", "av", "xl", "xh"]);
        assert!(compare(sql, &got, &want).is_err(), "the stale range must differ");
    }
}
