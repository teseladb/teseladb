//! The contract of every aggregate function over every kind of value its signature takes (025 FR-012): over
//! arguments its signature accepts (the second one as a column or as a constant), its accumulator either refuses
//! them or gives a value of the type it declared, and its accumulator of groups one per group; one that says
//! `DISTINCT` changes nothing gives the same value with it; one insensitive to the order of its rows reverses to no
//! other function. It never panics.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef};
use teseladb_columns::compute::cast;
use teseladb_columns::datatypes::{Field, FieldRef, Schema};
use teseladb_sqlfn::aggregate::all_default_aggregate_functions;
use teseladb_sqlfn::physical::expressions::{Column, Literal};
use teseladb_sqlfn::physical::{PhysicalExpr, PhysicalSortExpr};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::type_coercion::functions::fields_with_udf;
use teseladb_sqlplan::expr::{AggregateUDF, DistinctHandling, EmitTo, ReversedUDAF};
use teseladb_sqlplan::function_args::aggregate::accumulator::AccumulatorArgs;

use crate::{ROWS, quietly, samples};

/// A call: the columns it reads, and its constant arguments after them.
struct Call<'a> {
    function: &'a AggregateUDF,
    columns: Vec<ArrayRef>,
    constants: Vec<ScalarValue>,
}

/// Whether two values are the same, two floats when they differ by their last digits: a state keeps a running mean
/// that its merge recomputes.
fn same(left: &ScalarValue, right: &ScalarValue) -> bool {
    match (left, right) {
        (ScalarValue::Float64(Some(a)), ScalarValue::Float64(Some(b))) => {
            a == b || (a - b).abs() <= 1e-12 * a.abs().max(b.abs())
        }
        _ => left == right,
    }
}

/// How a call is made.
#[derive(Clone, Copy, Debug)]
struct How {
    distinct: bool,
    ordered: bool,
    reversed: bool,
    ignore_nulls: bool,
}

/// The variants every call is made in.
const HOWS: [How; 5] = [
    How { distinct: false, ordered: false, reversed: false, ignore_nulls: false },
    How { distinct: true, ordered: false, reversed: false, ignore_nulls: false },
    How { distinct: false, ordered: true, reversed: false, ignore_nulls: false },
    How { distinct: false, ordered: true, reversed: true, ignore_nulls: true },
    How { distinct: false, ordered: false, reversed: false, ignore_nulls: true },
];

/// What a call gives.
struct Values {
    value: ScalarValue,
    merged: ScalarValue,
    groups: Option<ArrayRef>,
    field: FieldRef,
}

impl Call<'_> {
    fn what(&self) -> String {
        let kinds: Vec<_> = self.columns.iter().map(|c| c.data_type().to_string()).collect();
        format!("{}({kinds:?}, {:?})", self.function.name(), self.constants)
    }

    /// The value of the call over all the rows under `how`, that of a fresh accumulator that merged the first one's
    /// state, and its groups' values (rows in turn in two groups) when it has an accumulator of groups.
    fn values(&self, how: How) -> Result<Values> {
        let mut fields: Vec<FieldRef> = self
            .columns
            .iter()
            .enumerate()
            .map(|(n, c)| Rc::new(Field::new(format!("c{n}"), c.data_type().clone(), true)))
            .collect();
        let mut exprs: Vec<Rc<dyn PhysicalExpr>> = fields
            .iter()
            .enumerate()
            .map(|(n, f)| Rc::new(Column::new(f.name(), n)) as Rc<dyn PhysicalExpr>)
            .collect();
        for (n, value) in self.constants.iter().enumerate() {
            fields.push(Rc::new(Field::new(format!("l{n}"), value.data_type(), true)));
            exprs.push(Rc::new(Literal::new(value.clone())));
        }
        let schema = Schema::new(
            fields.iter().take(self.columns.len()).map(|f| f.as_ref().clone()).collect::<Vec<_>>(),
        );
        let order_bys: Vec<PhysicalSortExpr> = match how.ordered {
            true => vec![PhysicalSortExpr::new_default(exprs[0].clone())],
            false => vec![],
        };
        let return_field = self.function.return_field(&fields)?;
        let args = || AccumulatorArgs {
            return_field: return_field.clone(),
            schema: &schema,
            ignore_nulls: how.ignore_nulls,
            order_bys: &order_bys,
            is_reversed: how.reversed,
            name: self.function.name(),
            is_distinct: how.distinct,
            exprs: &exprs,
            expr_fields: &fields,
        };
        // The executor hands an accumulator every argument evaluated, a constant one as a column, and then the
        // columns of its order.
        let mut evaluated = self.columns.clone();
        for value in &self.constants {
            evaluated.push(value.to_array_of_size(ROWS)?);
        }
        if how.ordered {
            evaluated.push(self.columns[0].clone());
        }
        let mut accumulator = self.function.accumulator(args())?;
        accumulator.update_batch(&evaluated)?;
        assert!(!format!("{accumulator:?}").is_empty() && accumulator.size() > 0);
        // The executor takes either the state or the value of an accumulator, and drops it then.
        let value = accumulator.evaluate()?;
        let mut partial = self.function.accumulator(args())?;
        partial.update_batch(&evaluated)?;
        let state = partial.state()?;
        let mut fresh = self.function.accumulator(args())?;
        let states: Vec<ArrayRef> = state.iter().map(|s| s.to_array()).collect::<Result<_>>()?;
        fresh.merge_batch(&states)?;
        let merged = fresh.evaluate()?;
        let groups = match self.function.groups_accumulator_supported(args()) {
            true => {
                let mut groups = self.function.create_groups_accumulator(args())?;
                let indices: Vec<usize> = (0..ROWS).map(|r| r % 2).collect();
                groups.update_batch(&evaluated, &indices, None, 2)?;
                Some(groups.evaluate(EmitTo::All)?)
            }
            false => None,
        };
        Ok(Values { value, merged, groups, field: return_field })
    }

    /// `None` for a refusal, else what went wrong (an empty text when nothing did).
    fn check(&self, how: How) -> Option<String> {
        let outcome = quietly(|| -> Result<Option<String>> {
            let Values { value, merged, groups, field } = self.values(how)?;
            let declared = field.data_type();
            let what = || format!("{} {how:?}", self.what());
            if !value.is_null() && &value.data_type() != declared {
                return Ok(Some(format!(
                    "{}: gave {} for the declared {declared}",
                    what(),
                    value.data_type()
                )));
            }
            if !same(&merged, &value) && !self.function.name().starts_with("approx") {
                return Ok(Some(format!(
                    "{}: {merged} from its state, {value} from its rows",
                    what()
                )));
            }
            if let Some(groups) = groups
                && (groups.len() != 2 || groups.data_type() != declared)
            {
                let (n, kind) = (groups.len(), groups.data_type());
                return Ok(Some(format!("{}: {n} groups of {kind} for 2 of {declared}", what())));
            }
            if !how.distinct
                && self.function.distinct_handling() == DistinctHandling::Insensitive
                && let Ok(distinct) = self.values(How { distinct: true, ..how })
                && distinct.value != value
            {
                return Ok(Some(format!(
                    "{}: {} with DISTINCT, {value} without",
                    what(),
                    distinct.value
                )));
            }
            Ok(None)
        });
        match outcome {
            Ok(Ok(found)) => Some(found.unwrap_or_default()),
            Ok(Err(_)) => None,
            Err(_) => Some(format!("{} {how:?}: panicked", self.what())),
        }
    }
}

/// `array_agg(x) IGNORE NULLS` over a column of nulls only keeps nothing: an empty list, from its rows and from its
/// state.
#[test]
fn array_agg_ignoring_the_nulls_of_a_column_of_nulls_is_empty() -> Result<()> {
    let function = all_default_aggregate_functions()
        .into_iter()
        .find(|f| f.name() == "array_agg")
        .expect("array_agg");
    let nulls: ArrayRef = Rc::new(teseladb_columns::array::NullArray::new(ROWS));
    let call = Call { function: &function, columns: vec![nulls], constants: vec![] };
    let how = How { distinct: false, ordered: false, reversed: false, ignore_nulls: true };
    let Values { value, merged, .. } = call.values(how)?;
    assert_eq!(value, merged);
    assert!(matches!(&value, ScalarValue::List(l) if l.value_length(0) == 0), "{value:?}");
    Ok(())
}

#[test]
fn every_aggregate_function_refuses_or_gives_a_value_of_its_type() {
    let (wide, narrow) = samples();
    let mut found = Vec::new();
    for function in all_default_aggregate_functions() {
        let name = function.name().to_owned();
        if function.documentation().is_none() {
            found.push(format!("{name} has no documentation"));
        }
        // Reversing the rows of an aggregate that ignores their order calls for no other function.
        let reversed = function.reverse_udf();
        let _ = (function.supports_null_handling_clause(), function.supports_within_group_clause());
        let _ = (function.is_descending(), function.simplify().is_some());
        if function.order_sensitivity().is_insensitive()
            && matches!(reversed, ReversedUDAF::Reversed(_))
        {
            found.push(format!("{name} ignores the order of its rows but reverses to another"));
        }
        let mut tuples: Vec<Vec<ArrayRef>> = wide.iter().map(|c| vec![c.clone()]).collect();
        for first in &narrow {
            for second in &wide {
                tuples.push(vec![first.clone(), second.clone()]);
            }
            for second in &narrow {
                // A third argument, constant in the calls below: a weighted percentile's fraction.
                tuples.push(vec![first.clone(), second.clone(), narrow[1].clone()]);
            }
        }
        // The planner keeps an order only for an aggregate that reads it, and `IGNORE NULLS` only for one that
        // takes the clause.
        let ordered = !function.order_sensitivity().is_insensitive();
        let nulls = function.supports_null_handling_clause();
        let hows: Vec<How> = HOWS
            .into_iter()
            .filter(|how| (ordered || !how.ordered) && (nulls || !how.ignore_nulls))
            .collect();
        let mut outcomes = Vec::new();
        for tuple in tuples {
            let fields: Vec<FieldRef> = tuple
                .iter()
                .enumerate()
                .map(|(n, c)| Rc::new(Field::new(format!("c{n}"), c.data_type().clone(), true)))
                .collect();
            let Ok(coerced) = fields_with_udf(&fields, function.as_ref()) else { continue };
            let Some(columns) = tuple
                .iter()
                .zip(&coerced)
                .map(|(c, f)| cast(c, f.data_type()).ok())
                .collect::<Option<Vec<ArrayRef>>>()
            else {
                continue;
            };
            let call = Call { function: &function, columns: columns.clone(), constants: vec![] };
            outcomes.extend(hows.iter().map(|how| call.check(*how)));
            // The last argument as a constant of each row.
            if let Some((last, read)) = columns.split_last().filter(|(_, read)| !read.is_empty()) {
                for row in 0..ROWS {
                    let Ok(constant) = ScalarValue::try_from_array(last, row) else { continue };
                    let call = Call {
                        function: &function,
                        columns: read.to_vec(),
                        constants: vec![constant],
                    };
                    outcomes.extend(hows.iter().map(|how| call.check(*how)));
                }
            }
        }
        // `grouping` is answered by the planner from the grouping sets: its accumulator refuses every call.
        if name != "grouping" && !outcomes.iter().flatten().any(String::is_empty) {
            found.push(format!("{name} answered no call"));
        }
        found.extend(outcomes.into_iter().flatten().filter(|why| !why.is_empty()));
    }
    assert!(found.is_empty(), "{} calls broke the contract:\n{}", found.len(), found.join("\n"));
}
