//! Leaf fragments from a plan and their operators on the node that runs them (025 FR-039, FR-044).
//!
//! On the coordinator, [`leaf_spec`] turns a leaf stage of a [`StagedPlan`](crate::stage::StagedPlan) into the
//! [`FragmentSpec`] its fragments run, and [`scan_fragment`] does the same for one scan of a plan that keeps the rest
//! of its operators at the coordinator. A leaf carries the columns it reads with their types (so the node that runs
//! it decodes the documents of its range as the coordinator planned them), the filter over them, and the expressions
//! it gives; an operator a fragment cannot carry (a partial aggregation or an order, for now) is refused with
//! `CommandNotSupported`, and the caller keeps it at the coordinator.
//!
//! On the node of the range, [`read_schema`] gives the schema of the batches its reader must give, and
//! [`fragment_operators`] puts the filter and the projection over that reader.

use std::rc::Rc;
use std::str::FromStr;

use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, SqlError};

use crate::driver::Node;
use crate::error;
use crate::filter::Filter;
use crate::fragment::{
    ExprSpec, FragmentSpec, OutKind, OutSpec, ScanSpec as FragmentScan, StatementSpec,
};
use crate::fragment_expr::{NodeFunctions, physical_of, spec_of};
use crate::physical_expr::{PhysicalExpr, conjunction_opt};
use crate::physical_planner::{OperatorSpec, ScanSpec};
use crate::project::Projection;
use crate::stage::{ExchangeKind, Stage, StageKind, StagedPlan};

/// The filter of `filters` as a specification, if a fragment can carry it: the plan applies the scan's filters again
/// over what the reader gives, so a filter left at the coordinator changes no row.
fn filter_spec(filters: &[Rc<dyn PhysicalExpr>], schema: &Schema) -> Option<ExprSpec> {
    let predicate = conjunction_opt(filters.iter().cloned())?;
    spec_of(&predicate, schema).ok()
}

/// The fragment that reads the ranges of `scan`, of the collection `collection` (`db.collection`) whose schema the
/// coordinator planned with at `schema_version`, with its filters when it can carry them, gathered to the
/// coordinator. The caller fills each fragment's keys and the destination.
///
/// # Errors
///
/// `CommandNotSupported` when a column's type cannot travel by its name.
pub fn scan_fragment(
    scan: &ScanSpec,
    collection: &str,
    schema_version: i64,
    batch_rows: u32,
) -> Result<FragmentSpec> {
    let schema = &scan.schema;
    let types = schema
        .fields()
        .iter()
        .map(|field| type_name(field.data_type()))
        .collect::<Result<Vec<_>>>()?;
    Ok(FragmentSpec {
        statement: StatementSpec::default(),
        scan: FragmentScan {
            collection: collection.to_owned(),
            schema_version,
            start: Vec::new(),
            end: Vec::new(),
            columns: schema.fields().iter().map(|field| field.name().clone()).collect(),
            types,
            limit: None,
        },
        filter: filter_spec(&scan.filters, schema),
        project: Vec::new(),
        partial: None,
        archive: false,
        out: OutSpec { kind: OutKind::Gather, keys: Vec::new(), destinations: Vec::new() },
        batch_rows: batch_rows.max(1),
    })
}

fn type_name(data_type: &DataType) -> Result<String> {
    let name = data_type.to_string();
    match DataType::from_str(&name) {
        Ok(back) if &back == data_type => Ok(name),
        _ => Err(error::not_supported(format!(
            "a fragment cannot read a column of type {data_type}"
        ))),
    }
}

/// The fragment of the leaf stage `stage` of `plan`, of the collection `collection` at `schema_version`: its scan, the
/// filters and the projection over the scan's columns, and the exchange it sends to.
///
/// # Errors
///
/// A stage that is not a leaf; `CommandNotSupported` for an operator the fragment cannot carry.
pub fn leaf_spec(
    plan: &StagedPlan,
    stage: &Stage,
    collection: &str,
    schema_version: i64,
    batch_rows: u32,
) -> Result<FragmentSpec> {
    if !matches!(stage.kind, StageKind::Leaf { .. }) {
        return Err(SqlError::Internal(format!("stage {} is not a leaf", stage.id)));
    }
    let mut operators = stage.operators.iter();
    let Some(OperatorSpec::Scan(scan)) = operators.next() else {
        return Err(SqlError::Internal(format!(
            "the leaf stage {} does not start by a scan",
            stage.id
        )));
    };
    let mut spec = scan_fragment(scan, collection, schema_version, batch_rows)?;
    if !scan.filters.is_empty() && spec.filter.is_none() {
        return Err(error::not_supported("a fragment cannot carry the filter of its scan"));
    }
    let mut schema = Rc::clone(&scan.schema);
    for op in operators {
        match op {
            OperatorSpec::Filter { predicate } if spec.project.is_empty() => {
                let more = spec_of(predicate, &schema)?;
                spec.filter = Some(match spec.filter.take() {
                    Some(first) => ExprSpec::Call { name: "$AND".into(), args: vec![first, more] },
                    None => more,
                });
            }
            OperatorSpec::Projection { exprs } if spec.project.is_empty() => {
                spec.project = exprs
                    .iter()
                    .map(|(expr, name)| Ok((name.clone(), spec_of(expr, &schema)?)))
                    .collect::<Result<Vec<_>>>()?;
                let fields = exprs
                    .iter()
                    .map(|(expr, name)| {
                        let field = expr.return_field(&schema)?;
                        Ok(Field::new(name, field.data_type().clone(), field.is_nullable()))
                    })
                    .collect::<Result<Vec<_>>>()?;
                schema = Rc::new(Schema::new(fields));
            }
            other => {
                return Err(error::not_supported(format!(
                    "a fragment cannot carry the operator {}",
                    other.name()
                )));
            }
        }
    }
    let exchange =
        plan.exchanges.iter().find(|exchange| exchange.from == stage.id).ok_or_else(|| {
            SqlError::Internal(format!("the leaf stage {} sends nowhere", stage.id))
        })?;
    let to = plan
        .stages
        .iter()
        .find(|s| s.id == exchange.to)
        .ok_or_else(|| SqlError::Internal(format!("no stage {}", exchange.to)))?;
    spec.out.destinations = match &to.kind {
        StageKind::Partitioned { partitions } => partitions.clone(),
        _ => vec![(0, 0)],
    };
    match &exchange.kind {
        ExchangeKind::Hash { keys, .. } => {
            spec.out.kind = OutKind::Hash;
            spec.out.keys = keys.iter().map(|key| ExprSpec::Column(key.clone())).collect();
        }
        ExchangeKind::Broadcast => spec.out.kind = OutKind::Broadcast,
        ExchangeKind::Gather => spec.out.kind = OutKind::Gather,
    }
    Ok(spec)
}

/// The schema of the batches the reader of `spec` gives: its columns with the types the coordinator planned with.
///
/// # Errors
///
/// A specification without the types of its columns, or with a type the node does not know.
pub fn read_schema(spec: &FragmentSpec) -> Result<SchemaRef> {
    let scan = &spec.scan;
    if scan.types.len() != scan.columns.len() {
        return Err(SqlError::Plan("a fragment without the types of its columns".into()));
    }
    let fields = scan
        .columns
        .iter()
        .zip(&scan.types)
        .map(|(name, data_type)| {
            let data_type = DataType::from_str(data_type).map_err(|_| {
                SqlError::Plan(format!("a fragment with a column of an unknown type {data_type}"))
            })?;
            Ok(Field::new(name, data_type, true))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Rc::new(Schema::new(fields)))
}

/// The operators of `spec` over `reader`, whose batches have [`read_schema`]: its filter, then its projection; the
/// functions of its expressions from `functions`, configured by `config`. The schema of what they give comes with
/// them.
///
/// # Errors
///
/// An expression that does not lower; `CommandNotSupported` for a partial half the node does not run in a fragment.
pub fn fragment_operators(
    spec: &FragmentSpec,
    reader: Node,
    functions: &NodeFunctions,
    config: &Rc<ConfigOptions>,
) -> Result<(Node, SchemaRef)> {
    if spec.partial.is_some() {
        return Err(error::not_supported("a fragment with a partial half"));
    }
    let schema = read_schema(spec)?;
    let mut node = reader;
    if let Some(filter) = &spec.filter {
        let predicate = physical_of(filter, &schema, functions, config)?;
        node = Node::new(Box::new(Filter::new(predicate, Rc::clone(&schema))), vec![node]);
    }
    if spec.project.is_empty() {
        return Ok((node, schema));
    }
    let exprs = spec
        .project
        .iter()
        .map(|(name, expr)| Ok((physical_of(expr, &schema, functions, config)?, name.clone())))
        .collect::<Result<Vec<_>>>()?;
    let projection = Projection::try_new(exprs, &schema)?;
    let out = crate::operator::Operator::schema(&projection);
    Ok((Node::new(Box::new(projection), vec![node]), out))
}
