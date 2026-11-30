//! 025 T228 (FR-074, FR-076): the `sql` command with `arrow: true` gives its cursor's batches as the messages of the
//! Arrow stream, made from the statement's batches as they come: the schema's message first, then the messages of each
//! batch, with the types the planner gave the columns (`contracts/schema-catalog.md`: integers of every width,
//! decimals with their precision, timestamps with their zone, dates, Struct, List, Map and Interval) and the unique
//! names of `columns`; a reader of the format reads them without converting anything.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};
use teseladb_columns::array::{Array, AsArray, RecordBatch};
use teseladb_columns::datatypes::{DataType, IntervalUnit, TimeUnit};
use teseladb_columns::ipc::{END_OF_STREAM, StreamItem, StreamReader};
use teseladb_wire::commands::sql::{SqlShape, SqlWant, arrow_bytes};

/// A statement whose columns have every type of the result the planner makes from expressions.
const EVERY_TYPE: &str = "SELECT CAST(1 AS INT) AS n, 2 AS n, CAST(3 AS SMALLINT) AS small, \
    CAST(1.5 AS DECIMAL(10, 2)) AS d, CAST(2.5 AS DOUBLE) AS f, true AS b, 'x' AS u, \
    DATE '2026-11-30' AS dt, now() AS t, named_struct('a', 1, 'b', 'x') AS s, make_array(1, 2, 3) AS l, \
    map(['k'], [1]) AS m, INTERVAL '1 day' AS i";

fn streaming() -> Mem {
    let mut m = Mem::new();
    m.sql_stream_rows = Some(1_024);
    m
}

/// The documents of batch `name` of reply `r`, and its cursor's id.
fn batch_of(r: &Document, name: &str) -> (i64, Vec<Document>) {
    let Value::Document(c) = field(r, "cursor") else { panic!("no cursor: {r:?}") };
    let Value::Int64(id) = field(c, "id") else { panic!("no id: {r:?}") };
    let Value::Array(docs) = field(c, name) else { panic!("no {name}: {r:?}") };
    let docs = docs
        .iter()
        .map(|d| match d {
            Value::Document(d) => d.clone(),
            other => panic!("not a document: {other:?}"),
        })
        .collect();
    (*id, docs)
}

/// The schema and the batches of the messages of `docs`, read as a stream.
fn read(docs: &[Document]) -> (teseladb_columns::datatypes::SchemaRef, Vec<RecordBatch>) {
    let mut reader = StreamReader::default();
    for d in docs {
        reader.push(arrow_bytes(d).unwrap_or_else(|| panic!("not an Arrow document: {d:?}")));
    }
    reader.push(&END_OF_STREAM);
    let mut schema = None;
    let mut batches = Vec::new();
    loop {
        match reader.next_item().expect("a stream that reads") {
            Some(StreamItem::Schema(s)) => schema = Some(s),
            Some(StreamItem::Batch(b)) => batches.push(b),
            Some(StreamItem::End) | None => break,
        }
    }
    (schema.expect("the schema first"), batches)
}

#[test]
fn every_type_of_the_planner_goes_as_its_arrow_type_with_the_unique_names() {
    let mut m = streaming();
    let r = m.run("shop", Document::new().with("sql", EVERY_TYPE).with("arrow", true));
    let (id, docs) = batch_of(&r, "firstBatch");
    assert_eq!(id, 0, "one batch: the cursor ended with it");
    let (schema, batches) = read(&docs);
    let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, ["n", "n_2", "small", "d", "f", "b", "u", "dt", "t", "s", "l", "m", "i"]);
    // The names of `columns` are the schema's.
    let Value::Array(columns) = field(&r, "columns") else { panic!("{r:?}") };
    let announced: Vec<&Value> = columns
        .iter()
        .map(|c| match c {
            Value::Document(c) => field(c, "name"),
            other => panic!("{other:?}"),
        })
        .collect();
    let want: Vec<Value> = names.iter().map(|n| Value::from(*n)).collect();
    assert_eq!(announced, want.iter().collect::<Vec<_>>());

    let ty = |name: &str| schema.field_with_name(name).expect(name).data_type().clone();
    assert_eq!(ty("n"), DataType::Int32);
    assert_eq!(ty("n_2"), DataType::Int64);
    assert_eq!(ty("small"), DataType::Int16);
    assert_eq!(ty("d"), DataType::Decimal128(10, 2));
    assert_eq!(ty("f"), DataType::Float64);
    assert_eq!(ty("b"), DataType::Boolean);
    assert!(matches!(ty("u"), DataType::Utf8 | DataType::Utf8View), "{:?}", ty("u"));
    assert_eq!(ty("dt"), DataType::Date32);
    assert!(matches!(ty("t"), DataType::Timestamp(TimeUnit::Nanosecond, Some(_))), "{:?}", ty("t"));
    assert!(matches!(ty("s"), DataType::Struct(_)), "{:?}", ty("s"));
    assert!(matches!(ty("l"), DataType::List(_) | DataType::LargeList(_)), "{:?}", ty("l"));
    assert!(matches!(ty("m"), DataType::Map(..)), "{:?}", ty("m"));
    assert_eq!(ty("i"), DataType::Interval(IntervalUnit::MonthDayNano));

    // The values, read as the planner made them.
    let rows: usize = batches.iter().map(RecordBatch::num_rows).sum();
    assert_eq!(rows, 1);
    let batch = &batches[0];
    let s = batch.column(schema.index_of("s").unwrap()).as_struct();
    assert_eq!(s.column_names(), ["a", "b"]);
    let l = batch.column(schema.index_of("l").unwrap());
    assert!(!l.is_null(0));
    let d = batch
        .column(schema.index_of("d").unwrap())
        .as_primitive::<teseladb_columns::datatypes::Decimal128Type>();
    assert_eq!(d.value(0), 150, "1.50 with a scale of 2");
}

#[test]
fn the_rows_of_a_long_result_come_a_batch_per_ask_after_the_schema() {
    let mut m = streaming();
    m.sql_stream_rows = Some(2);
    let docs: Vec<Value> = (1..=5)
        .map(|i: i32| Value::Document(doc(&[("_id", Value::from(i)), ("v", Value::from(i))])))
        .collect();
    let r =
        m.run("shop", Document::new().with("insert", "t").with("documents", Value::Array(docs)));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let ask = Document::new()
        .with("sql", "SELECT v FROM t ORDER BY v")
        .with("arrow", true)
        .with("batchSize", 2);
    let (id, first) = batch_of(&m.run("shop", ask), "firstBatch");
    assert_ne!(id, 0);
    // The schema and the messages of the first batch of the statement.
    assert_eq!(first.len(), 2);
    let more =
        Document::new().with("getMore", id).with("collection", "$cmd.sql").with("batchSize", 100);
    let (next_id, rest) = batch_of(&m.run("shop", more), "nextBatch");
    assert_eq!(next_id, 0);
    let all: Vec<Document> = first.into_iter().chain(rest).collect();
    let (_, batches) = read(&all);
    assert_eq!(batches.iter().map(RecordBatch::num_rows).collect::<Vec<_>>(), [2, 2, 1]);
}

#[test]
fn a_batch_past_the_size_of_a_document_goes_in_halves() {
    use teseladb_columns::array::StringArray;
    use teseladb_columns::datatypes::{Field, Schema};
    let schema = std::rc::Rc::new(Schema::new(vec![Field::new("s", DataType::Utf8, false)]));
    let big = "x".repeat(64 * 1024);
    let values = StringArray::from_iter_values((0..256).map(|_| big.as_str()));
    let batch = RecordBatch::try_new(std::rc::Rc::clone(&schema), vec![std::rc::Rc::new(values)])
        .expect("a batch");
    let mut shape = SqlShape::of(&schema);
    let part = shape
        .part(SqlWant { arrow: true, empty: false }, Some(&batch), true)
        .expect("the messages");
    // The schema's message, then the batch of 16 MiB in pieces under the limit of a document.
    assert!(part.documents.len() > 2, "{} documents", part.documents.len());
    for d in &part.documents {
        let n = arrow_bytes(d).map_or(0, <[u8]>::len);
        assert!(n <= teseladb_wire::commands::sql::ARROW_DOCUMENT_BYTES, "{n} bytes");
    }
    let (_, batches) = read(&part.documents);
    assert_eq!(batches.iter().map(RecordBatch::num_rows).sum::<usize>(), 256);
}

/// 025 FR-076: with `parameterTypes: true` the command plans the statement without running it and gives no row and
/// one column per parameter, of the type its plan infers (Null where nothing tells it): what Flight SQL announces
/// of a prepared statement's parameters.
#[test]
fn parameter_types_give_a_column_per_parameter_of_its_inferred_type() {
    let mut m = streaming();
    let docs: Vec<Value> = (1..=3)
        .map(|i: i32| {
            Value::Document(doc(&[
                ("_id", Value::from(i)),
                ("v", Value::from(i)),
                ("s", "x".into()),
            ]))
        })
        .collect();
    let r =
        m.run("shop", Document::new().with("insert", "t").with("documents", Value::Array(docs)));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let ask = Document::new()
        .with("sql", "SELECT v FROM t WHERE v > $1 AND s = $2 AND $3 IS NULL")
        .with(teseladb_wire::commands::sql::PARAMETER_TYPES_FIELD, true)
        .with("arrow", true);
    let r = m.run("shop", ask);
    let (_, docs) = batch_of(&r, "firstBatch");
    let (schema, batches) = read(&docs);
    let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, ["$1", "$2", "$3"]);
    assert!(matches!(schema.field(0).data_type(), DataType::Int32 | DataType::Int64));
    assert!(matches!(schema.field(1).data_type(), DataType::Utf8 | DataType::Utf8View));
    assert_eq!(schema.field(2).data_type(), &DataType::Null, "nothing tells its type");
    assert_eq!(batches.iter().map(RecordBatch::num_rows).sum::<usize>(), 0, "no row: not run");
}
