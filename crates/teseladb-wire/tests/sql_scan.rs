//! 025 FR-030, FR-021 (T066, T060): the scan of a table of the `sql` command reads the range's published view through
//! the storage's column blocks. A column block becomes arrays without a document decoded; the reader is asked only for
//! the statement's fields; a block without a column the statement needs is read again as its documents; a limit stops
//! the reads; and the filter's common part goes to the reader with the read.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_columns::array::{Array, Int64Array, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Fields};
use teseladb_keys::columns::{ColumnsBuilder, ColumnsView, Pieces};
use teseladb_range::read::ReadConcern;
use teseladb_sql::catalog::TableName;
use teseladb_sql::schema::{Source, SqlSchema};
use teseladb_sql::source::{CollectionSource, TableKind, scan_request};
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::operator::{Inputs, Operator, StatementEnv, Step};
use teseladb_sqlplan::expr::{TableSource, col, lit};
use teseladb_wire::commands::Keep;
use teseladb_wire::commands::sql::scan::{
    ColumnBlock, Part, ReadAsk, SqlPiece, TableRead, TableScan,
};
use teseladb_wire::error::CommandError;

fn source() -> CollectionSource {
    let schema = SqlSchema::new(
        vec![
            Field::new("total", DataType::Int64, true),
            Field::new("country", DataType::Utf8, true),
            Field::new(
                "address",
                DataType::Struct(Fields::from(vec![Field::new("city", DataType::Utf8, true)])),
                true,
            ),
        ],
        Source::Declared,
    );
    CollectionSource::new(
        TableName::new("shop", "orders"),
        Rc::new(schema.table_schema()),
        TableKind::Collection,
    )
}

fn doc(n: i64) -> Document {
    Document::new()
        .with("_id", n)
        .with("total", n)
        .with("country", if n % 2 == 0 { "ES" } else { "FR" })
        .with("address", Document::new().with("city", "Madrid"))
}

fn key(n: i64) -> Vec<u8> {
    vec![b'k', u8::try_from(n).unwrap()]
}

#[derive(Debug)]
struct Block(Vec<u8>);

impl ColumnBlock for Block {
    fn view(&self) -> ColumnsView<'_> {
        ColumnsView::parse(&self.0).unwrap()
    }
}

fn block(from: i64, to: i64) -> SqlPiece {
    block_with(Pieces::default(), from, to)
}

/// A column block that keeps its numbers and its texts as plain buffers, each value read at its place.
fn plain_block(from: i64, to: i64) -> SqlPiece {
    block_with(Pieces { typed: true, ..Pieces::NONE }, from, to)
}

fn block_with(pieces: Pieces, from: i64, to: i64) -> SqlPiece {
    let mut builder = ColumnsBuilder::with_pieces(pieces);
    for n in from..to {
        let bytes = doc(n).to_bytes().unwrap();
        builder.add(RawDoc::from_bytes(&bytes).unwrap());
    }
    let payload = builder.finish().expect("a column block");
    SqlPiece::Columns {
        last: key(to - 1),
        docs: usize::try_from(to - from).unwrap(),
        block: Box::new(Block(payload)),
    }
}

fn row(n: i64) -> SqlPiece {
    SqlPiece::Row { key: key(n), stored: teseladb_keys::stored::encode(doc(n).to_bytes().unwrap()) }
}

/// What a read was asked: its span, its number of documents, the columns, and whether it had a filter to send.
#[derive(Debug, Clone, PartialEq)]
struct Asked {
    span: (Vec<u8>, Vec<u8>),
    examine: usize,
    want: Option<Vec<String>>,
    filtered: bool,
}

/// A reader that answers each read with the next part it was given, and the rows of a span read again as documents.
struct Fake {
    parts: Vec<Part>,
    asked: Rc<RefCell<Vec<Asked>>>,
    again: Option<Vec<i64>>,
}

impl TableRead for Fake {
    fn read(
        &mut self,
        ask: ReadAsk<'_>,
        keep: &mut Keep<'_>,
        _block: &dyn Fn(&dyn teseladb_keys::zone::Zones) -> bool,
    ) -> Result<Part, CommandError> {
        self.asked.borrow_mut().push(Asked {
            span: (ask.span.0.to_vec(), ask.span.1.to_vec()),
            examine: ask.examine,
            want: ask.want.map(|w| w.iter().cloned().collect()),
            filtered: ask.sent.is_some(),
        });
        if self.parts.is_empty()
            && let Some(again) = self.again.take().filter(|_| ask.want.is_none())
        {
            // A block read again as documents: those of its span.
            let rows: Vec<SqlPiece> = again.into_iter().map(row).collect();
            let docs = rows.iter().map(|r| match r {
                SqlPiece::Row { stored, .. } => stored.as_slice(),
                _ => unreachable!(),
            });
            let docs: Vec<&[u8]> = docs.collect();
            let (kept, examined) = (keep(&docs), docs.len());
            let rows = rows.into_iter().enumerate().filter(|(i, _)| (kept >> i) & 1 == 1);
            return Ok(Part { pieces: rows.map(|(_, r)| r).collect(), examined, next: None });
        }
        Ok(if self.parts.is_empty() { Part::default() } else { self.parts.remove(0) })
    }
}

fn run(scan: &mut TableScan) -> Vec<teseladb_columns::array::RecordBatch> {
    let env = StatementEnv::new(0, 0, teseladb_columns::account::MemoryAccount::new(usize::MAX));
    let mut inputs = Inputs::new(0);
    let mut out = Vec::new();
    for _ in 0..100 {
        match scan.step(&mut Budget::unlimited(), &mut inputs, &env) {
            Step::Output(batch) => out.push(batch),
            Step::Done => return out,
            Step::Yield => {}
            other => panic!("unexpected step {other:?}"),
        }
    }
    panic!("the scan did not end");
}

fn scan_of(
    parts: Vec<Part>,
    names: &[&str],
    filters: &[teseladb_sqlplan::expr::Expr],
    limit: Option<usize>,
    again: Option<Vec<i64>>,
) -> (TableScan, Rc<RefCell<Vec<Asked>>>) {
    let source = source();
    let schema = source.schema();
    let projection: Vec<usize> = names.iter().map(|n| schema.index_of(n).unwrap()).collect();
    let request = scan_request(&source, Some(&projection), filters, limit);
    let asked = Rc::new(RefCell::new(Vec::new()));
    let reader: Rc<RefCell<dyn TableRead>> =
        Rc::new(RefCell::new(Fake { parts, asked: Rc::clone(&asked), again }));
    let spans = vec![(Vec::new(), vec![0xff])];
    let scan =
        TableScan::new(reader, schema, &projection, &request, spans, ReadConcern::Local, None)
            .expect("a scan");
    (scan, asked)
}

#[test]
fn a_column_block_becomes_a_batch_without_a_document_decoded_and_only_the_statements_fields_are_asked()
 {
    let (mut scan, asked) = scan_of(
        vec![Part { pieces: vec![block(0, 5)], examined: 5, next: None }],
        &["total", "country"],
        &[],
        None,
        None,
    );
    let batches = run(&mut scan);
    assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 5);
    let totals = batches[0].column(0).as_any().downcast_ref::<Int64Array>().unwrap();
    assert_eq!(totals.iter().collect::<Vec<_>>(), (0..5).map(Some).collect::<Vec<_>>());
    let countries = batches[0].column(1).as_any().downcast_ref::<StringArray>().unwrap();
    assert_eq!(countries.value(1), "FR");
    let stats = scan.stats();
    assert_eq!(stats.documents_decoded(), 0, "a column block decodes no document");
    assert_eq!(stats.column_blocks(), 1);
    let asked = asked.borrow();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].want, Some(vec!["total".to_owned(), "country".to_owned()]));
}

/// The conditions of the statement's filter that compare a column with a literal are asked of the cells of each
/// column block. A block they leave no document of gives no row, and one they leave few of gives those alone; one
/// they leave many of goes to its arrays whole, and the plan's filter rules the others out there.
#[test]
fn a_column_block_gives_only_the_documents_the_filters_conditions_keep() {
    let blocks = || {
        let pieces = vec![plain_block(0, 100), plain_block(100, 200)];
        vec![Part { pieces, examined: 200, next: None }]
    };
    let totals = |scan: &mut TableScan| -> Vec<i64> {
        run(scan)
            .iter()
            .flat_map(|batch| {
                let totals = batch.column(0).as_any().downcast_ref::<Int64Array>().unwrap();
                totals.iter().flatten().collect::<Vec<_>>()
            })
            .collect()
    };
    // One document of two hundred: the first block gives no row and the second gives that one.
    let one = [col("total").eq(lit(150_i64)), col("country").eq(lit("ES"))];
    let (mut scan, _) = scan_of(blocks(), &["total", "country"], &one, None, None);
    assert_eq!(totals(&mut scan), vec![150]);
    assert_eq!(scan.stats().documents_decoded(), 0);
    assert_eq!(scan.stats().column_blocks(), 2);
    // None at all: an odd total is from France.
    let none = [col("total").eq(lit(151_i64)), col("country").eq(lit("ES"))];
    let (mut scan, _) = scan_of(blocks(), &["total", "country"], &none, None, None);
    assert_eq!(totals(&mut scan), Vec::<i64>::new());
    // Half of them: every document of the blocks comes, for the plan's filter to choose.
    let half = [col("country").eq(lit("ES"))];
    let (mut scan, _) = scan_of(blocks(), &["total", "country"], &half, None, None);
    assert_eq!(totals(&mut scan), (0..200).collect::<Vec<_>>());
    // A condition the cells cannot answer rules nothing out.
    let other = [col("total").not_eq(lit(150_i64))];
    let (mut scan, _) = scan_of(blocks(), &["total", "country"], &other, None, None);
    assert_eq!(totals(&mut scan).len(), 200);
    // Texts kept as the elements of a document are found only by walking them all, which costs more than their
    // arrays: such a block comes whole, unless the statement reads none of its texts.
    let walked =
        || vec![Part { pieces: vec![block(0, 100), block(100, 200)], examined: 200, next: None }];
    let (mut scan, _) = scan_of(walked(), &["total", "country"], &one, None, None);
    assert_eq!(totals(&mut scan), (0..200).collect::<Vec<_>>());
    let number = [col("total").eq(lit(150_i64))];
    let (mut scan, _) = scan_of(walked(), &["total"], &number, None, None);
    assert_eq!(totals(&mut scan), vec![150]);
}

/// Asking a filter of the cells of a block costs what it costs whatever the answer. A filter that keeps half the
/// documents of every block is asked of the first blocks and then of one now and again, not of every one: asked
/// of all, it made a scan of ten million rows a quarter slower for nothing.
#[test]
fn a_filter_that_keeps_most_of_every_block_stops_being_asked_of_each() {
    // Forty blocks of five documents each.
    let blocks = || {
        let pieces = (0..40).map(|n| plain_block(n * 5, (n + 1) * 5)).collect();
        vec![Part { pieces, examined: 200, next: None }]
    };
    let rows = |scan: &mut TableScan| run(scan).iter().map(|batch| batch.num_rows()).sum::<usize>();
    // Half of them: every document comes, for the plan's filter to choose, and only the first blocks are asked.
    let half = [col("country").eq(lit("ES"))];
    let (mut scan, _) = scan_of(blocks(), &["total", "country"], &half, None, None);
    assert_eq!(rows(&mut scan), 200);
    assert_eq!(scan.blocks_asked(), 8);
    // One document of two hundred: every block is asked, and only the block that holds it comes.
    let one = [col("total").eq(lit(150_i64))];
    let (mut scan, _) = scan_of(blocks(), &["total", "country"], &one, None, None);
    assert_eq!(rows(&mut scan), 5);
    assert_eq!(scan.blocks_asked(), 40);
}

#[test]
fn the_documents_of_a_part_are_decoded_one_by_one_beside_its_column_blocks() {
    let (mut scan, _) = scan_of(
        vec![Part { pieces: vec![row(0), block(1, 4), row(4)], examined: 5, next: None }],
        &["total"],
        &[],
        None,
        None,
    );
    let batches = run(&mut scan);
    let totals: Vec<Option<i64>> = batches
        .iter()
        .flat_map(|b| {
            b.column(0).as_any().downcast_ref::<Int64Array>().unwrap().iter().collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(totals, (0..5).map(Some).collect::<Vec<_>>());
    assert_eq!((scan.stats().documents_decoded(), scan.stats().column_blocks()), (2, 1));
}

#[test]
fn a_block_without_a_column_the_statement_needs_is_read_again_as_its_documents() {
    // The block was written without nested paths: it keeps no column for `address.city`.
    let (mut scan, asked) = scan_of(
        vec![Part { pieces: vec![block(1, 4)], examined: 3, next: None }],
        &["total", "address"],
        &[],
        None,
        Some(vec![1, 2, 3]),
    );
    let batches = run(&mut scan);
    assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 3);
    assert_eq!((scan.stats().documents_decoded(), scan.stats().column_blocks()), (3, 0));
    let asked = asked.borrow();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert_eq!(asked[1].want, None, "the block's documents are asked whole");
    assert_eq!(asked[1].span, (Vec::new(), [key(3), vec![0]].concat()));
}

#[test]
fn a_limit_without_a_filter_stops_the_reads() {
    let parts = (0..10)
        .map(|n| Part { pieces: vec![row(n)], examined: 1, next: Some([key(n), vec![0]].concat()) })
        .collect();
    let (mut scan, asked) = scan_of(parts, &["total"], &[], Some(2), None);
    let batches = run(&mut scan);
    assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 2);
    let asked = asked.borrow();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(asked.iter().all(|a| a.examine <= 2), "{asked:?}");
}

#[test]
fn the_common_part_of_the_filter_goes_with_the_read() {
    let filter = col("total").gt(lit(2_i64));
    let (mut scan, asked) = scan_of(
        vec![Part { pieces: vec![row(3)], examined: 1, next: None }],
        &["total"],
        &[filter],
        None,
        None,
    );
    let batches = run(&mut scan);
    assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 1);
    assert!(asked.borrow()[0].filtered, "{:?}", asked.borrow());
    let _ = Value::Null;
    let _ = Arc::new(0);
}

/// The zone map of a block in which no version holds any field.
struct NoField;

impl teseladb_keys::zone::Zones for NoField {
    fn field(&self, _name: &str) -> teseladb_keys::zone::Bounds<'_> {
        teseladb_keys::zone::Bounds::Absent
    }
}

/// A reader of one row per part that asks, before each part, whether its block may hold a row of the scan's filter,
/// and keeps the answers.
struct Blocks {
    parts: Vec<Part>,
    kept: Rc<RefCell<Vec<bool>>>,
    sent: Rc<RefCell<Vec<bool>>>,
}

impl TableRead for Blocks {
    fn read(
        &mut self,
        ask: ReadAsk<'_>,
        _keep: &mut Keep<'_>,
        block: &dyn Fn(&dyn teseladb_keys::zone::Zones) -> bool,
    ) -> Result<Part, CommandError> {
        self.kept.borrow_mut().push(block(&NoField));
        self.sent.borrow_mut().push(ask.sent.is_some());
        Ok(if self.parts.is_empty() { Part::default() } else { self.parts.remove(0) })
    }
}

/// 025 FR-052: a dynamic filter that comes while a piece is read narrows the scan from its next part on. The parts
/// read before it took every block; the next ones go to the reader with the filter, and the blocks its zone maps rule
/// out are counted as ruled out.
#[test]
fn a_filter_that_comes_during_the_scan_rules_out_the_blocks_it_reads_after() {
    let parts: Vec<Part> = (0..3)
        .map(|n| Part { pieces: vec![row(n)], examined: 1, next: Some([key(n), vec![0]].concat()) })
        .collect();
    let source = source();
    let schema = source.schema();
    let projection = vec![schema.index_of("total").unwrap()];
    let request = scan_request(&source, Some(&projection), &[], None);
    let (kept, sent) = (Rc::new(RefCell::new(Vec::new())), Rc::new(RefCell::new(Vec::new())));
    let reader: Rc<RefCell<dyn TableRead>> =
        Rc::new(RefCell::new(Blocks { parts, kept: Rc::clone(&kept), sent: Rc::clone(&sent) }));
    let spans = vec![(Vec::new(), vec![0xff])];
    let mut scan =
        TableScan::new(reader, schema, &projection, &request, spans, ReadConcern::Local, None)
            .expect("a scan");
    let env = StatementEnv::new(0, 0, teseladb_columns::account::MemoryAccount::new(usize::MAX));
    let mut inputs = Inputs::new(0);
    // A step of one row: the first part, read without a filter.
    let first = scan.step(&mut Budget::new(1), &mut inputs, &env);
    assert!(matches!(first, Step::Output(_)), "{first:?}");
    assert_eq!((kept.borrow().clone(), sent.borrow().clone()), (vec![true], vec![false]));
    // The filter comes: the build side's keys are 100 and above.
    let bound = Document::new().with("total", Document::new().with("$gte", 100_i64));
    scan.narrow(&bound, None).expect("a query filter");
    let rest = run(&mut scan);
    assert!(rest.iter().all(|b| b.num_rows() <= 2), "{rest:?}");
    let kept = kept.borrow();
    assert!(
        kept.len() >= 3 && kept[1..].iter().all(|k| !k),
        "the blocks after the filter: {kept:?}"
    );
    assert!(sent.borrow()[1..].iter().all(|s| *s), "the reads after the filter carry it");
    assert!(scan.stats().blocks_pruned() >= 2);
    // A query filter that does not parse leaves the scan as it was.
    assert!(
        scan.narrow(&Document::new().with("total", Document::new().with("$nope", 1)), None)
            .is_err()
    );
}
