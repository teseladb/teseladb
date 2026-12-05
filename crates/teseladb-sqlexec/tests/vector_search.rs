//! The search of a vector index in the plan of a statement (026 FR-053): the scan of an order by a distance with a
//! limit searches the index of each range, a leaf fragment carries the search to the node of its range, which reads
//! the range through it, and the coordinator merges the top-k of every range. Without an index a range is read whole;
//! the rows are those of the exact order either way. The index of each range is played here by the exact search of
//! its rows.

mod sql;

use std::rc::Rc;

use sql::{env, text_rows};
use teseladb_columns::array::{
    ArrayRef, FixedSizeListArray, Float32Array, Int64Array, RecordBatch, StringArray,
};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatchOptions;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::fragment::{FragmentSpec, PartialSpec, VectorSearchSpec};
use teseladb_sqlexec::fragment_expr::node_functions;
use teseladb_sqlexec::fragment_plan::{fragment_operators, read_schema};
use teseladb_sqlexec::leaf::{LeafCut, LeafFactory, instantiate_spread, leaf_cut};
use teseladb_sqlexec::memory::{MemoryCatalogue, Scans};
use teseladb_sqlexec::operator::Operator;
use teseladb_sqlexec::physical_planner::{
    OperatorSpec, PhysicalPlan, ScanFactory, ScanSpec, query_vector,
};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlexec::stage::RangeInfo;
use teseladb_sqlexec::vector_search::{
    ExactSearch, VectorIndexReader, fragment_reader, nearest, ranked, without_distance,
};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::logical_plan::vector_search::{VectorIndex, VectorSimilarity};

const NEAREST: &str =
    "SELECT id FROM docs ORDER BY vec_l2_distance(emb, CAST('[0, 0]' AS VECTOR(2))) LIMIT 3";
const NEAREST_BOOKS: &str = "SELECT id, category FROM docs WHERE category = 'books' \
    ORDER BY emb <-> CAST('[0, 0]' AS VECTOR(2)) LIMIT 2";
const PARTS: usize = 3;

fn vector_type() -> DataType {
    DataType::FixedSizeList(Rc::new(Field::new_list_field(DataType::Float32, true)), 2)
}

/// `docs(id, emb, category)`: twelve rows, the vector of row `i` at distance `i` of the origin, except row 5 without
/// one; the categories alternate.
fn docs() -> (SchemaRef, Vec<RecordBatch>) {
    let schema = Rc::new(Schema::new(vec![
        Field::new("id", DataType::Int64, true),
        Field::new("emb", vector_type(), true),
        Field::new("category", DataType::Utf8, true),
    ]));
    // Ids shuffled against their distance, so that no order of the rows gives the answer.
    let ids: Vec<i64> = vec![7, 3, 11, 0, 9, 5, 1, 10, 4, 8, 2, 6];
    let mut values = Vec::new();
    let mut valid = Vec::new();
    for id in &ids {
        values.extend([*id as f32, 0.0]);
        valid.push(*id != 5);
    }
    let element = Rc::new(Field::new_list_field(DataType::Float32, true));
    let emb = FixedSizeListArray::new(
        element,
        2,
        Rc::new(Float32Array::from(values)),
        Some(valid.into()),
    );
    let categories: Vec<&str> =
        ids.iter().map(|id| if id % 2 == 0 { "books" } else { "music" }).collect();
    let columns: Vec<ArrayRef> =
        vec![Rc::new(Int64Array::from(ids)), Rc::new(emb), Rc::new(StringArray::from(categories))];
    let batch = RecordBatch::try_new(Rc::clone(&schema), columns).expect("a batch");
    (schema, vec![batch])
}

fn by_emb() -> VectorIndex {
    VectorIndex {
        name: "by_emb".into(),
        path: "emb".into(),
        similarity: VectorSimilarity::Euclidean,
        filters: vec!["category".into()],
        exact: false,
    }
}

fn catalogue(indexed: bool, options: ConfigOptions) -> MemoryCatalogue {
    let (schema, batches) = docs();
    let ranges =
        (0..PARTS).map(|i| RangeInfo { id: i as u64 + 1, node: i as u32, rows: 4 }).collect();
    let catalogue = MemoryCatalogue::new().with_table("docs", schema, batches, ranges);
    let catalogue = if indexed { catalogue.with_vector_index("docs", by_emb()) } else { catalogue };
    catalogue.with_options(options)
}

fn indexed() -> MemoryCatalogue {
    catalogue(true, ConfigOptions::default())
}

fn rows(catalogue: &MemoryCatalogue, sql: &str) -> Vec<String> {
    let (batches, _) =
        catalogue.run_in(sql, Some(97), &env()).unwrap_or_else(|e| panic!("{sql}: {e}"));
    text_rows(&batches)
}

fn scans(plan: &PhysicalPlan, out: &mut Vec<ScanSpec>) {
    if let OperatorSpec::Scan(scan) = &plan.op {
        out.push(scan.clone());
    }
    plan.inputs.iter().for_each(|input| scans(input, out));
}

#[test]
fn the_scan_of_an_order_by_the_index_s_distance_searches_the_index_of_each_range() {
    let plan = indexed().physical(NEAREST).expect("planned");
    let mut found = Vec::new();
    scans(&plan, &mut found);
    let [scan] = found.as_slice() else { panic!("one scan in\n{plan}") };
    let search = scan.vector.as_ref().expect("a vector search");
    assert_eq!((search.index.as_str(), search.column.as_str()), ("by_emb", "emb"));
    assert_eq!((search.k, search.candidates, search.exact), (3, 30, false));
    assert_eq!(search.similarity, VectorSimilarity::Euclidean);
    assert_eq!(search.query, vec![0.0, 0.0]);
    assert!(search.prefilter.is_empty());
    assert!(
        plan.to_string()
            .contains("vector by_emb on emb euclidean top 3 of 30 candidates per range"),
        "{plan}"
    );
    // The order and its limit stay over the scan.
    assert!(
        matches!(plan.op, OperatorSpec::Sort { fetch: Some(3), .. })
            || plan.to_string().contains("limit 3"),
        "{plan}"
    );
}

#[test]
fn conditions_on_filter_fields_go_with_the_search_as_its_prefilter() {
    let plan = indexed().physical(NEAREST_BOOKS).expect("planned");
    let mut found = Vec::new();
    scans(&plan, &mut found);
    let search = found[0].vector.as_ref().expect("a vector search");
    assert_eq!(search.prefilter.len(), 1, "{plan}");
    assert!(search.prefilter[0].to_string().contains("books"), "{plan}");
}

#[test]
fn a_statement_that_searches_the_index_gives_the_rows_of_the_exact_order() {
    let mut off = ConfigOptions::default();
    off.set("teseladb.optimizer.vector_index_scan", "false").expect("an option");
    for sql in [NEAREST, NEAREST_BOOKS] {
        let exact = rows(&catalogue(true, off.clone()), sql);
        let unindexed = rows(&catalogue(false, ConfigOptions::default()), sql);
        assert_eq!(rows(&indexed(), sql), exact, "{sql}");
        assert_eq!(exact, unindexed, "{sql}");
    }
    assert_eq!(rows(&indexed(), NEAREST), vec!["0", "1", "2"]);
    assert_eq!(rows(&indexed(), NEAREST_BOOKS), vec!["0|books", "2|books"]);
    // With vector_index_scan off the plan reads the table whole.
    let plan = catalogue(true, off).physical(NEAREST).expect("planned");
    let mut found = Vec::new();
    scans(&plan, &mut found);
    assert!(found.iter().all(|scan| scan.vector.is_none()), "{plan}");
}

/// The rows of table `docs` cut in `parts` ranges, with the columns the fragment `spec` reads.
fn ranges_of(spec: &FragmentSpec, parts: usize) -> Vec<RecordBatch> {
    let schema = read_schema(spec).expect("a schema");
    let (_, batches) = docs();
    let all = &batches[0];
    let rows = all.num_rows();
    (0..parts)
        .map(|part| {
            let (from, to) = (rows * part / parts, rows * (part + 1) / parts);
            let columns = schema
                .fields()
                .iter()
                .map(|field| {
                    all.column_by_name(field.name()).expect("a column").slice(from, to - from)
                })
                .collect();
            let options = RecordBatchOptions::new().with_row_count(Some(to - from));
            RecordBatch::try_new_with_options(Rc::clone(&schema), columns, &options)
                .expect("a range")
        })
        .collect()
}

/// The fragments of each leaf run here, each over one range of the table read through the exact search of its rows.
struct InProcess<'a> {
    catalogue: &'a MemoryCatalogue,
    /// What each fragment sent.
    sent: Vec<usize>,
    cuts: Vec<FragmentSpec>,
}

impl ScanFactory for InProcess<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> Result<Box<dyn Operator>> {
        Scans(self.catalogue).scan(spec)
    }
}

impl LeafFactory for InProcess<'_> {
    fn place(&self, scan: &ScanSpec) -> Option<(String, i64)> {
        Some((format!("db.{}", scan.table.table()), 1))
    }

    fn gather(&mut self, cut: &LeafCut) -> Result<Box<dyn Operator>> {
        let spec = FragmentSpec::decode(&cut.spec.encode()?)?;
        assert_eq!(spec, cut.spec, "a fragment's search travels whole");
        let functions = node_functions();
        let config = Rc::new(ConfigOptions::default());
        let mut batches = Vec::new();
        for range in ranges_of(&spec, PARTS) {
            let mut index = ExactSearch::new(vec![range], &functions, Rc::clone(&config));
            let reader = fragment_reader(
                &spec,
                || panic!("a fragment that searches reads no scan"),
                &mut index,
            )?;
            let (mut root, _) = fragment_operators(&spec, Node::leaf(reader), &functions, &config)?;
            let out = Driver::with_units(&env(), 97).run(&mut root)?;
            self.sent.push(out.iter().map(RecordBatch::num_rows).sum());
            for batch in out {
                let options = RecordBatchOptions::new().with_row_count(Some(batch.num_rows()));
                batches.push(RecordBatch::try_new_with_options(
                    Rc::clone(&cut.schema),
                    batch.columns().to_vec(),
                    &options,
                )?);
            }
        }
        self.cuts.push(spec);
        Ok(Box::new(BatchSource::new(Rc::clone(&cut.schema), batches)))
    }
}

#[test]
fn each_range_s_fragment_searches_its_index_and_the_coordinator_merges_their_top_k() {
    let catalogue = indexed();
    for sql in [NEAREST, NEAREST_BOOKS] {
        let plan = catalogue.physical_in(sql, Some(&env().functions)).expect("planned");
        let mut leaves = InProcess { catalogue: &catalogue, sent: Vec::new(), cuts: Vec::new() };
        let mut root = instantiate_spread(&plan, &mut leaves, 512).expect("spread");
        let batches = Driver::with_units(&env(), 97).run(&mut root).expect("rows");
        assert_eq!(text_rows(&batches), rows(&catalogue, sql), "{sql}");
        let [spec] = leaves.cuts.as_slice() else { panic!("one leaf in\n{plan}") };
        let search = spec.vector.as_ref().expect("the leaf searches");
        assert!(matches!(spec.partial, Some(PartialSpec::TopK { .. })), "{spec:?}");
        assert_eq!(leaves.sent.len(), PARTS);
        let k = usize::try_from(search.k).expect("k");
        assert!(leaves.sent.iter().all(|&sent| sent <= k), "{:?}", leaves.sent);
    }
}

/// The first leaf down the chain of `plan`.
fn leaf_of(plan: &PhysicalPlan, leaves: &InProcess<'_>) -> LeafCut {
    let mut node = plan;
    loop {
        if let Some(cut) = leaf_cut(node, leaves, 512) {
            return cut;
        }
        node = node.inputs.first().expect("a leaf below");
    }
}

#[test]
fn the_leaf_of_an_order_by_distance_carries_the_search_with_its_top_k() {
    let catalogue = indexed();
    let plan = catalogue.physical(NEAREST_BOOKS).expect("planned");
    let leaves = InProcess { catalogue: &catalogue, sent: Vec::new(), cuts: Vec::new() };
    let cut = leaf_of(&plan, &leaves);
    let search = cut.spec.vector.as_ref().expect("a search");
    assert_eq!(
        (search.index.as_str(), search.column.as_str(), search.similarity.as_str()),
        ("by_emb", "emb", "euclidean")
    );
    assert_eq!((search.k, search.candidates, search.exact), (2, 20, false));
    assert_eq!(search.query, vec![0.0, 0.0]);
    assert!(search.prefilter.is_some(), "{search:?}");
    // EXPLAIN shows the reader of each fragment as the search.
    let OperatorSpec::Scan(reader) = &cut.operators[0] else { panic!("{:?}", cut.operators) };
    assert!(reader.vector.is_some());
}

#[test]
fn a_fragment_without_a_search_reads_its_scan() {
    let catalogue = catalogue(false, ConfigOptions::default());
    let plan = catalogue.physical(NEAREST).expect("planned");
    let leaves = InProcess { catalogue: &catalogue, sent: Vec::new(), cuts: Vec::new() };
    let cut = leaf_of(&plan, &leaves);
    assert!(cut.spec.vector.is_none());
    struct Never;
    impl VectorIndexReader for Never {
        fn search(&mut self, _: &FragmentSpec, _: &VectorSearchSpec) -> Result<Box<dyn Operator>> {
            panic!("no search")
        }
    }
    let schema = read_schema(&cut.spec).expect("a schema");
    let reader = fragment_reader(
        &cut.spec,
        || Ok(Box::new(BatchSource::new(schema, Vec::new()))),
        &mut Never,
    );
    assert!(reader.is_ok());
}

#[test]
fn a_search_that_is_not_valid_does_not_travel() {
    let catalogue = indexed();
    let plan = catalogue.physical(NEAREST).expect("planned");
    let leaves = InProcess { catalogue: &catalogue, sent: Vec::new(), cuts: Vec::new() };
    let cut = leaf_of(&plan, &leaves);
    let good = cut.spec.clone();
    let bad = |change: &dyn Fn(&mut VectorSearchSpec)| {
        let mut spec = good.clone();
        change(spec.vector.as_deref_mut().expect("a search"));
        FragmentSpec::decode(&spec.encode().expect("encoded")).expect_err("refused")
    };
    bad(&|s| s.similarity = "manhattan".into());
    bad(&|s| s.k = 0);
    bad(&|s| s.candidates = s.k - 1);
    bad(&|s| s.query = vec![f32::NAN, 1.0]);
    bad(&|s| s.query.clear());
    bad(&|s| s.column = "nowhere".into());
}

/// The `id` column of the batches `out`, in order.
fn ids_of(out: &[RecordBatch]) -> Vec<i64> {
    out.iter()
        .flat_map(|batch| {
            batch.column(0).as_any().downcast_ref::<Int64Array>().expect("ids").values().to_vec()
        })
        .collect()
}

#[test]
fn the_exact_search_drops_what_the_prefilter_drops_and_gives_rows_without_a_distance_last() {
    let (schema, batches) = docs();
    let catalogue = indexed();
    let plan = catalogue.physical(NEAREST_BOOKS).expect("planned");
    let mut found = Vec::new();
    scans(&plan, &mut found);
    let search = found[0].vector.as_ref().expect("a search");
    let prefilter = teseladb_sqlexec::physical_expr::conjunction(search.prefilter.iter().cloned());
    // Reading the table's own schema: the scan reads its columns in its own order, here the same.
    assert_eq!(found[0].schema.fields().len(), schema.fields().len(), "{plan}");
    let out = nearest(&batches, &schema, Some(&prefilter), &search.distance, 20).expect("rows");
    assert_eq!(ids_of(&out), vec![0, 2, 4, 6, 8, 10]);
    // Row 5 has no vector: the exact order gives it after every row with a distance, as `NULLS LAST` does.
    let all = nearest(&batches, &schema, None, &search.distance, 20).expect("rows");
    assert_eq!(ids_of(&all), vec![0, 1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 5]);
    let ranked = ranked(&batches, &schema, None, &search.distance, 20).expect("rows");
    assert_eq!(ids_of(&ranked).len(), 11, "the index finds only the rows with a distance");
    let without = without_distance(&batches, &schema, None, &search.distance, 20).expect("rows");
    assert_eq!(ids_of(&without), vec![5]);
    assert!(
        ids_of(&without_distance(&batches, &schema, None, &search.distance, 0).expect("rows"))
            .is_empty()
    );
}

/// The statements whose limit leaves room after the rows with a distance: twelve rows of which one has no vector, and
/// the six of the music category of which one has none.
const ALL_ROWS: &str =
    "SELECT id FROM docs ORDER BY vec_l2_distance(emb, CAST('[0, 0]' AS VECTOR(2))) LIMIT 12";
const MUSIC: &str = "SELECT id FROM docs WHERE category = 'music' \
    ORDER BY vec_l2_distance(emb, CAST('[0, 0]' AS VECTOR(2))) LIMIT 8";

#[test]
fn with_fewer_rows_with_a_distance_than_the_limit_the_search_completes_with_rows_without_one() {
    let mut off = ConfigOptions::default();
    off.set("teseladb.optimizer.vector_index_scan", "false").expect("an option");
    for sql in [ALL_ROWS, MUSIC] {
        let exact = rows(&catalogue(true, off.clone()), sql);
        let plan = indexed().physical(sql).expect("planned");
        let mut found = Vec::new();
        scans(&plan, &mut found);
        assert!(found.iter().any(|scan| scan.vector.is_some()), "{plan}");
        assert_eq!(rows(&indexed(), sql), exact, "{sql}");
        // Through the fragments of every range, each searching its index.
        let catalogue = indexed();
        let plan = catalogue.physical_in(sql, Some(&env().functions)).expect("planned");
        let mut leaves = InProcess { catalogue: &catalogue, sent: Vec::new(), cuts: Vec::new() };
        let mut root = instantiate_spread(&plan, &mut leaves, 512).expect("spread");
        let batches = Driver::with_units(&env(), 97).run(&mut root).expect("rows");
        assert_eq!(text_rows(&batches), exact, "{sql}");
    }
    let all = rows(&indexed(), ALL_ROWS);
    assert_eq!(all.len(), 12);
    assert_eq!(all.last().map(String::as_str), Some("5"));
    assert_eq!(rows(&indexed(), MUSIC), vec!["1", "3", "7", "9", "11", "5"]);
}

#[test]
fn a_query_vector_is_a_list_of_finite_numbers() {
    let list = ScalarValue::List(ScalarValue::new_list_nullable(
        &[ScalarValue::Int64(Some(1)), ScalarValue::Int64(Some(2))],
        &DataType::Int64,
    ));
    assert_eq!(query_vector(&list).expect("a vector"), vec![1.0, 2.0]);
    let with_null = ScalarValue::List(ScalarValue::new_list_nullable(
        &[ScalarValue::Float64(Some(1.0)), ScalarValue::Float64(None)],
        &DataType::Float64,
    ));
    assert!(query_vector(&with_null).is_err());
    assert!(query_vector(&ScalarValue::Int64(Some(1))).is_err());
}
