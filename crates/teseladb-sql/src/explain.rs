//! `EXPLAIN` and `EXPLAIN ANALYZE` (025 FR-039): the logical plan and the physical one, cut into stages with their
//! exchanges and their leaf fragments by range, as text (the BI protocol, HTTP) and as a document (the `explain` of
//! the drivers' port). `EXPLAIN ANALYZE` runs the statement and adds, for each operator of each stage, its rows,
//! batches, steps, time, bytes spilled and blocks ruled out by zone map, summed over the fragments and partitions
//! that ran it.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use teseladb_bson::{Document, Value};
/// What one operator did, in one fragment or partition or summed over all of them: what the driver counts.
pub use teseladb_sqlexec::driver::OperatorStats as OperatorCounters;
use teseladb_sqlexec::driver::PlanStats;
use teseladb_sqlexec::physical_planner::{OperatorSpec, PhysicalPlan, VectorScan};
use teseladb_sqlexec::stage::{Exchange, ExchangeKind, Stage, StageId, StageKind, StagedPlan};
use teseladb_sqlexec::vector_search::orders_by_distance;
use teseladb_sqlplan::expr::LogicalPlan;

/// The stages of `plan` run whole on one shard: one stage at the coordinator with every operator of the plan, each
/// after those of its inputs ([`PhysicalPlan::operators`]).
pub fn local_stages(plan: &PhysicalPlan) -> StagedPlan {
    let operators = plan.operators().into_iter().cloned().collect();
    StagedPlan {
        stages: vec![Stage { id: 0, kind: StageKind::Coordinator, operators }],
        exchanges: Vec::new(),
    }
}

/// The counters of a plan run whole on one shard ([`local_stages`]) from what its operators did.
pub fn local_counters(stats: &PlanStats) -> AnalyzeCounters {
    let mut counters = AnalyzeCounters::default();
    for (operator, done) in stats.all().iter().enumerate() {
        counters.record(0, operator, done);
    }
    counters
}

/// The counters of `EXPLAIN ANALYZE`, by stage and by the number of the operator in its stage.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnalyzeCounters {
    by_operator: BTreeMap<(StageId, usize), OperatorCounters>,
    /// The most memory one fragment, partition or the coordinator of each stage held at once.
    peaks: BTreeMap<StageId, u64>,
    /// The microseconds the embedding of the query of a vector search took (026 FR-058), when it was embedded.
    query_embedding_micros: Option<u64>,
}

impl AnalyzeCounters {
    /// Keeps `micros`, the time the query of the statement's vector search took to embed.
    pub fn record_query_embedding(&mut self, micros: u64) {
        self.query_embedding_micros = Some(micros);
    }

    /// The time the query of the statement's vector search took to embed, when it was embedded.
    pub fn query_embedding_micros(&self) -> Option<u64> {
        self.query_embedding_micros
    }

    /// Keeps `bytes`, the most memory one fragment or partition of stage `stage` held at once, when it is above the
    /// peak kept for the stage.
    pub fn record_peak(&mut self, stage: StageId, bytes: u64) {
        let peak = self.peaks.entry(stage).or_default();
        *peak = (*peak).max(bytes);
    }

    /// The most memory one fragment or partition of stage `stage` held at once, when one told it.
    pub fn peak(&self, stage: StageId) -> Option<u64> {
        self.peaks.get(&stage).copied()
    }

    /// Adds what operator `operator` of stage `stage` did in one fragment or partition.
    pub fn record(&mut self, stage: StageId, operator: usize, counters: &OperatorCounters) {
        let sum = self.by_operator.entry((stage, operator)).or_default();
        *sum = sum.plus(counters);
    }

    /// What operator `operator` of stage `stage` did in all its fragments and partitions.
    pub fn get(&self, stage: StageId, operator: usize) -> Option<&OperatorCounters> {
        self.by_operator.get(&(stage, operator))
    }

    fn of(&self, stage: StageId, operator: usize) -> OperatorCounters {
        self.get(stage, operator).copied().unwrap_or_default()
    }
}

/// The text of `EXPLAIN`, and of `EXPLAIN ANALYZE` with `counters`: the logical plan, then each stage with where it
/// runs, its fragments, the exchanges that feed it and its operators.
pub fn explain_text(
    logical: &LogicalPlan,
    physical: &StagedPlan,
    counters: Option<&AnalyzeCounters>,
) -> String {
    explain_text_with(logical, physical, counters, &|_| false)
}

/// The line `EXPLAIN` gives a leaf stage over a collection with windows released to the cold tier (025 FR-064).
pub const EXPLAIN_ARCHIVE_LINE: &str = "archive: each fragment reads its range, then the released files its mark takes for its keys (row groups pruned by statistics, keys and Bloom filters, pages by their index); a key written again locally is taken once, the local one";

/// The line `EXPLAIN` gives, in place of the statistics of the ranges, a leaf stage over such a collection whose
/// fragments may answer from statistics (025 T240).
pub const EXPLAIN_ARCHIVE_STATISTICS_LINE: &str = "statistics: the row groups of the released files a fragment takes whole answer from their statistics; its range and the other row groups are read";

/// The line `EXPLAIN` gives a stage whose order by a vector distance searches no index (026 FR-058).
pub const EXPLAIN_EXACT_VECTOR_LINE: &str =
    "vector search: exact, without an index: the distance of every row is computed";

/// The line `EXPLAIN ANALYZE` gives a vector search whose query is a vector, which nothing embeds (026 FR-058).
pub const EXPLAIN_QUERY_VECTOR_LINE: &str = "query embedding: none, the query is a vector";

/// What a stage says of a vector search: the search of an index by its scan, or an order by a distance computed over
/// every row when the plan searches no index.
enum VectorLine<'a> {
    Index(&'a VectorScan),
    Exact,
}

/// The vector search `stage` holds, if any; `searched` tells whether any stage of the plan searches an index.
fn vector_line(stage: &Stage, searched: bool) -> Option<VectorLine<'_>> {
    stage.operators.iter().find_map(|op| match op {
        OperatorSpec::Scan(scan) => scan.vector.as_ref().map(VectorLine::Index),
        op if !searched && orders_by_distance(op) => Some(VectorLine::Exact),
        _ => None,
    })
}

/// Whether a stage of `physical` reads a range by the search of a vector index.
fn searches_index(physical: &StagedPlan) -> bool {
    physical
        .stages
        .iter()
        .flat_map(|stage| &stage.operators)
        .any(|op| matches!(op, OperatorSpec::Scan(scan) if scan.vector.is_some()))
}

fn index_text(search: &VectorScan) -> String {
    format!(
        "vector search: index {} on {} ({}), {} candidates per range, the {} nearest, {}",
        search.index,
        search.column,
        search.similarity.name(),
        search.candidates,
        search.k,
        if search.exact { "exact" } else { "approximate" }
    )
}

/// The lines of a stage's vector search, and with `counters` the time of the query's embedding.
fn vector_text(line: &VectorLine<'_>, counters: Option<&AnalyzeCounters>) -> Vec<String> {
    let mut lines = vec![match line {
        VectorLine::Index(search) => index_text(search),
        VectorLine::Exact => EXPLAIN_EXACT_VECTOR_LINE.to_owned(),
    }];
    if let Some(counters) = counters {
        lines.push(match counters.query_embedding_micros {
            Some(micros) => format!("query embedding: {micros}us"),
            None => EXPLAIN_QUERY_VECTOR_LINE.to_owned(),
        });
    }
    lines
}

/// The document of a stage's vector search: `index`, `column`, `similarity`, `candidatesPerRange`, `k` and `exact`, or
/// only `exact: true` without an index; with `counters`, `queryEmbeddingMicros` when the query was embedded.
fn vector_document(line: &VectorLine<'_>, counters: Option<&AnalyzeCounters>) -> Document {
    let mut doc = match line {
        VectorLine::Index(search) => Document::new()
            .with("index", search.index.as_str())
            .with("column", search.column.as_str())
            .with("similarity", search.similarity.name())
            .with("candidatesPerRange", count(search.candidates))
            .with("k", count(search.k))
            .with("exact", search.exact),
        VectorLine::Exact => Document::new().with("exact", true),
    };
    if let Some(micros) = counters.and_then(|counters| counters.query_embedding_micros) {
        doc = doc.with("queryEmbeddingMicros", count(micros));
    }
    doc
}

/// [`explain_text`] where `archived` says which collections (`database.collection`) released windows to the cold
/// tier: their leaf stages show what they read of the files.
pub fn explain_text_with(
    logical: &LogicalPlan,
    physical: &StagedPlan,
    counters: Option<&AnalyzeCounters>,
    archived: &dyn Fn(&str) -> bool,
) -> String {
    let mut out = String::from("Logical plan:\n");
    for line in logical.display_indent().to_string().lines() {
        let _ = writeln!(out, "  {line}");
    }
    out.push_str("Physical plan:\n");
    let searched = searches_index(physical);
    for stage in &physical.stages {
        let _ = writeln!(out, "Stage {}: {}", stage.id, place(stage));
        if let Some(line) = vector_line(stage, searched) {
            for text in vector_text(&line, counters) {
                let _ = writeln!(out, "  {text}");
            }
        }
        if let StageKind::Leaf { fragments, collection, .. } = &stage.kind {
            for range in fragments {
                let _ = writeln!(
                    out,
                    "  fragment: range {} on node {} ({} rows)",
                    range.id, range.node, range.rows
                );
            }
            let released = archived(collection.as_str());
            if let Some((_, line)) = teseladb_sqlexec::statistics::stage_statistics(stage) {
                let line = if released { EXPLAIN_ARCHIVE_STATISTICS_LINE } else { line };
                let _ = writeln!(out, "  {line}");
            }
            if released {
                let _ = writeln!(out, "  {EXPLAIN_ARCHIVE_LINE}");
            }
        }
        if let StageKind::Partitioned { partitions } = &stage.kind {
            for (node, core) in partitions {
                let _ = writeln!(out, "  partition: node {node} core {core}");
            }
        }
        if let Some(peak) = counters.and_then(|counters| counters.peak(stage.id)) {
            let _ = writeln!(out, "  peak memory: {peak}B");
        }
        for exchange in inputs(physical, stage) {
            let _ = writeln!(
                out,
                "  <- exchange {} {} from stage {}",
                exchange_text(&exchange.kind),
                exchange.id,
                exchange.from
            );
        }
        for (number, operator) in stage.operators.iter().enumerate() {
            match counters {
                None => {
                    let _ = writeln!(out, "  {operator}");
                }
                Some(counters) => {
                    let c = counters.of(stage.id, number);
                    // The archived files ruled out without opening them, for a scan that has any (025 FR-067).
                    let files = match c.files_pruned {
                        0 => String::new(),
                        n => format!(" pruned files={n}"),
                    };
                    let _ = writeln!(
                        out,
                        "  {operator}  [rows={} batches={} steps={} time={}us spilled={}B pruned blocks={}{files}]",
                        c.rows, c.batches, c.steps, c.time_micros, c.spilled_bytes, c.blocks_pruned
                    );
                }
            }
        }
    }
    out
}

/// The document of `EXPLAIN`: `logical` (its text) and `stages`, each with `stage`, `runs` (`leaf`, `partitioned`
/// or `coordinator`), its `collection` and `fragments` or its `partitions`, its `inputs` and its `operators`; with
/// `counters`, each operator also has `rows`, `batches`, `steps`, `timeMicros`, `spilledBytes` and `blocksPruned`.
pub fn explain_document(
    logical: &LogicalPlan,
    physical: &StagedPlan,
    counters: Option<&AnalyzeCounters>,
) -> Document {
    explain_document_with(logical, physical, counters, &|_| false)
}

/// [`explain_document`] where `archived` says which collections released windows to the cold tier: their leaf
/// stages have `archive: true`, and their `statistics` are `archive` (025 FR-064, T240).
pub fn explain_document_with(
    logical: &LogicalPlan,
    physical: &StagedPlan,
    counters: Option<&AnalyzeCounters>,
    archived: &dyn Fn(&str) -> bool,
) -> Document {
    let searched = searches_index(physical);
    let stages: Vec<Value> = physical
        .stages
        .iter()
        .map(|stage| {
            let mut doc = stage_document(physical, stage, counters, archived);
            if let Some(line) = vector_line(stage, searched) {
                doc = doc.with("vectorSearch", vector_document(&line, counters));
            }
            Value::Document(doc)
        })
        .collect();
    Document::new().with("logical", logical.display_indent().to_string()).with("stages", stages)
}

fn stage_document(
    physical: &StagedPlan,
    stage: &Stage,
    counters: Option<&AnalyzeCounters>,
    archived: &dyn Fn(&str) -> bool,
) -> Document {
    let mut doc = Document::new().with("stage", count(stage.id));
    match &stage.kind {
        StageKind::Leaf { collection, fragments, .. } => {
            let fragments: Vec<Value> = fragments
                .iter()
                .map(|range| {
                    Value::Document(
                        Document::new()
                            .with("range", count(range.id))
                            .with("node", i64::from(range.node))
                            .with("rows", count(range.rows)),
                    )
                })
                .collect();
            doc = doc
                .with("runs", "leaf")
                .with("collection", collection.as_str())
                .with("fragments", fragments);
            let released = archived(collection.as_str());
            if let Some((kind, _)) = teseladb_sqlexec::statistics::stage_statistics(stage) {
                doc = doc.with("statistics", if released { "archive" } else { kind });
            }
            if released {
                doc = doc.with("archive", true);
            }
        }
        StageKind::Partitioned { partitions } => {
            let cores: Vec<Value> = partitions
                .iter()
                .map(|&(node, core)| {
                    Value::Document(
                        Document::new().with("node", i64::from(node)).with("core", i64::from(core)),
                    )
                })
                .collect();
            doc = doc
                .with("runs", "partitioned")
                .with("partitions", count(partitions.len()))
                .with("cores", cores);
        }
        StageKind::Coordinator => doc = doc.with("runs", "coordinator"),
    }
    if let Some(peak) = counters.and_then(|counters| counters.peak(stage.id)) {
        doc = doc.with("memoryPeakBytes", count(peak));
    }
    let inputs: Vec<Value> = inputs(physical, stage)
        .map(|exchange| {
            let (kind, keys) = match &exchange.kind {
                ExchangeKind::Hash { keys, .. } => ("hash", keys.clone()),
                ExchangeKind::Broadcast => ("broadcast", Vec::new()),
                ExchangeKind::Gather => ("gather", Vec::new()),
                ExchangeKind::Local => ("local", Vec::new()),
            };
            let keys: Vec<Value> = keys.into_iter().map(Value::String).collect();
            Value::Document(
                Document::new()
                    .with("exchange", i64::from(exchange.id))
                    .with("kind", kind)
                    .with("keys", keys)
                    .with("from", count(exchange.from)),
            )
        })
        .collect();
    let operators: Vec<Value> = stage
        .operators
        .iter()
        .enumerate()
        .map(|(number, operator)| {
            let mut op = Document::new().with("operator", operator.to_string());
            if let Some(counters) = counters {
                let c = counters.of(stage.id, number);
                op = op
                    .with("rows", count(c.rows))
                    .with("batches", count(c.batches))
                    .with("steps", count(c.steps))
                    .with("timeMicros", count(c.time_micros))
                    .with("spilledBytes", count(c.spilled_bytes))
                    .with("blocksPruned", count(c.blocks_pruned))
                    .with("filesPruned", count(c.files_pruned));
            }
            Value::Document(op)
        })
        .collect();
    doc.with("inputs", inputs).with("operators", operators)
}

/// A count as the int64 of a document; one past its range shows as the largest.
fn count(n: impl TryInto<i64>) -> i64 {
    n.try_into().unwrap_or(i64::MAX)
}

/// The exchanges that feed `stage`.
fn inputs<'a>(physical: &'a StagedPlan, stage: &'a Stage) -> impl Iterator<Item = &'a Exchange> {
    physical.exchanges.iter().filter(move |exchange| exchange.to == stage.id)
}

/// Where a stage runs, as the text says it.
fn place(stage: &Stage) -> String {
    match &stage.kind {
        StageKind::Leaf { collection, fragments, .. } => {
            format!("leaf {collection}, {} fragments", fragments.len())
        }
        StageKind::Partitioned { partitions } => {
            format!("partitioned over {} cores", partitions.len())
        }
        StageKind::Coordinator => "coordinator".to_owned(),
    }
}

fn exchange_text(kind: &ExchangeKind) -> String {
    match kind {
        ExchangeKind::Hash { keys, .. } => format!("hash [{}]", keys.join(", ")),
        ExchangeKind::Broadcast => "broadcast".to_owned(),
        ExchangeKind::Gather => "gather".to_owned(),
        ExchangeKind::Local => "local".to_owned(),
    }
}
