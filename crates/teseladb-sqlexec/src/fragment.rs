//! The specification of a leaf fragment (025 FR-044, `contracts/exchange-frames.md`): what the node that holds a range
//! runs for a statement, as a document of the node's own BSON, without the original's serialization of plans.
//!
//! The expressions travel as a tree with the name of each function and its arguments. The node that receives a
//! fragment checks every name against the functions it knows and refuses the fragment with `CommandNotSupported`
//! when one is unknown; bytes that are not a specification give an error, never a fault.

use teseladb_bson::{Document, Limits, RawDoc, Value};
use teseladb_sqlplan::common::{Result, SqlError};

use crate::error;

mod vector;
pub use vector::VectorSearchSpec;

/// The version of the specification this node writes.
pub const SPEC_VERSION: i32 = 1;

/// The most rows of a batch a specification may ask for (`batchRows`, `sqlBatchRows`): the most `sqlBatchRows` takes
/// (`setParameter`). A fragment reads that many documents a step, so a number from another node is bounded before
/// any read.
pub const MAX_BATCH_ROWS: u32 = 1 << 16;

/// A literal of an expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    /// Null.
    Null,
    /// A boolean.
    Boolean(bool),
    /// A 64-bit integer.
    Int64(i64),
    /// A double.
    Float64(f64),
    /// A string.
    Utf8(String),
    /// Bytes.
    Binary(Vec<u8>),
    /// A value of any other type: the name of its type, as the types print, and the value as one row in the
    /// node's row format (the format of the exchange's rows), so it comes back exact.
    Typed {
        /// The type.
        data_type: String,
        /// The row.
        row: Vec<u8>,
    },
}

/// An expression over the columns of the scan.
#[derive(Debug, Clone, PartialEq)]
pub enum ExprSpec {
    /// A column, by name.
    Column(String),
    /// A literal.
    Literal(Literal),
    /// A function or an operator, by name, with its arguments.
    Call {
        /// The name, as `+`, `and`, `not` or a function's name.
        name: String,
        /// Its arguments.
        args: Vec<ExprSpec>,
    },
}

/// The scan of a fragment: a stretch of keys of one range of a collection.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanSpec {
    /// The collection, as `db.collection`.
    pub collection: String,
    /// The version of its schema the coordinator planned with.
    pub schema_version: i64,
    /// The first key of the stretch.
    pub start: Vec<u8>,
    /// The key after the stretch.
    pub end: Vec<u8>,
    /// The columns read.
    pub columns: Vec<String>,
    /// The type of each column read, by the name the types print, as the coordinator planned the statement; empty
    /// when the node that runs the fragment takes them from its catalogue.
    pub types: Vec<String>,
    /// The rows the scan stops at.
    pub limit: Option<i64>,
}

/// An aggregate of the partial aggregation.
#[derive(Debug, Clone, PartialEq)]
pub struct AggregateSpec {
    /// The function.
    pub function: String,
    /// Its arguments.
    pub args: Vec<ExprSpec>,
    /// The name of its output.
    pub name: String,
    /// Whether it takes each distinct value of its arguments once.
    pub distinct: bool,
    /// Whether it leaves out nulls (`IGNORE NULLS`).
    pub ignore_nulls: bool,
    /// The order of the values it takes (`ORDER BY` inside the call).
    pub order: Vec<OrderSpec>,
    /// Its `FILTER (WHERE ...)`.
    pub filter: Option<ExprSpec>,
}

/// A key of an order.
#[derive(Debug, Clone, PartialEq)]
pub struct OrderSpec {
    /// The expression.
    pub expr: ExprSpec,
    /// Descending.
    pub descending: bool,
    /// Nulls before the values.
    pub nulls_first: bool,
}

/// What a fragment reduces before it sends.
#[derive(Debug, Clone, PartialEq)]
pub enum PartialSpec {
    /// A partial aggregation by `group_by`.
    Aggregate {
        /// The keys of the groups, with their names.
        group_by: Vec<(String, ExprSpec)>,
        /// The aggregates.
        aggregates: Vec<AggregateSpec>,
        /// The bound of a top-k above the aggregation: the fragment keeps only its first groups.
        top: Option<PartialTop>,
    },
    /// The first `limit` rows by `order`.
    TopK {
        /// The order.
        order: Vec<OrderSpec>,
        /// The rows.
        limit: i64,
    },
}

/// The bound of a partial aggregation by one key whose groups a sort with a limit orders by their single `min` or
/// `max` (or by the key): the original's `TopKAggregation` in its partial half. Each fragment keeps at most `limit`
/// groups, and the final half merges them: a group among the first `limit` of all has its best value in some
/// fragment, where at most `limit - 1` groups come before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialTop {
    /// The groups each fragment keeps.
    pub limit: i64,
    /// Whether the order is descending.
    pub descending: bool,
    /// Whether nulls come first.
    pub nulls_first: bool,
}

/// The kind of the exchange a fragment sends to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutKind {
    /// By the hash of keys.
    Hash,
    /// By the hash of keys, a row with a null key and the first row of each batch to every partition: the build side
    /// of a null-aware anti join (`NOT IN`) spread by key (`exchange::Partitioning::HashNullAware`). A node of the
    /// build before refuses it (an unknown kind); the coordinator sends it only once every node reads it.
    HashNullAware,
    /// To every partition.
    Broadcast,
    /// To the coordinator.
    Gather,
    /// Every row to one partition, the one on the fragment's own node and core, by its place in the destinations:
    /// the probe side of a join whose build side is broadcast, whose rows any partition can join, so they never
    /// cross the network before the join. The coordinator sets the place of each fragment when it opens it; a
    /// fragment whose core runs no partition sends by the hash of `keys` instead.
    Local(u32),
}

/// Where a fragment sends its batches.
#[derive(Debug, Clone, PartialEq)]
pub struct OutSpec {
    /// The kind of the exchange.
    pub kind: OutKind,
    /// The keys of a hash exchange.
    pub keys: Vec<ExprSpec>,
    /// The destination of each partition, as (node, core).
    pub destinations: Vec<(u32, u32)>,
}

/// What the functions of a fragment see of its statement (FR-040): the statement's instant, the seed of its
/// `random()` and `uuid()`, and the session's time zone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatementSpec {
    /// The instant, in microseconds since 1970.
    pub now_micros: i64,
    /// The seed.
    pub seed: u64,
    /// The time zone, `None` for UTC.
    pub zone: Option<String>,
    /// With a read preference that reads replicas (025 T074b): the fragment reads the replica of the node it runs on
    /// at the statement's mark, and whether the range's leader may serve the mark when that replica cannot (`false`
    /// for `secondary`). `None`: the leaders.
    pub replica: Option<bool>,
    /// Whether the statement is an `EXPLAIN ANALYZE` (FR-039): the fragment, or the partition of a keyed stage,
    /// counts what its operators do and sends it in its `SqlEnd`. Written only when `true`: absent, `false`, and a
    /// node that does not know it counts nothing (its `SqlEnd` carries empty counters).
    pub analyze: bool,
}

/// The specification of a leaf fragment.
#[derive(Debug, Clone, PartialEq)]
pub struct FragmentSpec {
    /// What its functions see of the statement.
    pub statement: StatementSpec,
    /// The scan.
    pub scan: ScanSpec,
    /// The filter over the columns of the scan.
    pub filter: Option<ExprSpec>,
    /// The output expressions with their names; empty for the columns of the scan.
    pub project: Vec<(String, ExprSpec)>,
    /// What the fragment reduces before it sends.
    pub partial: Option<PartialSpec>,
    /// Whether the collection has an archive the fragment adds to what is local (`archive.md`).
    pub archive: bool,
    /// Where it sends.
    pub out: OutSpec,
    /// The rows of a batch the coordinator asks for.
    pub batch_rows: u32,
    /// `sqlBatchRows` as the client set it on the coordinator; `None` when it set none (025 FR-029): a fold thread
    /// that reads a piece then takes its own 8,192 rows, and the client's number otherwise.
    pub client_batch_rows: Option<u32>,
    /// Whether the coordinator lets the fragment answer from its range's statistics where the range can give them
    /// exactly at the statement's mark (`crate::statistics`); written only when set, so the specification of every
    /// other fragment is unchanged and a node of the version before, which does not read it, scans.
    pub statistics: bool,
    /// The search of a vector index the fragment reads its range by (026 FR-053); written only when set.
    pub vector: Option<Box<VectorSearchSpec>>,
}

pub(crate) fn bad(what: &str) -> SqlError {
    SqlError::Plan(format!("a fragment specification without a valid {what}"))
}

pub(crate) fn get<'a>(doc: &'a Document, key: &str) -> Result<&'a Value> {
    doc.get(key).ok_or_else(|| bad(key))
}

pub(crate) fn string(doc: &Document, key: &str) -> Result<String> {
    match get(doc, key)? {
        Value::String(value) => Ok(value.clone()),
        _ => Err(bad(key)),
    }
}

pub(crate) fn int(doc: &Document, key: &str) -> Result<i64> {
    match get(doc, key)? {
        Value::Int64(value) => Ok(*value),
        Value::Int32(value) => Ok(i64::from(*value)),
        _ => Err(bad(key)),
    }
}

pub(crate) fn boolean(doc: &Document, key: &str) -> Result<bool> {
    match get(doc, key)? {
        Value::Boolean(value) => Ok(*value),
        _ => Err(bad(key)),
    }
}

fn bytes(doc: &Document, key: &str) -> Result<Vec<u8>> {
    match get(doc, key)? {
        Value::Binary { bytes, .. } => Ok(bytes.clone()),
        _ => Err(bad(key)),
    }
}

pub(crate) fn array<'a>(doc: &'a Document, key: &str) -> Result<&'a [Value]> {
    match get(doc, key)? {
        Value::Array(values) => Ok(values),
        _ => Err(bad(key)),
    }
}

pub(crate) fn document<'a>(value: &'a Value, what: &str) -> Result<&'a Document> {
    value.as_document().ok_or_else(|| bad(what))
}

fn strings(doc: &Document, key: &str) -> Result<Vec<String>> {
    array(doc, key)?
        .iter()
        .map(|value| match value {
            Value::String(value) => Ok(value.clone()),
            _ => Err(bad(key)),
        })
        .collect()
}

fn binary(bytes: &[u8]) -> Value {
    Value::Binary { subtype: 0, bytes: bytes.to_vec() }
}

impl Literal {
    fn to_value(&self) -> Value {
        match self {
            Literal::Null => Value::Null,
            Literal::Boolean(value) => Value::Boolean(*value),
            Literal::Int64(value) => Value::Int64(*value),
            Literal::Float64(value) => Value::Double(*value),
            Literal::Utf8(value) => Value::String(value.clone()),
            Literal::Binary(value) => binary(value),
            Literal::Typed { row, .. } => binary(row),
        }
    }

    fn from_value(value: &Value) -> Result<Self> {
        Ok(match value {
            Value::Null => Literal::Null,
            Value::Boolean(value) => Literal::Boolean(*value),
            Value::Int64(value) => Literal::Int64(*value),
            Value::Int32(value) => Literal::Int64(i64::from(*value)),
            Value::Double(value) => Literal::Float64(*value),
            Value::String(value) => Literal::Utf8(value.clone()),
            Value::Binary { bytes, .. } => Literal::Binary(bytes.clone()),
            _ => return Err(bad("literal")),
        })
    }
}

/// The tallest expression a specification may hold: the height the planner allows a plan (FR-009).
pub const MAX_EXPR_HEIGHT: usize = 1024;

/// The name of the conjunction of two conditions in a fragment's expressions.
pub(crate) const AND: &str = "$AND";

impl ExprSpec {
    /// `self` and `more` as one filter: their conditions in their order, each once. The plan pushes the conditions
    /// of a `WHERE` into its scan and keeps the filter over it, so a fragment gets them from both, and a condition
    /// evaluated twice selects the same rows.
    #[must_use]
    pub fn and(self, more: ExprSpec) -> ExprSpec {
        fn conditions(expr: ExprSpec, all: &mut Vec<ExprSpec>) {
            match expr {
                ExprSpec::Call { name, args } if name == AND => {
                    args.into_iter().for_each(|arg| conditions(arg, all));
                }
                other if all.contains(&other) => {}
                other => all.push(other),
            }
        }
        let mut all = Vec::new();
        conditions(self, &mut all);
        conditions(more, &mut all);
        let mut all = all.into_iter();
        let Some(first) = all.next() else {
            // A conjunction of no conditions: only one with no arguments, which no planner writes.
            return ExprSpec::Call { name: AND.into(), args: Vec::new() };
        };
        all.fold(first, |so_far, next| ExprSpec::Call {
            name: AND.into(),
            args: vec![so_far, next],
        })
    }

    /// The expression as its nodes in postfix order, each a flat document: `{c: name}`, `{l: value}` or
    /// `{f: name, n: arguments}`. A tree as tall as the planner allows stays within the nesting BSON admits.
    pub(crate) fn to_value(&self) -> Value {
        let mut nodes = Vec::new();
        self.postfix(&mut nodes);
        Value::Array(nodes)
    }

    fn postfix(&self, nodes: &mut Vec<Value>) {
        let mut doc = Document::new();
        match self {
            ExprSpec::Column(name) => doc.push("c", name.clone()),
            ExprSpec::Literal(literal) => {
                doc.push("l", literal.to_value());
                if let Literal::Typed { data_type, .. } = literal {
                    doc.push("t", data_type.clone());
                }
            }
            ExprSpec::Call { name, args } => {
                for arg in args {
                    arg.postfix(nodes);
                }
                doc.push("f", name.clone());
                doc.push("n", Value::Int64(args.len() as i64));
            }
        }
        nodes.push(Value::Document(doc));
    }

    pub(crate) fn from_value(value: &Value, what: &str) -> Result<Self> {
        let Value::Array(nodes) = value else { return Err(bad(what)) };
        // The height of each expression on the stack goes with it.
        let mut stack: Vec<(ExprSpec, usize)> = Vec::new();
        for node in nodes {
            let doc = document(node, what)?;
            let expr = if let Some(Value::String(name)) = doc.get("c") {
                (ExprSpec::Column(name.clone()), 1)
            } else if let Some(value) = doc.get("l") {
                let literal = match (doc.get("t"), value) {
                    (None, _) => Literal::from_value(value)?,
                    (Some(Value::String(data_type)), Value::Binary { bytes, .. }) => {
                        Literal::Typed { data_type: data_type.clone(), row: bytes.clone() }
                    }
                    _ => return Err(bad("literal")),
                };
                (ExprSpec::Literal(literal), 1)
            } else {
                let name = string(doc, "f")?;
                let count = usize::try_from(int(doc, "n")?).map_err(|_| bad(what))?;
                if count > stack.len() {
                    return Err(bad(what));
                }
                let args = stack.split_off(stack.len() - count);
                let height = 1 + args.iter().map(|(_, height)| *height).max().unwrap_or(0);
                if height > MAX_EXPR_HEIGHT {
                    return Err(SqlError::Plan("an expression of a fragment is too tall".into()));
                }
                (
                    ExprSpec::Call { name, args: args.into_iter().map(|(arg, _)| arg).collect() },
                    height,
                )
            };
            stack.push(expr);
        }
        match (stack.pop(), stack.is_empty()) {
            (Some((expr, _)), true) => Ok(expr),
            _ => Err(bad(what)),
        }
    }

    /// Every function the expression names.
    pub fn functions<'a>(&'a self, out: &mut Vec<&'a str>) {
        if let ExprSpec::Call { name, args } = self {
            out.push(name);
            for arg in args {
                arg.functions(out);
            }
        }
    }
}

fn exprs(values: &[Value], what: &str) -> Result<Vec<ExprSpec>> {
    values.iter().map(|value| ExprSpec::from_value(value, what)).collect()
}

fn expr_array(list: &[ExprSpec]) -> Value {
    Value::Array(list.iter().map(ExprSpec::to_value).collect())
}

fn order_array(order: &[OrderSpec]) -> Value {
    Value::Array(
        order
            .iter()
            .map(|key| {
                let mut item = Document::new();
                item.push("expr", key.expr.to_value());
                item.push("desc", key.descending);
                item.push("nullsFirst", key.nulls_first);
                Value::Document(item)
            })
            .collect(),
    )
}

fn orders(values: &[Value]) -> Result<Vec<OrderSpec>> {
    values
        .iter()
        .map(|value| {
            let item = document(value, "order")?;
            Ok(OrderSpec {
                expr: ExprSpec::from_value(get(item, "expr")?, "expr")?,
                descending: boolean(item, "desc")?,
                nulls_first: boolean(item, "nullsFirst")?,
            })
        })
        .collect()
}

impl OutSpec {
    /// Where the batches go, as a document.
    pub(crate) fn to_value(&self) -> Value {
        let mut out = Document::new();
        out.push(
            "kind",
            match self.kind {
                OutKind::Hash => "hash",
                OutKind::HashNullAware => "hashNullAware",
                OutKind::Broadcast => "broadcast",
                OutKind::Gather => "gather",
                OutKind::Local(_) => "local",
            },
        );
        if let OutKind::Local(partition) = self.kind {
            out.push("partition", Value::Int64(i64::from(partition)));
        }
        out.push("keys", expr_array(&self.keys));
        let destinations = self
            .destinations
            .iter()
            .map(|(node, core)| {
                let mut item = Document::new();
                item.push("node", Value::Int64(i64::from(*node)));
                item.push("core", Value::Int64(i64::from(*core)));
                Value::Document(item)
            })
            .collect();
        out.push("destinations", Value::Array(destinations));
        Value::Document(out)
    }

    /// Where the batches go, from its document.
    pub(crate) fn from_value(value: &Value) -> Result<Self> {
        let out_doc = document(value, "out")?;
        let kind = match string(out_doc, "kind")?.as_str() {
            "hash" => OutKind::Hash,
            "hashNullAware" => OutKind::HashNullAware,
            "broadcast" => OutKind::Broadcast,
            "gather" => OutKind::Gather,
            "local" => OutKind::Local(
                u32::try_from(int(out_doc, "partition")?).map_err(|_| bad("partition"))?,
            ),
            _ => return Err(bad("kind of exchange")),
        };
        let destinations = array(out_doc, "destinations")?
            .iter()
            .map(|value| {
                let item = document(value, "destination")?;
                let node = u32::try_from(int(item, "node")?).map_err(|_| bad("node"))?;
                let core = u32::try_from(int(item, "core")?).map_err(|_| bad("core"))?;
                Ok((node, core))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(OutSpec { kind, keys: exprs(array(out_doc, "keys")?, "key")?, destinations })
    }
}

impl FragmentSpec {
    /// The specification as a document.
    pub fn to_document(&self) -> Document {
        let mut scan = Document::new();
        scan.push("collection", self.scan.collection.clone());
        scan.push("schemaVersion", Value::Int64(self.scan.schema_version));
        scan.push("start", binary(&self.scan.start));
        scan.push("end", binary(&self.scan.end));
        scan.push(
            "columns",
            Value::Array(self.scan.columns.iter().cloned().map(Value::String).collect()),
        );
        if !self.scan.types.is_empty() {
            scan.push(
                "types",
                Value::Array(self.scan.types.iter().cloned().map(Value::String).collect()),
            );
        }
        if let Some(limit) = self.scan.limit {
            scan.push("limit", Value::Int64(limit));
        }
        let mut doc = Document::new();
        doc.push("v", Value::Int32(SPEC_VERSION));
        let mut statement = Document::new();
        statement.push("now", Value::Int64(self.statement.now_micros));
        statement.push("seed", Value::Int64(self.statement.seed as i64));
        if let Some(zone) = &self.statement.zone {
            statement.push("zone", zone.clone());
        }
        // Only with a read preference that reads replicas: the specification of every other statement is unchanged.
        if let Some(leader_ok) = self.statement.replica {
            statement.push("replica", Value::Boolean(leader_ok));
        }
        // Only for `EXPLAIN ANALYZE`: the specification of every other statement is unchanged.
        if self.statement.analyze {
            statement.push("analyze", Value::Boolean(true));
        }
        doc.push("statement", Value::Document(statement));
        doc.push("scan", Value::Document(scan));
        if let Some(filter) = &self.filter {
            doc.push("filter", filter.to_value());
        }
        let project = self
            .project
            .iter()
            .map(|(name, expr)| {
                let mut item = Document::new();
                item.push("name", name.clone());
                item.push("expr", expr.to_value());
                Value::Document(item)
            })
            .collect();
        doc.push("project", Value::Array(project));
        if let Some(partial) = &self.partial {
            let mut part = Document::new();
            match partial {
                PartialSpec::Aggregate { group_by, aggregates, top } => {
                    if let Some(top) = top {
                        let mut bound = Document::new();
                        bound.push("limit", Value::Int64(top.limit));
                        bound.push("descending", top.descending);
                        bound.push("nullsFirst", top.nulls_first);
                        part.push("top", Value::Document(bound));
                    }
                    let keys: Vec<ExprSpec> = group_by.iter().map(|(_, key)| key.clone()).collect();
                    part.push("groupBy", expr_array(&keys));
                    part.push(
                        "groupNames",
                        Value::Array(
                            group_by.iter().map(|(name, _)| Value::String(name.clone())).collect(),
                        ),
                    );
                    let list = aggregates
                        .iter()
                        .map(|aggregate| {
                            let mut item = Document::new();
                            item.push("fn", aggregate.function.clone());
                            item.push("args", expr_array(&aggregate.args));
                            item.push("name", aggregate.name.clone());
                            item.push("distinct", aggregate.distinct);
                            item.push("ignoreNulls", aggregate.ignore_nulls);
                            item.push("order", order_array(&aggregate.order));
                            if let Some(filter) = &aggregate.filter {
                                item.push("filter", filter.to_value());
                            }
                            Value::Document(item)
                        })
                        .collect();
                    part.push("aggregates", Value::Array(list));
                }
                PartialSpec::TopK { order, limit } => {
                    part.push("order", order_array(order));
                    part.push("limit", Value::Int64(*limit));
                }
            }
            doc.push("partial", Value::Document(part));
        }
        doc.push("archive", self.archive);
        doc.push("out", self.out.to_value());
        doc.push("batchRows", Value::Int64(i64::from(self.batch_rows)));
        if let Some(rows) = self.client_batch_rows {
            doc.push("sqlBatchRows", Value::Int64(i64::from(rows)));
        }
        if self.statistics {
            doc.push("statistics", true);
        }
        if let Some(vector) = &self.vector {
            doc.push("vector", vector.to_value());
        }
        doc
    }

    /// The specification as bytes of BSON.
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.to_document()
            .to_bytes()
            .map_err(|e| SqlError::Internal(format!("a fragment does not encode: {e}")))
    }

    /// The specification in `bytes`, which come from another node: whatever they hold, the answer is a
    /// specification or an error.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let raw = RawDoc::from_bytes_with(bytes, Limits::default())
            .map_err(|e| SqlError::Plan(format!("a fragment specification is not BSON: {e}")))?;
        Self::from_document(&Document::from(raw))
    }

    /// The specification of a document.
    pub fn from_document(doc: &Document) -> Result<Self> {
        if int(doc, "v")? != i64::from(SPEC_VERSION) {
            return Err(SqlError::Plan("a fragment specification of another version".into()));
        }
        let scan_doc = document(get(doc, "scan")?, "scan")?;
        let scan = ScanSpec {
            collection: string(scan_doc, "collection")?,
            schema_version: int(scan_doc, "schemaVersion")?,
            start: bytes(scan_doc, "start")?,
            end: bytes(scan_doc, "end")?,
            columns: strings(scan_doc, "columns")?,
            types: match scan_doc.get("types") {
                None => Vec::new(),
                Some(_) => strings(scan_doc, "types")?,
            },
            limit: scan_doc.get("limit").map(|_| int(scan_doc, "limit")).transpose()?,
        };
        let filter =
            doc.get("filter").map(|value| ExprSpec::from_value(value, "filter")).transpose()?;
        let project = array(doc, "project")?
            .iter()
            .map(|value| {
                let item = document(value, "project")?;
                Ok((string(item, "name")?, ExprSpec::from_value(get(item, "expr")?, "expr")?))
            })
            .collect::<Result<Vec<_>>>()?;
        let partial = match doc.get("partial") {
            None => None,
            Some(value) => {
                let part = document(value, "partial")?;
                if part.get("groupBy").is_some() {
                    let aggregates = array(part, "aggregates")?
                        .iter()
                        .map(|value| {
                            let item = document(value, "aggregate")?;
                            Ok(AggregateSpec {
                                function: string(item, "fn")?,
                                args: exprs(array(item, "args")?, "argument")?,
                                name: string(item, "name")?,
                                distinct: boolean(item, "distinct")?,
                                ignore_nulls: boolean(item, "ignoreNulls")?,
                                order: orders(array(item, "order")?)?,
                                filter: item
                                    .get("filter")
                                    .map(|value| ExprSpec::from_value(value, "filter"))
                                    .transpose()?,
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;
                    let keys = exprs(array(part, "groupBy")?, "key")?;
                    let names = strings(part, "groupNames")?;
                    if names.len() != keys.len() {
                        return Err(bad("groupNames"));
                    }
                    let top = match part.get("top") {
                        None => None,
                        Some(value) => {
                            let bound = document(value, "top")?;
                            Some(PartialTop {
                                limit: int(bound, "limit")?,
                                descending: boolean(bound, "descending")?,
                                nulls_first: boolean(bound, "nullsFirst")?,
                            })
                        }
                    };
                    Some(PartialSpec::Aggregate {
                        group_by: names.into_iter().zip(keys).collect(),
                        aggregates,
                        top,
                    })
                } else {
                    let order = orders(array(part, "order")?)?;
                    Some(PartialSpec::TopK { order, limit: int(part, "limit")? })
                }
            }
        };
        let out = OutSpec::from_value(get(doc, "out")?)?;
        let batch_rows = u32::try_from(int(doc, "batchRows")?).map_err(|_| bad("batchRows"))?;
        if batch_rows == 0 || batch_rows > MAX_BATCH_ROWS {
            return Err(bad("batchRows"));
        }
        let client_batch_rows = match doc.get("sqlBatchRows") {
            None => None,
            Some(_) => {
                let rows = int(doc, "sqlBatchRows")?;
                Some(
                    u32::try_from(rows)
                        .ok()
                        .filter(|&rows| rows > 0 && rows <= MAX_BATCH_ROWS)
                        .ok_or_else(|| bad("sqlBatchRows"))?,
                )
            }
        };
        let statement = match doc.get("statement") {
            None => StatementSpec::default(),
            Some(value) => {
                let env = document(value, "statement")?;
                StatementSpec {
                    now_micros: int(env, "now")?,
                    seed: int(env, "seed")? as u64,
                    zone: env.get("zone").map(|_| string(env, "zone")).transpose()?,
                    replica: env.get("replica").map(|_| boolean(env, "replica")).transpose()?,
                    analyze: env
                        .get("analyze")
                        .map(|_| boolean(env, "analyze"))
                        .transpose()?
                        .unwrap_or(false),
                }
            }
        };
        let vector = doc
            .get("vector")
            .map(|value| VectorSearchSpec::from_value(value, &scan.columns).map(Box::new))
            .transpose()?;
        Ok(Self {
            vector,
            statement,
            scan,
            filter,
            project,
            partial,
            archive: boolean(doc, "archive")?,
            out,
            batch_rows,
            client_batch_rows,
            statistics: doc
                .get("statistics")
                .map(|_| boolean(doc, "statistics"))
                .transpose()?
                .unwrap_or(false),
        })
    }

    /// Every function the specification names.
    pub fn functions(&self) -> Vec<&str> {
        let mut out = Vec::new();
        let mut all: Vec<&ExprSpec> = Vec::new();
        all.extend(self.filter.iter());
        all.extend(self.project.iter().map(|(_, expr)| expr));
        all.extend(self.out.keys.iter());
        if let Some(vector) = &self.vector {
            all.push(&vector.distance);
            all.extend(vector.prefilter.iter());
        }
        match &self.partial {
            Some(PartialSpec::Aggregate { group_by, aggregates, .. }) => {
                all.extend(group_by.iter().map(|(_, key)| key));
                for aggregate in aggregates {
                    out.push(aggregate.function.as_str());
                    all.extend(aggregate.args.iter());
                    all.extend(aggregate.order.iter().map(|key| &key.expr));
                    all.extend(aggregate.filter.iter());
                }
            }
            Some(PartialSpec::TopK { order, .. }) => all.extend(order.iter().map(|key| &key.expr)),
            None => {}
        }
        for expr in all {
            expr.functions(&mut out);
        }
        out
    }

    /// Checks that the node knows every function the specification names; an unknown one refuses the fragment with
    /// `CommandNotSupported`.
    pub fn check_functions(&self, known: impl Fn(&str) -> bool) -> Result<()> {
        match self.functions().into_iter().find(|name| !known(name)) {
            Some(name) => Err(error::not_supported(format!(
                "the function {name} of a fragment is not known here"
            ))),
            None => Ok(()),
        }
    }
}
