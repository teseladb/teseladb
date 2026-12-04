//! The pieces of a leaf fragment read off its core: where each piece is read (here, on the reactors, on the fold
//! threads, or away on a replica or the leader), the reader of a piece and the counts, bounds and statistics a
//! piece answers without rows.

use super::*;

impl AwayJob {
    /// Taken by the puller of a free reactor: the piece is read on that reactor in an engine thread of the SQL's
    /// scheduling group (FR-028), which gives way between steps, with batches of the fragment's rows (FR-029), so
    /// the puller goes on to the next piece of the queue at once.
    pub(super) fn on_reactor(self, h: NodeHandle, seed: u64) {
        // The node's `sqlShares` as it is now, as its own fragments take it.
        let shares = driver::group_shares(&params_of(&h), driver::dedicated());
        run_in_background(driver::in_sql_group(shares, move || {
            PIECES_ON_REACTORS.fetch_add(1, Ordering::Relaxed);
            let rows = usize::try_from(self.piece_rows()).unwrap_or(1);
            self.read(ServerBackend::new(h, seed), rows);
        }));
    }

    /// Taken by a fold thread: batches of 8,192 rows when the client set no `sqlBatchRows`, and its number when it set
    /// one (FR-029).
    pub(super) fn on_fold_thread(self, backend: &mut ServerBackend) {
        PIECES_ON_FOLD_THREADS.fetch_add(1, Ordering::Relaxed);
        let client =
            FragmentSpec::decode(&self.piece.spec).ok().and_then(|spec| spec.client_batch_rows);
        let rows = crate::sql::pieces::fold_thread_rows(client);
        let backend = backend.fresh();
        self.read(backend, rows);
    }

    /// The rows of the fragment's batches, from its specification; 1 when it is not one (its read then fails).
    fn piece_rows(&self) -> u32 {
        FragmentSpec::decode(&self.piece.spec).map_or(1, |spec| spec.batch_rows)
    }

    /// Reads the piece at its mark with `backend`, a batch of `rows` rows a step, into its fragment's mailbox.
    pub(super) fn read(self, backend: ServerBackend, rows: usize) {
        let AwayJob { piece, post, stop } = self;
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let (spec, root, schema, env) = match plan_away(&piece, backend, rows) {
            Ok(plan) => plan,
            Err(error) => {
                post.post(piece_failed(piece.number, &error));
                return;
            }
        };
        let units = StepOptions::of(&live_params()).units();
        read_away(
            &piece,
            &spec,
            root,
            schema,
            &env,
            units,
            &|| stop.load(Ordering::Relaxed),
            &mut || wait::yield_if_asked(),
            &mut |out| post.post(out),
        );
    }
}

/// The specification of `piece`'s fragment, the operators that read the piece at its mark with `backend` in batches
/// of `rows` rows, their output schema and the statement's environment.
fn plan_away(
    piece: &AwayPiece,
    mut backend: ServerBackend,
    rows: usize,
) -> Result<(FragmentSpec, Node, SchemaRef, StatementEnv)> {
    let spec = FragmentSpec::decode(&piece.spec)?;
    let (functions, config, env) = statement_tools(&spec, rows)?;
    // As where its fragment runs: at its mark, from the view that applied it, or from this node's replica for a
    // statement whose read preference reads replicas (FR-023, FR-045, T074b).
    let read = PieceRead::of(piece.mark, &spec.statement);
    read.apply(&mut backend);
    let source =
        if read.replica.is_some() { &PIECES_AWAY_ON_REPLICAS } else { &PIECES_AWAY_ON_LEADERS };
    source.fetch_add(1, Ordering::Relaxed);
    if let Some((root, schema)) =
        statistics_piece(&mut backend, &spec, &piece.span, piece.mark, (&functions, &config))
    {
        return Ok((spec, root, schema, env));
    }
    // The dynamic filters known when the piece left its fragment (025 FR-052), and after them the threshold of the
    // piece's own top-k, which the scan of the piece takes at its next step: no filter of its fragment comes here.
    let live: crate::sql_filters::SharedFilters =
        Rc::new(RefCell::new(crate::sql_filters::LiveFilters::with(&piece.filters)));
    let filters = (piece.filters.as_slice(), Some(&live));
    let reader = piece_reader(backend, &spec, &piece.span, filters, rows)?;
    let threshold = Some(crate::sql_filters::threshold_sink(&live));
    let (root, schema) =
        fragment_operators_sending(&spec, Node::leaf(reader), &functions, &config, threshold)?;
    Ok((spec, root, schema, env))
}

/// The reader of `span` of the collection of `spec` with `backend`, at the mark `backend` reads at, a batch of `rows`
/// rows a step (025 FR-052). Its scan evaluates the dynamic filters `filters` that are on its columns
/// ([`DynamicFilter::on_scan`]) where it reads the documents, on their stored bytes, and passes over the blocks whose
/// zone maps fall outside them, which count in `teseladb_sql_blocks_total{kind="pruned"}`; it drops the rows they
/// rule out before the fragment's operators see them. A fragment that reads no column (a `count(*)`) reads the
/// documents alone, as they come. With `live`, the fragment's filters as they come (a piece read where its fragment
/// runs): a filter that comes while the piece is read reaches its scan at its next step, which rules out the blocks
/// left outside it.
pub(super) fn piece_reader(
    mut backend: ServerBackend,
    spec: &FragmentSpec,
    span: &KeySpan,
    (filters, live): (&[DynamicFilter], Option<&crate::sql_filters::SharedFilters>),
    rows: usize,
) -> Result<Box<dyn Operator>> {
    let schema = read_schema(spec)?;
    let table = table_of(spec);
    let statistics = archive_statistics_of(spec, &schema, backend.sql_read_mark().is_some())
        .and_then(|s| match filters.is_empty() {
            true => Some(s),
            false => crate::sql_released::refuse(crate::sql_released::Refused::DynamicFilters),
        });
    if schema.fields().is_empty() {
        // A range whose collection released windows: its local side, then the files the read takes (025 FR-064).
        // No column is read, so no filter rules out a file.
        if let Some(mut plan) = crate::sql_released::archive_plan(&mut backend, spec, span, None)? {
            // A count: the local part from the blocks of the range when they can give it (025 T240).
            let local = statistics
                .as_ref()
                .and_then(|_| plan.local_statistics(&mut backend, span, &schema, rows));
            let read = Box::new(plan.local_count(backend, Rc::clone(&schema), span, rows));
            return Ok(match (local, statistics) {
                // The local part stands as its count; the files' row groups with no local key inside are answered
                // from their statistics, the others read without the keys the local side gives.
                (Some(local), Some(stats)) => plan.statistics_first(local, &schema, stats),
                (_, statistics) => plan.union(read, &schema, None, statistics),
            });
        }
        let (next, end) = (Some(span.start.clone()), span.end.clone());
        return Ok(Box::new(RangeReader { backend, schema, next, end, rows, table }));
    }
    let early: Vec<DynamicFilter> = filters.iter().filter_map(|f| f.on_scan(spec)).collect();
    // Rows that stand for row groups or blocks answered from their statistics are no rows a dynamic filter may drop.
    let statistics = statistics.filter(|_| early.is_empty() && filters.is_empty());
    let prefilter = prefilter_of(&early, &schema);
    {
        use crate::sql_filter_trace::{Step, note};
        let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        match filters.is_empty() {
            true => note(Step::PieceWithoutFilters, 1),
            false => note(Step::PieceWithFilters, 1),
        }
        note(Step::FilterNotOnScan, count(filters.len() - early.len()));
        let unfiltered = early.iter().filter(|f| f.prefilter(&schema).is_none()).count();
        note(Step::NoPrefilter, count(unfiltered));
    }
    // The filters that come later reach the scan only where no row stands for a row group or blocks answered from
    // their statistics: those are no rows a dynamic filter may drop.
    let live = live.filter(|_| statistics.is_none());
    // The filter compares the stored fields by their numbers in the collection's dictionary (003 FR-022).
    let fields = match prefilter.is_some() || live.is_some() {
        true => documents_of(&mut backend, spec).and_then(|((_, id), _)| backend.field_numbers(id)),
        false => None,
    };
    let mut request = ScanRequest {
        fields: schema.fields().iter().map(|field| field.name().clone()).collect(),
        // The column blocks of the piece come whole, under its dynamic filters too: their zone maps rule out the
        // blocks outside them, and `EarlyFiltered` drops the rows of the others they rule out (025 FR-052).
        columns_serve: columns_serve(&schema),
        limit: None,
        prefilter,
        // The fragment's own filter and its dynamic filters, asked of the cells of each column block: the
        // fragment applies them whole to the rows the scan gives.
        cells: cells_of(spec, &early, &schema),
        pipeline: None,
        unpack: None,
    };
    // The files are pruned by the same filter and by the fragment's own (025 FR-067), before any is opened; the rows
    // it lets through are filtered again below and by the fragment's operators.
    let archive_prefilter = {
        let own =
            spec.filter.as_ref().and_then(|f| teseladb_sql::source::fragment_prefilter(&schema, f));
        match (request.prefilter.clone(), own) {
            (Some(a), Some(b)) => {
                Some(Document::new().with("$and", vec![Value::from(a), Value::from(b)]))
            }
            (a, b) => a.or(b),
        }
    };
    let mut archive =
        crate::sql_released::archive_plan(&mut backend, spec, span, archive_prefilter.as_ref())?;
    // `min` and `max` without a filter: the local part from the blocks of the range when they can give them.
    let local_statistics = match (&archive, &statistics, &archive_prefilter) {
        (Some(plan), Some(_), None) => plan.local_statistics(&mut backend, span, &schema, rows),
        _ => None,
    };
    let reader: Rc<RefCell<dyn TableRead>> = match &mut archive {
        Some(plan) => Rc::new(RefCell::new(plan.local_read(backend))),
        None => Rc::new(RefCell::new(BackendRead(backend))),
    };
    let projection: Vec<usize> = (0..schema.fields().len()).collect();
    let spans = vec![(span.start.clone(), span.end.clone())];
    let open = |request: &ScanRequest, fields| {
        let reader = Rc::clone(&reader);
        TableScan::new(
            reader,
            Rc::clone(&schema),
            &projection,
            request,
            spans.clone(),
            ReadConcern::Local,
            fields,
        )
    };
    use crate::sql_filter_trace::{Step, note};
    let scan = match open(&request, fields.clone()) {
        Ok(scan) => {
            if request.prefilter.is_some() {
                note(Step::PrefilterOnScan, 1);
            }
            scan
        }
        // A query filter the stored documents cannot take: the scan reads without it, and the filters drop the rows.
        Err(_) if request.prefilter.is_some() => {
            note(Step::PrefilterRefused, 1);
            request.prefilter = None;
            open(&request, fields.clone()).map_err(from_command)?
        }
        Err(error) => return Err(from_command(error)),
    };
    let table_scan = Rc::new(RefCell::new(scan.of_table(&table.0, &table.1)));
    let scan: Box<dyn Operator> = Box::new(SharedTableScan(Rc::clone(&table_scan)));
    let scan = match (archive, local_statistics, statistics) {
        (Some(plan), Some(local), Some(stats)) => plan.statistics_first(local, &schema, stats),
        (Some(plan), _, statistics) => plan.union(scan, &schema, archive_prefilter, statistics),
        (None, _, _) => scan,
    };
    let live = live.map(|shared| LivePiece {
        seen: shared.borrow().generation(),
        shared: Rc::clone(shared),
        table: table_scan,
        spec: spec.clone(),
        schema: Rc::clone(&schema),
        fields,
    });
    Ok(Box::new(EarlyFiltered { scan, filters: early, live }))
}

/// The conditions a scan of the columns `schema` asks of the cells of its column blocks (025 FR-030): those of the
/// filter of its fragment `spec` and those of the bounds of the dynamic filters `early` on its columns.
fn cells_of(
    spec: &FragmentSpec,
    early: &[DynamicFilter],
    schema: &SchemaRef,
) -> teseladb_sql::source::CellFilter {
    let mut cells = spec
        .filter
        .as_ref()
        .map(|filter| teseladb_sql::source::fragment_cells(schema, filter))
        .unwrap_or_default();
    for filter in early {
        filter.ask_cells(schema, &mut cells);
    }
    cells
}

/// The query filter the dynamic filters `early`, those on the scan's columns, give the documents of a scan whose
/// columns are `schema` ([`DynamicFilter::prefilter`]): their conditions joined by `$and`; `None` when none gives one.
fn prefilter_of(early: &[DynamicFilter], schema: &SchemaRef) -> Option<Document> {
    let mut parts: Vec<Value> =
        early.iter().filter_map(|f| f.prefilter(schema)).map(Value::from).collect();
    match parts.len() {
        0 => None,
        1 => match parts.pop() {
            Some(Value::Document(doc)) => Some(doc),
            _ => None,
        },
        _ => Some(Document::new().with("$and", parts)),
    }
}

/// The scan of a piece read where its fragment runs, shared with the [`LivePiece`] that narrows it when a dynamic
/// filter comes.
#[derive(Debug)]
struct SharedTableScan(Rc<RefCell<TableScan>>);

impl Operator for SharedTableScan {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        self.0.borrow_mut().step(budget, input, env)
    }

    fn schema(&self) -> SchemaRef {
        self.0.borrow().schema()
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "TableScan"
    }

    fn blocks_pruned(&self) -> u64 {
        self.0.borrow().blocks_pruned()
    }
}

/// What a piece read where its fragment runs needs to take the fragment's filters that come while it is read (025
/// FR-052): the shared set and how much of it the piece has, its scan, and what makes their query filter.
#[derive(Debug)]
pub(super) struct LivePiece {
    shared: crate::sql_filters::SharedFilters,
    seen: u64,
    table: Rc<RefCell<TableScan>>,
    spec: FragmentSpec,
    schema: SchemaRef,
    fields: Option<std::sync::Arc<teseladb_keys::fields::FieldNumbers>>,
}

impl LivePiece {
    /// The filters on the scan's columns when the fragment took one since the piece last looked, after narrowing the
    /// scan with their query filter; `None` when the set did not change. A filter only drops rows its join cannot
    /// match, so the rows the scan no longer gives are rows the fragment would drop anyway.
    fn take_new(&mut self) -> Option<Vec<DynamicFilter>> {
        use crate::sql_filter_trace::{Step, note};
        let shared = self.shared.borrow();
        if shared.generation() == self.seen {
            return None;
        }
        self.seen = shared.generation();
        let early: Vec<DynamicFilter> =
            shared.filters().iter().filter_map(|f| f.on_scan(&self.spec)).collect();
        drop(shared);
        note(Step::FilterTakenByRunningPiece, 1);
        if let Some(prefilter) = prefilter_of(&early, &self.schema) {
            match self.table.borrow_mut().narrow(&prefilter, self.fields.clone()) {
                Ok(()) => note(Step::PrefilterOnScan, 1),
                // The scan reads on without it: the fragment's filters drop the rows.
                Err(_) => note(Step::PrefilterRefused, 1),
            }
        }
        // The bounds of the filters are asked of the cells of the column blocks the scan still reads.
        self.table.borrow_mut().ask(cells_of(&self.spec, &early, &self.schema));
        Some(early)
    }
}

/// What the row groups of the released files a fragment of `spec` reads may give from their statistics (025 T240):
/// for a fragment its coordinator lets answer so ([`teseladb_sqlexec::statistics::archive_statistics`]), at a mark,
/// on the leaders; the columns of `schema`, the columns it reads, are those of its `min` and `max`, or none for a
/// count. `None`: every row group the read takes is read.
fn archive_statistics_of(
    spec: &FragmentSpec,
    schema: &SchemaRef,
    at_mark: bool,
) -> Option<teseladb_sql::archive::ArchiveStatistics> {
    use crate::sql_released::{Refused, refuse};
    if !spec.archive {
        return None;
    }
    if !spec.statistics {
        return refuse(Refused::NotLetByCoordinator);
    }
    if !at_mark {
        return refuse(Refused::NoMark);
    }
    if spec.statement.replica.is_some() {
        return refuse(Refused::Replica);
    }
    let Some(shape) = teseladb_sqlexec::statistics::archive_statistics(spec) else {
        return refuse(Refused::Shape);
    };
    let columns = shape.columns();
    let fits = schema.fields().iter().all(|field| columns.contains(field.name()));
    if !fits {
        return refuse(Refused::Columns);
    }
    Some(teseladb_sql::archive::ArchiveStatistics {
        columns,
        ..teseladb_sql::archive::ArchiveStatistics::default()
    })
}

/// Whether column blocks can give every column of `schema`, the columns a fragment reads, as a statement's scan asks
/// for them (`teseladb_sql::source::scan_request`): no whole document, no array and no subdocument (a fragment reads
/// top-level fields by name). A block that still lacks one is read again as its documents.
fn columns_serve(schema: &teseladb_columns::datatypes::Schema) -> bool {
    use teseladb_columns::datatypes::DataType;
    schema.fields().iter().all(|field| {
        field.name() != teseladb_sql::schema::DOC_COLUMN
            && !matches!(field.data_type(), DataType::Struct(_) | DataType::List(_))
    })
}

impl Operator for EarlyFiltered {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        // A filter the fragment took since the last step: the scan reads what it has left under it.
        if let Some(early) = self.live.as_mut().and_then(LivePiece::take_new) {
            self.filters = early;
        }
        match self.scan.step(budget, input, env) {
            Step::Output(batch) => {
                match self.filters.iter().try_fold(batch, |batch, filter| filter.apply(&batch)) {
                    // Every row of the batch ruled out: the scan goes on at the next step.
                    Ok(batch) if batch.num_rows() == 0 => Step::Yield,
                    Ok(batch) => Step::Output(batch),
                    Err(error) => Step::Failed(error),
                }
            }
            other => other,
        }
    }

    fn schema(&self) -> SchemaRef {
        self.scan.schema()
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "RangeScan"
    }

    fn blocks_pruned(&self) -> u64 {
        self.scan.blocks_pruned()
    }

    fn files_pruned(&self) -> u64 {
        self.scan.files_pruned()
    }
}

/// The collection of `spec` and the keys of its documents, from this node's catalogue.
#[expect(
    clippy::type_complexity,
    reason = "the collection's ids and its document span, used together once"
)]
pub(super) fn documents_of(
    backend: &mut ServerBackend,
    spec: &FragmentSpec,
) -> Option<((u32, u32), (Vec<u8>, Vec<u8>))> {
    let (db, coll) = spec.scan.collection.split_once('.')?;
    let ns = Namespace { db: db.to_owned(), coll: coll.to_owned() };
    let entry = backend.collection(&ns).ok()??;
    Some(((entry.tenant, entry.id), teseladb_wire::commands::query::documents_of(&entry)))
}

/// The count of `piece` at `mark` from its range's statistics (025, `teseladb_sqlexec::statistics`): when the
/// coordinator lets the fragment answer so, it only counts its rows, it reads the leaders at a mark, and the view of
/// the piece's range on this node holds the count of the piece exactly at `mark`. `None`: the piece is read.
pub(super) fn piece_count(
    backend: &mut ServerBackend,
    spec: &FragmentSpec,
    piece: &KeySpan,
    mark: Hlc,
) -> Option<u64> {
    if !(spec.statistics && counts_only(spec))
        || !mark_is_set(mark)
        || spec.statement.replica.is_some()
    {
        return None;
    }
    let (coll, docs) = documents_of(backend, spec)?;
    let (coll, (start, end)) = partition_documents(backend, (coll, docs), &piece.start);
    let span = (piece.start.as_slice(), piece.end.as_slice());
    backend.range_count_at(coll, (span, (start.as_slice(), end.as_slice())), mark)
}

/// Bytes of `01 · tenant` before a data key's collection number.
const NUMBER_AT: usize = 5;

/// A collection (tenant and number) and the keys of its documents.
type Documents = ((u32, u32), (Vec<u8>, Vec<u8>));

/// The collection number of data key `key`; `None` for a key outside the data.
pub(crate) fn number_of_key(key: &[u8]) -> Option<u32> {
    if key.first() != Some(&teseladb_keys::space::DATA) {
        return None;
    }
    let bytes: [u8; 4] = key.get(NUMBER_AT..NUMBER_AT + 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

/// The collection (tenant and number) and the document keys a piece that starts at `start` counts: those of the
/// collection's first number `first` as the catalogue gives them, or, for a collection spread over partitions (003
/// FR-012, D-186) and a piece of another partition, that partition's number and documents. A range keeps the count of
/// each partition's documents under the partition's own number, so the first number's would count none of them.
fn partition_documents(backend: &mut ServerBackend, first: Documents, start: &[u8]) -> Documents {
    let ((tenant, number), _) = first;
    let partition = number_of_key(start).filter(|&n| {
        n != number && backend.partitions_at(tenant, number).is_some_and(|p| p.contains(n))
    });
    let Some(partition) = partition else { return first };
    let prefix = |index: u32| {
        teseladb_keys::KeyBuilder::index_prefix(tenant, partition, index).as_bytes().to_vec()
    };
    let documents = teseladb_keys::DOCUMENTS;
    ((tenant, partition), (prefix(documents), prefix(documents + 1)))
}

/// The operators of `piece` answered from the count of its range ([`piece_count`]): one batch of the states of the
/// counts, of the fragment's output schema, which it gives with them. `None`: the piece is read.
fn counted_piece(
    backend: &mut ServerBackend,
    spec: &FragmentSpec,
    piece: &KeySpan,
    mark: Hlc,
    (functions, config): (&NodeFunctions, &Rc<ConfigOptions>),
) -> Option<(Node, SchemaRef)> {
    let rows = piece_count(backend, spec, piece, mark)?;
    let empty = Node::leaf(Box::new(BatchSource::new(read_schema(spec).ok()?, Vec::new())));
    let schema = fragment_operators(spec, empty, functions, config).ok()?.1;
    let batch = count_states(&schema, rows).ok()?;
    crate::backend::note_counted_at_mark();
    let source = BatchSource::new(Rc::clone(&schema), vec![batch]);
    Some((Node::leaf(Box::new(source)), schema))
}

/// The operators of `piece` answered from the bounds of its column blocks (025, `min` and `max` without a filter,
/// `teseladb_sqlexec::statistics::bounds_only`): one batch of the states of the aggregates, each the least or the
/// greatest value its column takes in the piece at `mark`, when the coordinator lets the fragment answer so, it reads
/// the leaders at a mark, every column block of the piece the scan takes whole at `mark` keeps the bounds of the
/// column's field (the documents outside them count by their values), and the column's type can be read from them.
/// `None`: the piece is read.
fn bounded_piece(
    backend: &mut ServerBackend,
    spec: &FragmentSpec,
    piece: &KeySpan,
    mark: Hlc,
    (functions, config): (&NodeFunctions, &Rc<ConfigOptions>),
) -> Option<(Node, SchemaRef)> {
    if !spec.statistics || !mark_is_set(mark) || spec.statement.replica.is_some() {
        return None;
    }
    let bounds = bounds_only(spec)?;
    let ((_, collection), _) = documents_of(backend, spec)?;
    let read = read_schema(spec).ok()?;
    let span = (piece.start.as_slice(), piece.end.as_slice());
    // Each column's bounds are read once, whatever the aggregates over it.
    let mut columns: Vec<(String, (ArrayRef, ArrayRef))> = Vec::new();
    let mut values = Vec::with_capacity(bounds.len());
    for b in &bounds {
        if !columns.iter().any(|(c, _)| *c == b.column) {
            let field = read.field_with_name(&b.column).ok()?;
            let kept = backend.range_bounds_at(collection, span, &b.column, mark)?;
            let pair = teseladb_sql::source::bounds::min_max(field.data_type(), &kept)?;
            columns.push((b.column.clone(), pair));
        }
        let (_, (lo, hi)) = columns.iter().find(|(c, _)| *c == b.column)?;
        values.push(Rc::clone(if b.greatest { hi } else { lo }));
    }
    let empty = Node::leaf(Box::new(BatchSource::new(Rc::clone(&read), Vec::new())));
    let schema = fragment_operators(spec, empty, functions, config).ok()?.1;
    let batch = bound_states(&schema, values).ok()?;
    crate::backend::note_bounded_at_mark();
    let source = BatchSource::new(Rc::clone(&schema), vec![batch]);
    Some((Node::leaf(Box::new(source)), schema))
}

/// The operators of `piece` answered from statistics: its count ([`counted_piece`]) or its bounds
/// ([`bounded_piece`]). `None`: the piece is read.
pub(super) fn statistics_piece(
    backend: &mut ServerBackend,
    spec: &FragmentSpec,
    piece: &KeySpan,
    mark: Hlc,
    tools: (&NodeFunctions, &Rc<ConfigOptions>),
) -> Option<(Node, SchemaRef)> {
    if !from_statistics(spec) {
        return None;
    }
    counted_piece(backend, spec, piece, mark, tools)
        .or_else(|| bounded_piece(backend, spec, piece, mark, tools))
}

/// `out` in the memory of the fragment's shard: what a fold thread read was reserved off the shards, and memory is
/// freed where it was reserved (FR-036, D-181), so the fragment keeps a copy made here and the thread's own goes back
/// off the shards to be freed there. Before, the copy was made here and the original freed here too: a free of memory
/// no shard owns on every piece read away (`teseladb_engine_memory_foreign_frees`).
pub(super) fn on_shard(out: PieceOut) -> PieceOut {
    copied_here(out, |original| wait::spawn_off_shard(move || drop(original)))
}

/// A copy of `out` made by the caller, its original handed to `release`, which frees it where it was reserved.
fn copied_here(out: PieceOut, release: impl FnOnce(PieceOut)) -> PieceOut {
    let here = match &out {
        // A copy of the bytes alone: a clone may keep the original's capacity.
        PieceOut::Rows { piece, partition, bytes } => PieceOut::Rows {
            piece: *piece,
            partition: *partition,
            bytes: bytes.as_slice().to_vec(),
        },
        other => other.clone(),
    };
    release(out);
    here
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::datatypes::{DataType, Field, Fields, Schema};

    use super::*;

    #[test]
    fn column_blocks_serve_only_top_level_scalar_columns() {
        let scalars = Schema::new(vec![
            Field::new("a", DataType::Int64, true),
            Field::new("b", DataType::Utf8, true),
        ]);
        assert!(columns_serve(&scalars));
        assert!(columns_serve(&Schema::empty()), "a count reads no column");
        let whole =
            Schema::new(vec![Field::new(teseladb_sql::schema::DOC_COLUMN, DataType::Binary, true)]);
        assert!(!columns_serve(&whole), "the whole document");
        let list =
            Schema::new(vec![Field::new("l", DataType::new_list(DataType::Int64, true), true)]);
        assert!(!columns_serve(&list));
        let sub = Schema::new(vec![Field::new(
            "s",
            DataType::Struct(Fields::from(vec![Field::new("x", DataType::Int64, true)])),
            true,
        )]);
        assert!(!columns_serve(&sub));
    }

    #[test]
    fn a_data_key_carries_the_number_of_its_partition() {
        let partitions = teseladb_keys::partition::Partitions::new(40, 4);
        let key = |number: u32| {
            teseladb_keys::KeyBuilder::index_prefix(7, number, teseladb_keys::DOCUMENTS)
                .as_bytes()
                .to_vec()
        };
        for number in partitions.numbers() {
            assert_eq!(number_of_key(&key(number)), Some(number));
        }
        assert_eq!(number_of_key(&[]), None, "no key");
        assert_eq!(number_of_key(&[teseladb_keys::space::DATA, 0, 0]), None, "a short key");
        assert_eq!(number_of_key(&[0, 0, 0, 0, 7, 0, 0, 0, 40]), None, "a key outside the data");
    }

    #[test]
    fn a_piece_s_rows_come_to_the_shard_unchanged_and_other_outputs_pass_as_they_are() {
        let rows = PieceOut::Rows { piece: 2, partition: 1, bytes: vec![1, 2, 3] };
        assert_eq!(copied_here(rows.clone(), drop), rows);
        let done = PieceOut::Done { piece: 2, counters: Vec::new() };
        assert_eq!(copied_here(done.clone(), drop), done);
    }

    /// FR-036, D-181: what a fold thread read off the shards is never freed on the fragment's shard. The fragment keeps
    /// bytes of its own, and the thread's original, untouched, goes to the release that frees it off the shards.
    #[test]
    fn a_piece_read_away_is_copied_here_and_its_original_goes_back_whole_to_be_freed_off_the_shards()
     {
        let bytes = vec![7_u8; 64];
        let address = bytes.as_ptr();
        let rows = PieceOut::Rows { piece: 3, partition: 0, bytes };
        let mut released = None;
        let here = copied_here(rows, |original| released = Some(original));
        let Some(PieceOut::Rows { bytes: original, .. }) = released else {
            panic!("the original was not released: {released:?}")
        };
        assert_eq!(original.as_ptr(), address, "the original goes back as it was reserved");
        let PieceOut::Rows { bytes: kept, .. } = here else { panic!("rows") };
        assert_eq!(kept, original);
        assert_ne!(kept.as_ptr(), address, "the fragment keeps bytes of its own");
        // Its end and its error go back too: a fold thread reserved their counters and messages.
        let done = PieceOut::Done { piece: 3, counters: Vec::new() };
        let mut back = 0;
        assert_eq!(copied_here(done.clone(), |_| back += 1), done);
        assert_eq!(back, 1);
    }
}
