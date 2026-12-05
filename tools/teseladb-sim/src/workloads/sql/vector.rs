//! The vector family of the `sql` workload (026 FR-060, T162): the nearest rows of a statement that orders by
//! `vec_l2_distance` under a limit, with and without a `WHERE` on a filter field, read through the table's vector index
//! or by the exact order of every row, against the `$vectorSearch` with `exact` that asks for the same rows over the
//! documents at the same mark. Rows at the same distance may come in either order and either of them may take the last
//! places (D-122), so the two answers agree when they have as many rows and the row at each place is at the distance of
//! the other's (`sql_equivalence::compare_nearest`). After them the statement gives, by either plan, the rows without a
//! vector its limit leaves room for (their distance is null and sorts last; the search of the index completes its rows
//! with them, FR-053), which the search never gives. The coordinates are multiples of 1/8 below 50, so that every
//! squared distance is exact in a 32-bit float and the two sides order the rows alike.

use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_columns::array::{
    ArrayRef, FixedSizeListArray, Float32Array, Int64Array, StringArray,
};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_search::definition::VectorDefinition;
use teseladb_search::query::vector_search::VectorQuery;
use teseladb_search::vector_indexer::VectorIndexer;
use teseladb_sqlexec::memory::MemoryCatalogue;
use teseladb_sqlexec::stage::RangeInfo;
use teseladb_sqlplan::expr::logical_plan::vector_search::{VectorIndex, VectorSimilarity};

use crate::checkers::sql_equivalence::{Nearness, compare_nearest};
use crate::world::World;

/// The groups of the filter field.
const GROUPS: [&str; 3] = ["a", "b", "c"];
/// The name of the vector index, of the table and of the `$vectorSearch`.
const INDEX: &str = "by_v";
/// The most rows a statement asks for.
const MAX_K: u64 = 10;
/// Coordinates are drawn below this many eighths.
const EIGHTHS: u64 = 400;

/// A drawn coordinate: a multiple of 1/8 below 50.
fn coordinate(w: &mut World) -> f64 {
    w.rng.range(0, EIGHTHS) as f64 / 8.0
}

/// A collection of drawn documents: `_id`, a group `g` and, in most, a vector `v` of two dimensions.
pub(super) fn documents(w: &mut World) -> Vec<Document> {
    let n = w.rng.range(0, super::MAX_DOCS + 1);
    (0..n)
        .map(|i| {
            let group = GROUPS[w.rng.range(0, GROUPS.len() as u64) as usize];
            let mut d = Document::new().with("_id", i as i64).with("g", group);
            if w.rng.chance(0.9) {
                let v = vec![Value::Double(coordinate(w)), Value::Double(coordinate(w))];
                d.push("v", Value::Array(v));
            }
            d
        })
        .collect()
}

/// The documents after a write that came after the statement's mark: the first and some others have their vector
/// moved. What a fragment reading at a later mark sees.
pub(super) fn later(w: &mut World, before: &[Document]) -> Vec<Document> {
    before
        .iter()
        .enumerate()
        .map(|(i, d)| match i == 0 || w.rng.chance(0.3) {
            true => {
                let v = vec![Value::Double(coordinate(w)), Value::Double(coordinate(w))];
                let mut moved = Document::new();
                for (key, value) in d.iter().filter(|(key, _)| *key != "v") {
                    moved.push(key, value.clone());
                }
                moved.push("v", Value::Array(v));
                moved
            }
            false => d.clone(),
        })
        .collect()
}

/// The vector of document `d`, when it has one.
fn vector_of(d: &Document) -> Option<[f64; 2]> {
    match d.get("v") {
        Some(Value::Array(v)) => match v.as_slice() {
            [Value::Double(x), Value::Double(y)] => Some([*x, *y]),
            _ => None,
        },
        _ => None,
    }
}

/// A drawn statement of the family and the `$vectorSearch` that asks for the same rows.
pub(super) struct Nearest {
    pub(super) sql: String,
    pub(super) search: Document,
    query: [f64; 2],
    group: Option<&'static str>,
    /// The statement's limit.
    k: usize,
    /// Whether the table has its vector index, so that the statement reads through it.
    pub(super) indexed: bool,
}

impl Nearest {
    /// What document `d` is to the statement: its squared distance to the query when it has a vector and passes the
    /// filter.
    pub(super) fn nearness(&self, d: &Document) -> Nearness {
        if let Some(g) = self.group
            && d.get("g") != Some(&Value::from(g))
        {
            return Nearness::Outside;
        }
        match vector_of(d) {
            Some([x, y]) => Nearness::At((x - self.query[0]).powi(2) + (y - self.query[1]).powi(2)),
            None => Nearness::NoVector,
        }
    }
}

/// Draws a statement of the family.
pub(super) fn statement(w: &mut World) -> Nearest {
    let query = [coordinate(w), coordinate(w)];
    let k = w.rng.range(1, MAX_K + 1);
    let group = w.rng.chance(0.5).then(|| GROUPS[w.rng.range(0, GROUPS.len() as u64) as usize]);
    let indexed = w.rng.chance(0.5);
    let condition = group.map_or(String::new(), |g| format!(" WHERE g = '{g}'"));
    let sql = format!(
        "SELECT _id FROM c{condition} ORDER BY vec_l2_distance(v, CAST('[{}, {}]' AS VECTOR(2))) LIMIT {k}",
        query[0], query[1]
    );
    let mut search = Document::new()
        .with("index", INDEX)
        .with("path", "v")
        .with("queryVector", Value::Array(vec![Value::Double(query[0]), Value::Double(query[1])]))
        .with("exact", true)
        .with("limit", k as i64);
    if let Some(g) = group {
        search.push("filter", Document::new().with("g", Document::new().with("$eq", g)));
    }
    Nearest { sql, search, query, group, k: k as usize, indexed }
}

/// The `vectorSearch` index of the documents: `v` by the Euclidean distance, and `g` to filter.
fn definition() -> VectorDefinition {
    let v = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 2)
        .with("similarity", "euclidean");
    let g = Document::new().with("type", "filter").with("path", "g");
    let def =
        Document::new().with("fields", Value::Array(vec![Value::Document(v), Value::Document(g)]));
    VectorDefinition::parse(&def).expect("a vector index")
}

/// The `_id`s the `$vectorSearch` `search` gives over `docs`, nearest first.
pub(super) fn searched(docs: &[Document], search: &Document) -> Result<Vec<i64>, String> {
    let mut index = VectorIndexer::new(definition());
    index.apply(docs.iter().filter_map(|d| match d.get("_id") {
        Some(Value::Int64(id)) => Some((id.to_be_bytes().to_vec(), Some(d.clone()))),
        _ => None,
    }));
    let query = VectorQuery::parse(search).map_err(|e| format!("{search:?}: {e:?}"))?;
    let found = index.search(&query).map_err(|e| format!("{search:?}: {e:?}"))?;
    found
        .into_iter()
        .map(|f| {
            let bytes: [u8; 8] = f.key.as_slice().try_into().map_err(|_| "a key of 8 bytes")?;
            Ok(i64::from_be_bytes(bytes))
        })
        .collect()
}

/// The table's columns.
fn schema() -> SchemaRef {
    let element = Rc::new(Field::new_list_field(DataType::Float32, true));
    Rc::new(Schema::new(vec![
        Field::new("_id", DataType::Int64, false),
        Field::new("g", DataType::Utf8, true),
        Field::new("v", DataType::FixedSizeList(element, 2), true),
    ]))
}

/// The rows of `docs` as a batch of [`schema`].
fn batch(docs: &[Document]) -> Result<RecordBatch, String> {
    let ids = docs.iter().map(|d| match d.get("_id") {
        Some(Value::Int64(id)) => *id,
        _ => 0,
    });
    let groups = docs.iter().map(|d| match d.get("g") {
        Some(Value::String(g)) => Some(g.clone()),
        _ => None,
    });
    let vectors: Vec<Option<[f64; 2]>> = docs.iter().map(vector_of).collect();
    // Coordinates below 50 in eighths are exact in a 32-bit float.
    let values: Vec<f32> =
        vectors.iter().flat_map(|v| v.unwrap_or_default()).map(|x| x as f32).collect();
    let element = Rc::new(Field::new_list_field(DataType::Float32, true));
    let valid: Vec<bool> = vectors.iter().map(Option::is_some).collect();
    let v = FixedSizeListArray::try_new(
        element,
        2,
        Rc::new(Float32Array::from(values)),
        Some(valid.into()),
    )
    .map_err(|error| format!("the vectors: {error}"))?;
    let columns: Vec<ArrayRef> = vec![
        Rc::new(Int64Array::from_iter_values(ids)),
        Rc::new(StringArray::from_iter(groups)),
        Rc::new(v),
    ];
    RecordBatch::try_new(schema(), columns).map_err(|error| format!("a batch: {error}"))
}

/// The catalogue with the collection `c`, each range read by its fragment at the mark the node's fragment path picks,
/// with its vector index when `indexed`.
pub(super) fn catalogue(
    marks: [&[Document]; 2],
    cuts: &[usize],
    indexed: bool,
) -> Result<MemoryCatalogue, String> {
    let mut batches = Vec::new();
    let mut infos = Vec::new();
    let mut from = 0;
    for (index, &to) in cuts.iter().enumerate() {
        let rows = super::fragment_rows(marks, index, from..to.max(from));
        batches.push(batch(rows)?);
        infos.push(RangeInfo { id: index as u64 + 1, node: 0, rows: rows.len() as u64 });
        from = to.max(from);
    }
    let catalogue = MemoryCatalogue::new().with_table("c", schema(), batches, infos);
    Ok(match indexed {
        true => catalogue.with_vector_index(
            "c",
            VectorIndex {
                name: INDEX.into(),
                path: "v".into(),
                similarity: VectorSimilarity::Euclidean,
                filters: vec!["g".into()],
                exact: false,
            },
        ),
        false => catalogue,
    })
}

/// Whether the statement's rows `got` are those of its `$vectorSearch` over the documents `truth` at its mark, followed
/// by as many rows without a vector as its limit leaves room for.
pub(super) fn check(statement: &Nearest, got: &[i64], truth: &[Document]) -> Result<(), String> {
    let want = searched(truth, &statement.search)?;
    let nearness = |id: i64| {
        truth
            .iter()
            .find(|d| d.get("_id") == Some(&Value::Int64(id)))
            .map_or(Nearness::Outside, |d| statement.nearness(d))
    };
    let unvectored = truth.iter().filter(|d| statement.nearness(d) == Nearness::NoVector).count();
    let without = statement.k.saturating_sub(want.len()).min(unvectored);
    compare_nearest(&statement.sql, got, &want, without, nearness)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn doc(id: i64, g: &str, v: [f64; 2]) -> Document {
        let v = Value::Array(vec![Value::Double(v[0]), Value::Double(v[1])]);
        Document::new().with("_id", id).with("g", g).with("v", v)
    }

    #[test]
    fn the_exact_search_gives_the_nearest_vectors_that_pass_the_filter() {
        let docs = vec![
            doc(0, "a", [3.0, 0.0]),
            doc(1, "b", [1.0, 0.0]),
            doc(2, "a", [2.0, 0.0]),
            Document::new().with("_id", 3i64).with("g", "a"),
        ];
        let search = |filter: Option<&str>| {
            let mut s = Document::new()
                .with("index", INDEX)
                .with("path", "v")
                .with("queryVector", Value::Array(vec![Value::Double(0.0), Value::Double(0.0)]))
                .with("exact", true)
                .with("limit", 2i64);
            if let Some(g) = filter {
                s.push("filter", Document::new().with("g", Document::new().with("$eq", g)));
            }
            s
        };
        assert_eq!(searched(&docs, &search(None)), Ok(vec![1, 2]));
        assert_eq!(searched(&docs, &search(Some("a"))), Ok(vec![2, 0]));
    }

    /// The statement read at its mark agrees with its search, through the index and by the exact order; a fragment
    /// that reads its range after a write that moved the nearest vector is caught.
    #[test]
    fn a_fragment_that_reads_a_moved_vector_after_the_mark_is_caught() {
        let before = vec![doc(0, "a", [1.0, 0.0]), doc(1, "b", [2.0, 0.0])];
        let after = vec![doc(0, "a", [40.0, 40.0]), doc(1, "b", [2.0, 0.0])];
        let sql =
            "SELECT _id FROM c ORDER BY vec_l2_distance(v, CAST('[0, 0]' AS VECTOR(2))) LIMIT 1";
        let search = Document::new()
            .with("index", INDEX)
            .with("path", "v")
            .with("queryVector", Value::Array(vec![Value::Double(0.0), Value::Double(0.0)]))
            .with("exact", true)
            .with("limit", 1i64);
        let env = teseladb_sqlexec::operator::StatementEnv::new(
            super::super::EPOCH_MICROS,
            7,
            teseladb_columns::account::MemoryAccount::new(1 << 30),
        );
        for indexed in [false, true] {
            let nearest = Nearest {
                sql: sql.to_owned(),
                search: search.clone(),
                query: [0.0, 0.0],
                group: None,
                k: 1,
                indexed,
            };
            let ids = |catalogue: MemoryCatalogue| {
                let (batches, _) = catalogue.run_in(sql, Some(7), &env).expect("a run");
                let rows = super::super::sql_rows(&batches).expect("rows");
                rows.iter()
                    .map(|r| match r.as_slice() {
                        [super::super::Cell::Int(id)] => *id,
                        other => panic!("{other:?}"),
                    })
                    .collect::<Vec<i64>>()
            };
            let at_mark = catalogue([&before, &before], &[1, 2], indexed).expect("a catalogue");
            assert_eq!(check(&nearest, &ids(at_mark), &before), Ok(()), "indexed {indexed}");
            let stale = catalogue([&after, &before], &[1, 2], indexed).expect("a catalogue");
            let caught = check(&nearest, &ids(stale), &before).expect_err("the moved vector");
            assert!(caught.contains("row 0"), "{caught}");
        }
    }

    /// 026 FR-053: with fewer rows with a vector than the limit, both plans give the rows without one after them.
    #[test]
    fn both_plans_complete_the_limit_with_the_rows_without_a_vector() {
        let unvectored = |id: i64, g: &str| Document::new().with("_id", id).with("g", g);
        let docs = vec![
            doc(0, "a", [1.0, 0.0]),
            unvectored(1, "a"),
            doc(2, "b", [2.0, 0.0]),
            unvectored(3, "b"),
            unvectored(4, "a"),
        ];
        let env = teseladb_sqlexec::operator::StatementEnv::new(
            super::super::EPOCH_MICROS,
            7,
            teseladb_columns::account::MemoryAccount::new(1 << 30),
        );
        for (group, k, rows) in [(None, 4, 4), (Some("a"), 5, 3), (None, 9, 5)] {
            let condition = group.map_or(String::new(), |g| format!(" WHERE g = '{g}'"));
            let sql = format!(
                "SELECT _id FROM c{condition} ORDER BY vec_l2_distance(v, CAST('[0, 0]' AS VECTOR(2))) LIMIT {k}"
            );
            let mut search = Document::new()
                .with("index", INDEX)
                .with("path", "v")
                .with("queryVector", Value::Array(vec![Value::Double(0.0), Value::Double(0.0)]))
                .with("exact", true)
                .with("limit", k as i64);
            if let Some(g) = group {
                search.push("filter", Document::new().with("g", Document::new().with("$eq", g)));
            }
            for indexed in [false, true] {
                let nearest = Nearest {
                    sql: sql.clone(),
                    search: search.clone(),
                    query: [0.0, 0.0],
                    group,
                    k,
                    indexed,
                };
                let catalogue = catalogue([&docs, &docs], &[2, 5], indexed).expect("a catalogue");
                let (batches, _) = catalogue.run_in(&sql, Some(7), &env).expect("a run");
                let got: Vec<i64> = super::super::sql_rows(&batches)
                    .expect("rows")
                    .iter()
                    .map(|r| match r.as_slice() {
                        [super::super::Cell::Int(id)] => *id,
                        other => panic!("{other:?}"),
                    })
                    .collect();
                assert_eq!(got.len(), rows, "{sql}, indexed {indexed}: {got:?}");
                assert_eq!(check(&nearest, &got, &docs), Ok(()), "{sql}, indexed {indexed}");
                let short = check(&nearest, &got[..got.len() - 1], &docs);
                assert!(short.is_err(), "{sql}, indexed {indexed}: a row missing is caught");
            }
        }
    }
}
