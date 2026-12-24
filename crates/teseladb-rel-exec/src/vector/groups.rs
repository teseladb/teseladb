//! The groups of an aggregation whose states were worked out by columns: their aggregates end by rows, with the functions of the
//! reference.

use std::rc::Rc;

use teseladb_columns::array::{Array, AsArray, Decimal128Array};
use teseladb_columns::datatypes::{DataType, Decimal128Type, Int64Type, SchemaRef};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_rel_core::array::Array as SqlArray;
use teseladb_rel_core::columns::value;
use teseladb_rel_core::ids::{pg_aggregate, pg_type};
use teseladb_rel_core::{CacheId, Datum, Row, Session, SqlError, SqlResult, TupleDesc};
use teseladb_rel_nodes::Agg;
use teseladb_sqlexec::aggregate::{AggregateMode, HashAggregate};
use teseladb_sqlexec::physical_expr::PhysicalExpr;
use teseladb_sqlexec::physical_expr::aggregate::{AggregateExprBuilder, AggregateFunctionExpr};
use teseladb_sqlexec::physical_expr::expressions::{cast, lit};
use teseladb_sqlfn::aggregate::bit_and_or_xor::{bit_and_udaf, bit_or_udaf, bit_xor_udaf};
use teseladb_sqlfn::aggregate::bool_and_or::{bool_and_udaf, bool_or_udaf};
use teseladb_sqlfn::aggregate::count::count_udaf;
use teseladb_sqlfn::aggregate::min_max::{max_udaf, min_udaf};
use teseladb_sqlfn::aggregate::sum::sum_udaf;
use teseladb_sqlplan::common::Result as BatchResult;
use teseladb_sqlplan::expr::AggregateUDF;

use super::allowed::Reduce;
use super::expr::Expr;
use super::plan::{Reduced, widened};
use super::run::Failure;
use crate::expr::{Context, Env, Parent, Program, Projection, passes};
use crate::lookup::Site;
use crate::node::agg::calls::Calls;
use crate::node::agg::value::{Seen, Value, own_state, owner};
use crate::state::{EState, Slot};

/// The type sums of `bigint` are worked out in.
const WIDE: DataType = DataType::Decimal128(38, 0);

fn call(
    function: Rc<AggregateUDF>,
    arg: Rc<dyn PhysicalExpr>,
    input: &SchemaRef,
    name: usize,
) -> BatchResult<Rc<AggregateFunctionExpr>> {
    let builder = AggregateExprBuilder::new(function, vec![arg]);
    builder.schema(input.clone()).alias(format!("s{name}")).build().map(Rc::new)
}

/// The operator that works out the states of `states` for each value of `keys`.
pub(super) fn aggregate(
    keys: Vec<(Rc<dyn PhysicalExpr>, String)>,
    states: &[Reduced],
    input: &SchemaRef,
    bind: &mut dyn FnMut(&Expr) -> SqlResult<Rc<dyn PhysicalExpr>>,
) -> Result<HashAggregate, Failure> {
    let (mut calls, mut filters) = (Vec::new(), Vec::new());
    for state in states {
        let missing = || SqlError::internal("an aggregate over a column has no column");
        let mut arg = |wide: bool| -> SqlResult<Rc<dyn PhysicalExpr>> {
            let arg = state.arg.clone().ok_or_else(missing)?;
            bind(&if wide { widened(arg).ok_or_else(missing)? } else { arg })
        };
        let of: Vec<(Rc<AggregateUDF>, Rc<dyn PhysicalExpr>)> = match state.reduce {
            Reduce::Count if state.arg.is_none() => vec![(count_udaf(), lit(1_i64))],
            Reduce::Count => vec![(count_udaf(), arg(false)?)],
            Reduce::Sum => vec![(sum_udaf(), arg(true)?)],
            Reduce::Pair => vec![(count_udaf(), arg(false)?), (sum_udaf(), arg(true)?)],
            Reduce::Wide => {
                let arg = arg(false)?;
                vec![(count_udaf(), arg.clone()), (sum_udaf(), cast(arg, input, WIDE)?)]
            }
            Reduce::Max => vec![(max_udaf(), arg(false)?)],
            Reduce::Min => vec![(min_udaf(), arg(false)?)],
            Reduce::And => vec![(bool_and_udaf(), arg(false)?)],
            Reduce::Or => vec![(bool_or_udaf(), arg(false)?)],
            Reduce::BitAnd => vec![(bit_and_udaf(), arg(false)?)],
            Reduce::BitOr => vec![(bit_or_udaf(), arg(false)?)],
            Reduce::BitXor => vec![(bit_xor_udaf(), arg(false)?)],
        };
        let filter = state.filter.as_ref().map(&mut *bind).transpose()?;
        for (function, arg) in of {
            calls.push(call(function, arg, input, calls.len())?);
            filters.push(filter.clone());
        }
    }
    let all = HashAggregate::try_new(AggregateMode::Single, keys, calls, input.clone())?;
    Ok(all.with_filters(filters))
}

/// How the state of an aggregate comes back from its columns.
enum Back {
    /// The column is the state.
    Column,
    /// An array of the count and the sum.
    Pair,
    /// What the function reads the state from.
    Wide(Site),
}

/// What ends the groups.
pub(super) struct Groups {
    calls: Calls,
    qual: Option<Program>,
    projection: Projection,
    results: Vec<Option<Datum>>,
    /// How many columns the rows of the child have, and where each key is.
    width: usize,
    keys: Vec<usize>,
    back: Vec<Back>,
    /// How many groups did not meet the condition.
    pub filtered: u64,
}

impl Groups {
    pub fn new(
        s: &mut Session,
        es: &Rc<EState>,
        n: &Agg,
        states: &[Reduced],
        child: Rc<TupleDesc>,
    ) -> SqlResult<Groups> {
        let width = child.len();
        let env = Env { parent: Parent::Agg, ..Env::joined(es, child, None) };
        let projection = Projection::node(s, &env, &n.plan.targetlist)?;
        let qual = Program::qual(s, &env, &n.plan.qual)?;
        let calls = Calls::new(s, &env, n.aggsplit, 1)?;
        let mut back = Vec::with_capacity(states.len());
        for state in states {
            back.push(match state.reduce {
                Reduce::Pair => Back::Pair,
                Reduce::Wide => Back::Wide(reader(s, state)?),
                _ => Back::Column,
            });
        }
        Ok(Groups {
            calls,
            qual,
            projection,
            results: Vec::new(),
            width,
            keys: n.grp_col_idx.iter().map(|c| *c as usize - 1).collect(),
            back,
            filtered: 0,
        })
    }

    /// The row of a group, when it meets the condition of the node.
    pub fn row(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        batch: &RecordBatch,
        row: usize,
    ) -> SqlResult<Option<Slot>> {
        let mut first = vec![None; self.width];
        for (i, place) in self.keys.iter().enumerate() {
            first[*place] = value(batch.column(i), row)?;
        }
        let first = Slot::new(Row(first));
        let mut at = self.keys.len();
        let mut states = Vec::with_capacity(self.back.len());
        for back in &mut self.back {
            let column = batch.column(at);
            let state = match back {
                Back::Column => Value::new(value(column, row)?),
                Back::Pair => {
                    at += 1;
                    let sum = value(batch.column(at), row)?.unwrap_or(Datum::Int8(0));
                    let pair = vec![value(column, row)?, Some(sum)];
                    let layout = s.type_info(pg_type::INT8OID)?.layout;
                    let array = SqlArray::vector(pg_type::INT8OID, pair).to_datum(layout)?;
                    Value::new(Some(array))
                }
                Back::Wide(site) => {
                    at += 1;
                    let count = column.as_primitive::<Int64Type>().value(row);
                    let sums: &Decimal128Array = batch.column(at).as_primitive::<Decimal128Type>();
                    wide(s, site, count, if sums.is_null(row) { 0 } else { sums.value(row) })?
                }
            };
            at += 1;
            states.push(state);
        }
        let cx = Context::new(es).joined(Some(&first), None);
        self.calls.end(s, &cx, 0, &mut states, &mut self.results)?;
        let cx = Context { results: &self.results, ..Context::new(es).joined(Some(&first), None) };
        if !passes(&mut self.qual, s, &cx)? {
            self.filtered += 1;
            return Ok(None);
        }
        self.projection.slot(s, &cx, Some(&first)).map(Some)
    }
}

/// The function that reads the state of an aggregate from its bytes.
fn reader(s: &mut Session, state: &Reduced) -> SqlResult<Site> {
    let n = &state.aggregate;
    let row = s.need(CacheId::Aggfnoid, &[n.aggfnoid.into()])?;
    let function = row.oid(pg_aggregate::AGGDESERIALFN)?;
    let seen = Seen {
        input_types: vec![pg_type::INT8OID],
        direct_args: 0,
        window: false,
        collation: n.inputcollid,
        owner: owner(s, n.aggfnoid)?,
    };
    let types = vec![pg_type::BYTEAOID, pg_type::INTERNALOID];
    seen.site(s, function, types, pg_type::INTERNALOID, false)
}

/// The state of a count and a sum of `bigint`, written as `int8_avg_serialize` does.
fn wide(s: &mut Session, site: &mut Site, count: i64, sum: i128) -> SqlResult<Value> {
    if count == 0 {
        return Ok(Value::default());
    }
    let mut bytes = count.to_be_bytes().to_vec();
    bytes.extend(sum.to_be_bytes());
    site.call(s, &[Some(Datum::bytes(bytes)), Some(Datum::Bool(true))])?;
    Ok(Value { internal: own_state(site)?.take(), ..Value::default() })
}
