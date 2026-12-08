//! The search of a vector index by a leaf fragment (026 FR-042, FR-053): the node's [`VectorIndexReader`].
//!
//! A fragment whose scan searches a vector index reads its range as one piece. The node brings its segments of the
//! index up to the fragment's mark, waiting for them as `$vectorSearch` waits (FR-042, no longer than the statement's
//! deadline), and searches the keys of the range among the documents the statement's prefilter keeps, with the
//! candidates the plan gives. It reads the documents it found at the mark, as any piece reads its rows, so a document
//! the index holds in a newer version is read as it was then, and one deleted since is not read; then it keeps the
//! `k` nearest by the exact distance, the order the coordinator merges the ranges in. With fewer than `k` rows with a
//! distance it completes them with rows of the range without one that meet the prefilter, read at the same mark in the
//! order of their keys, as the exact order puts them last (`NULLS LAST`): the plan does not change the result.
//!
//! An index the node can no longer query when the fragment runs (dropped after the statement chose it, or not `READY`
//! on this node) is not searched: the fragment reads its range whole and keeps the `k` nearest by the exact distance,
//! the same rows (F019).

use teseladb_columns::array::{Array, AsArray};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlexec::fragment::VectorSearchSpec;
use teseladb_sqlexec::fragment_expr::physical_of;
use teseladb_sqlexec::physical_expr::PhysicalExpr;
use teseladb_sqlexec::vector_search::{VectorIndexReader, nearest, ranked, without_distance};
use teseladb_wire::commands::search_ops;

use super::*;

/// Searches of vector indexes the leaf fragments of this node made since it started.
static VECTOR_SEARCHES: AtomicU64 = AtomicU64::new(0);

/// The searches of vector indexes the leaf fragments of this node made since it started, one per range searched
/// (`serverStatus.sql.vectorSearches`): a statement that orders by a distance with a limit and reads its ranges whole
/// adds none.
pub fn vector_searches() -> u64 {
    VECTOR_SEARCHES.load(Ordering::Relaxed)
}

/// The node's reader of the vector index of a fragment's range, at the fragment's mark.
pub(super) struct NodeVectorReader<'a> {
    /// The fragment's backend, which gives the search a backend of its own.
    pub(super) node: &'a mut ServerBackend,
    /// The node's sessions, which hold the segments of its search indexes.
    pub(super) shared: &'a teseladb_wire::commands::Shared,
    /// The fragment's functions and their configuration.
    pub(super) tools: (&'a NodeFunctions, &'a Rc<ConfigOptions>),
    /// How the piece is read (its mark, the replica the statement reads) and the statement's deadline, Unix
    /// milliseconds (`u64::MAX`: none).
    pub(super) read: (PieceRead, u64),
}

impl NodeVectorReader<'_> {
    /// A backend that reads at the piece's mark and waits for the index no longer than the statement.
    fn backend(&mut self) -> ServerBackend {
        let mut backend = self.node.fresh();
        let (read, deadline_ms) = self.read;
        read.apply(&mut backend);
        backend.set_deadline((deadline_ms != u64::MAX).then_some(deadline_ms));
        backend
    }

    /// Whether the document of `bytes` meets `prefilter`, over the columns of `schema`: a document that does not decode
    /// or whose condition is not true is left out, as a row the filter drops.
    fn accepts(prefilter: &Rc<dyn PhysicalExpr>, schema: &SchemaRef, bytes: &[u8]) -> bool {
        let mut decoder = BatchDecoder::new(Rc::clone(schema), None);
        if decoder.push_row(bytes).is_err() {
            return false;
        }
        let Ok(batch) = decoder.finish() else { return false };
        let Ok(value) = prefilter.evaluate(&batch).and_then(|v| v.into_array(1)) else {
            return false;
        };
        let mask = value.as_boolean();
        mask.len() == 1 && mask.is_valid(0) && mask.value(0)
    }

    /// The documents of `keys` at the backend's mark, as batches of `schema`: a key without a document at the mark
    /// gives no row.
    fn read_at_mark(
        backend: &mut ServerBackend,
        keys: &[Vec<u8>],
        schema: &SchemaRef,
        table: &(String, String),
    ) -> Result<Vec<RecordBatch>> {
        let mut decoder = BatchDecoder::new(Rc::clone(schema), None);
        for key in keys {
            let mut past = key.clone();
            past.push(0);
            let found = backend.scan(key, &past, 1, ReadConcern::Local).map_err(from_command)?;
            for (_, document) in &found {
                decoder.push_row(document).map_err(|e| SqlError::Execution(e.to_string()))?;
            }
        }
        let batch = decoder.finish().map_err(|e| SqlError::Execution(e.to_string()))?;
        let (database, collection) = table;
        teseladb_wire::commands::sql::scan::count_mismatches(
            database,
            collection,
            decoder.mismatches(),
        );
        Ok(vec![batch])
    }
}

/// The `$vectorSearch` specification of `search`, on the field of its column: its vector, its candidates and `exact`
/// for an index that compares every vector. The limit is the candidates: the fragment keeps the `k` nearest of them by
/// the exact distance once it read them at its mark.
fn index_query(search: &VectorSearchSpec) -> Document {
    let vector: Vec<Value> = search.query.iter().map(|v| Value::Double(f64::from(*v))).collect();
    let spec = Document::new()
        .with("index", search.index.clone())
        .with("path", search.column.clone())
        .with("queryVector", Value::Array(vector))
        .with("limit", search.candidates);
    match search.exact {
        true => spec.with("exact", true),
        false => spec.with("numCandidates", search.candidates),
    }
}

impl VectorIndexReader for NodeVectorReader<'_> {
    fn search(
        &mut self,
        spec: &FragmentSpec,
        search: &VectorSearchSpec,
    ) -> Result<Box<dyn Operator>> {
        let schema = read_schema(spec)?;
        let (functions, config) = self.tools;
        let distance = physical_of(&search.distance, &schema, functions, config)?;
        let prefilter = search
            .prefilter
            .as_ref()
            .map(|prefilter| physical_of(prefilter, &schema, functions, config))
            .transpose()?;
        let k = usize::try_from(search.k)
            .map_err(|_| SqlError::Plan("a vector search with a negative k".into()))?;
        let query = index_query(search);
        let table = table_of(spec);
        let ns = Namespace { db: table.0.clone(), coll: table.1.clone() };
        let span = (spec.scan.start.as_slice(), spec.scan.end.as_slice());
        let accept = |bytes: &[u8]| match &prefilter {
            Some(prefilter) => Self::accepts(prefilter, &schema, bytes),
            None => true,
        };
        let mut backend = self.backend();
        let range = (span, &accept as &dyn Fn(&[u8]) -> bool);
        let searched =
            search_ops::vector_keys_if_ready(&mut backend, self.shared, &ns, &query, range)
                .map_err(from_command)?;
        // The index the statement chose is gone or not `READY` on this node: the range is ranked by the exact
        // distance, which gives the same rows (F019).
        let Some(keys) = searched else {
            let filler =
                Filler { schema: &schema, prefilter: prefilter.as_ref(), distance: &distance };
            let rows = filler.whole(&mut backend, span, &table)?;
            let found = nearest(&rows, &schema, prefilter.as_ref(), &distance, k)?;
            return Ok(Box::new(BatchSource::new(schema, found)));
        };
        VECTOR_SEARCHES.fetch_add(1, Ordering::Relaxed);
        let rows = Self::read_at_mark(&mut backend, &keys, &schema, &table)?;
        let mut found = ranked(&rows, &schema, prefilter.as_ref(), &distance, k)?;
        let short = k.saturating_sub(found.iter().map(RecordBatch::num_rows).sum());
        if short > 0 {
            let filler =
                Filler { schema: &schema, prefilter: prefilter.as_ref(), distance: &distance };
            found.extend(filler.read(&mut backend, span, short, &table)?);
        }
        Ok(Box::new(BatchSource::new(schema, found)))
    }
}

/// The documents of a range read per step while the search completes its `k` with rows without a distance.
const FILL_STEP: usize = 1024;

/// What completes the `k` of a search that found fewer rows with a distance (026 FR-053): the rows of the range without
/// one that meet the prefilter, in the order of their keys, read at the piece's mark, as the exact order gives them
/// after every row with a distance (`NULLS LAST`).
struct Filler<'a> {
    schema: &'a SchemaRef,
    prefilter: Option<&'a Rc<dyn PhysicalExpr>>,
    distance: &'a Rc<dyn PhysicalExpr>,
}

impl Filler<'_> {
    /// At most `wanted` such rows of the keys `span`, read by `backend`; it stops reading once it has them.
    fn read(
        &self,
        backend: &mut ServerBackend,
        span: (&[u8], &[u8]),
        wanted: usize,
        table: &(String, String),
    ) -> Result<Vec<RecordBatch>> {
        let (mut from, end) = (span.0.to_vec(), span.1);
        let mut out = Vec::new();
        let mut left = wanted;
        while left > 0 && from.as_slice() < end {
            let Some((batch, full)) = self.step(backend, &mut from, end, table)? else { break };
            let rows =
                without_distance(&[batch], self.schema, self.prefilter, self.distance, left)?;
            left -= rows.iter().map(RecordBatch::num_rows).sum::<usize>();
            out.extend(rows);
            if !full {
                break;
            }
        }
        Ok(out)
    }

    /// Every document of the keys `span`, read by `backend`: what the exact ranking of a range reads.
    fn whole(
        &self,
        backend: &mut ServerBackend,
        span: (&[u8], &[u8]),
        table: &(String, String),
    ) -> Result<Vec<RecordBatch>> {
        let (mut from, end) = (span.0.to_vec(), span.1);
        let mut out = Vec::new();
        while from.as_slice() < end {
            let Some((batch, full)) = self.step(backend, &mut from, end, table)? else { break };
            out.push(batch);
            if !full {
                break;
            }
        }
        Ok(out)
    }

    /// The next documents from `from` up to `end`, at most [`FILL_STEP`], as one batch, with whether the step was full;
    /// `from` moves past them. `None` when there are no more.
    fn step(
        &self,
        backend: &mut ServerBackend,
        from: &mut Vec<u8>,
        end: &[u8],
        table: &(String, String),
    ) -> Result<Option<(RecordBatch, bool)>> {
        let step = backend.scan(from, end, FILL_STEP, ReadConcern::Local).map_err(from_command)?;
        let Some((last, _)) = step.last() else { return Ok(None) };
        *from = last.clone();
        from.push(0);
        let mut decoder = BatchDecoder::new(Rc::clone(self.schema), None);
        for (_, document) in &step {
            decoder.push_row(document).map_err(|e| SqlError::Execution(e.to_string()))?;
        }
        let batch = decoder.finish().map_err(|e| SqlError::Execution(e.to_string()))?;
        let (database, collection) = table;
        teseladb_wire::commands::sql::scan::count_mismatches(
            database,
            collection,
            decoder.mismatches(),
        );
        Ok(Some((batch, step.len() == FILL_STEP)))
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_sqlexec::fragment::{ExprSpec, Literal};

    use super::*;

    fn search(exact: bool) -> VectorSearchSpec {
        VectorSearchSpec {
            index: "vi".into(),
            column: "emb".into(),
            similarity: "euclidean".into(),
            query: vec![0.5, -1.0],
            k: 3,
            candidates: 30,
            exact,
            distance: ExprSpec::Literal(Literal::Int64(0)),
            prefilter: None,
        }
    }

    #[test]
    fn the_index_is_asked_for_the_candidates_of_the_range_with_its_vector() {
        let query = index_query(&search(false));
        assert_eq!(query.get("index"), Some(&Value::String("vi".into())));
        assert_eq!(query.get("path"), Some(&Value::String("emb".into())));
        let vector = Value::Array(vec![Value::Double(0.5), Value::Double(-1.0)]);
        assert_eq!(query.get("queryVector"), Some(&vector));
        assert_eq!(query.get("limit"), Some(&Value::Int64(30)));
        assert_eq!(query.get("numCandidates"), Some(&Value::Int64(30)));
        assert_eq!(query.get("exact"), None);
        let exact = index_query(&search(true));
        assert_eq!(exact.get("exact"), Some(&Value::Boolean(true)));
        assert_eq!(exact.get("numCandidates"), None, "an exact search takes no candidates");
    }
}
