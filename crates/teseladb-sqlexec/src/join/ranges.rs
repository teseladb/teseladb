//! The ranges of a nested loop join (025 FR-050).
//!
//! A condition that only compares left columns with right columns by `<`, `<=`, `>` or `>=`, as
//! `score >= lo AND score < hi`, says of each right row between which two values each of those left columns must
//! be. The join asked the condition of the left rows once for each right row, as an expression with that row's
//! values in place of its columns: two comparisons and their conjunction, each with its arrays, for every right
//! row. That was 44.5 % of the CPU of a join of a million rows with ten ranges (025 campaign, profiled pass
//! `g9-all`), 0.86 ns a comparison where comparing takes 0.11. Here each left value is told inside the range of a
//! right row with one subtraction and one comparison, over the numbers the values are ordered by.
//!
//! The answers are those of the expression: a float is compared by the total order of floats, a NaN above every
//! number or below them all by its sign, with the two zeros held equal; and a null on either side admits no pair.

use std::rc::Rc;

use teseladb_columns::array::{Array, BooleanArray, Float64Array, Int64Array};
use teseladb_columns::buffer::BooleanBuffer;
use teseladb_columns::datatypes::{DataType, Schema};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::expr::Operator;

use crate::error::Invariant;
use crate::physical_expr::PhysicalExpr;
use crate::physical_expr::expressions::{BinaryExpr, Column};

/// The number a float is ordered by: whole numbers in the total order of floats.
#[inline]
fn float_key(value: f64) -> i64 {
    let bits = value.to_bits() as i64;
    bits ^ (((bits >> 63) as u64) >> 1) as i64
}

/// The numbers a left column is ordered by that a right row admits: those from `least` to `most`, both
/// included, and none when `least` is over `most`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    least: i64,
    most: i64,
}

impl Span {
    const EVERY: Span = Span { least: i64::MIN, most: i64::MAX };
    const NONE: Span = Span { least: 0, most: -1 };

    /// The span narrowed to the numbers that are `asked` of the value whose numbers are `under` and `over`: the
    /// two are one but for a zero of floats, the zero below zero and the other.
    fn narrowed(self, asked: Operator, (under, over): (i64, i64)) -> Span {
        let (least, most) = match asked {
            Operator::GtEq => (Some(under), Some(i64::MAX)),
            Operator::Gt => (over.checked_add(1), Some(i64::MAX)),
            Operator::LtEq => (Some(i64::MIN), Some(over)),
            Operator::Lt => (Some(i64::MIN), under.checked_sub(1)),
            _ => (None, None),
        };
        match (least, most) {
            (Some(least), Some(most)) => {
                Span { least: self.least.max(least), most: self.most.min(most) }
            }
            _ => Span::NONE,
        }
    }
}

/// A left column the condition compares, and the span each right row admits of it.
#[derive(Debug)]
struct Compared {
    /// The column among the left ones.
    column: usize,
    /// Whether it is of floats; of whole numbers otherwise.
    floats: bool,
    /// For each right row, the numbers of the column it admits.
    spans: Vec<Span>,
}

/// One comparison of the condition: a left column, how it is asked to compare, and a right column.
type Term = (usize, Operator, usize);

/// The comparisons of the conjunction `expr`, each of a left column (below `left_columns`) with a right one;
/// false when a part of it is anything else.
fn terms(expr: &Rc<dyn PhysicalExpr>, left_columns: usize, out: &mut Vec<Term>) -> bool {
    let Some(binary) = expr.downcast_ref::<BinaryExpr>() else { return false };
    if *binary.op() == Operator::And {
        return terms(binary.left(), left_columns, out) && terms(binary.right(), left_columns, out);
    }
    if !matches!(binary.op(), Operator::Lt | Operator::LtEq | Operator::Gt | Operator::GtEq) {
        return false;
    }
    let (Some(first), Some(second)) =
        (binary.left().downcast_ref::<Column>(), binary.right().downcast_ref::<Column>())
    else {
        return false;
    };
    let (first, second) = (first.index(), second.index());
    let term = match (first.checked_sub(left_columns), second.checked_sub(left_columns)) {
        (None, Some(right)) => Some((first, *binary.op(), right)),
        // The right column first: the left one is asked the comparison the other way round.
        (Some(right), None) => binary.op().swap().map(|asked| (second, asked, right)),
        _ => None,
    };
    out.extend(term);
    term.is_some()
}

/// The condition of a nested loop join as the spans each right row admits of the left columns it compares.
#[derive(Debug)]
pub(super) struct Ranges {
    compared: Vec<Compared>,
    /// The rows of the right side.
    right_rows: usize,
    /// The numbers the floats of a left column are ordered by, of the rows asked last.
    keys: Vec<i64>,
}

#[cfg(test)]
thread_local! {
    /// The left values this thread's joins told inside or outside the span of a right row ([`told`]).
    static TOLD: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, the left values told inside or outside the span of a right row.
#[inline]
fn told(_values: usize) {
    #[cfg(test)]
    TOLD.with(|values| values.set(values.get() + _values as u64));
}

/// The left values this thread's joins told inside or outside the span of a right row, since it was last asked.
#[cfg(test)]
pub(super) fn values_told() -> u64 {
    TOLD.with(|values| values.replace(0))
}

impl Ranges {
    /// The condition `filter` over the pairs of `pairs`, whose first `left_columns` columns are the left ones, as
    /// the spans of the rows of `right`; `None` when it is not a conjunction of comparisons by `<`, `<=`, `>`
    /// or `>=` of a left column with a right one, both of whole numbers of 64 bits or both of floats of 64.
    pub(super) fn of(
        filter: &Rc<dyn PhysicalExpr>,
        pairs: &Schema,
        left_columns: usize,
        right: &RecordBatch,
    ) -> Option<Ranges> {
        let mut found = Vec::new();
        if !terms(filter, left_columns, &mut found) {
            return None;
        }
        let right_rows = right.num_rows();
        let mut compared: Vec<Compared> = Vec::new();
        for (column, asked, right_column) in found {
            let values = right.columns().get(right_column)?;
            let floats = match (pairs.fields().get(column)?.data_type(), values.data_type()) {
                (DataType::Float64, DataType::Float64) => true,
                (DataType::Int64, DataType::Int64) => false,
                _ => return None,
            };
            let at = match compared.iter().position(|kept| kept.column == column) {
                Some(at) => at,
                None => {
                    compared.push(Compared {
                        column,
                        floats,
                        spans: vec![Span::EVERY; right_rows],
                    });
                    compared.len() - 1
                }
            };
            // The numbers of the value of each right row: those of the two zeros for a zero of floats, which
            // SQL holds equal.
            let numbers: Vec<Option<(i64, i64)>> = match floats {
                true => {
                    let values = values.as_any().downcast_ref::<Float64Array>()?;
                    let of = |value: f64| match value == 0.0 {
                        true => (float_key(-0.0), float_key(0.0)),
                        false => (float_key(value), float_key(value)),
                    };
                    values.iter().map(|value| value.map(of)).collect()
                }
                false => {
                    let values = values.as_any().downcast_ref::<Int64Array>()?;
                    values.iter().map(|value| value.map(|value| (value, value))).collect()
                }
            };
            for (span, numbers) in compared[at].spans.iter_mut().zip(numbers) {
                // A right row without a value admits nothing: the comparison is NULL.
                *span = numbers.map_or(Span::NONE, |numbers| span.narrowed(asked, numbers));
            }
        }
        Some(Ranges { compared, right_rows, keys: Vec::new() })
    }

    /// For each right row, which rows of `left` the condition admits with it.
    pub(super) fn admitted(&mut self, left: &RecordBatch) -> Result<Vec<BooleanArray>> {
        let rows = left.num_rows();
        let mut admitted: Vec<Option<BooleanBuffer>> = vec![None; self.right_rows];
        for compared in &self.compared {
            let column = left.columns().get(compared.column).invariant("no left column")?;
            let numbers: &[i64] = match compared.floats {
                true => {
                    let values = column
                        .as_any()
                        .downcast_ref::<Float64Array>()
                        .invariant("a left column of another type")?
                        .values();
                    self.keys.clear();
                    self.keys.extend(values.iter().map(|value| float_key(*value)));
                    &self.keys
                }
                false => column
                    .as_any()
                    .downcast_ref::<Int64Array>()
                    .invariant("a left column of another type")?
                    .values(),
            };
            told(rows * self.right_rows);
            for (span, admitted) in compared.spans.iter().zip(admitted.iter_mut()) {
                // Inside the span: no further from its least number than its most is, as numbers without sign.
                let inside = match span.least <= span.most {
                    true => {
                        let (least, width) =
                            (span.least, span.most.wrapping_sub(span.least) as u64);
                        BooleanBuffer::collect_bool(rows, |row| {
                            numbers[row].wrapping_sub(least) as u64 <= width
                        })
                    }
                    false => BooleanBuffer::new_unset(rows),
                };
                // A left row without a value is admitted with no right row.
                let inside = match column.nulls() {
                    Some(nulls) => &inside & nulls.inner(),
                    None => inside,
                };
                *admitted = Some(match admitted.take() {
                    Some(so_far) => &so_far & &inside,
                    None => inside,
                });
            }
        }
        Ok(admitted
            .into_iter()
            .map(|admitted| {
                BooleanArray::new(admitted.unwrap_or_else(|| BooleanBuffer::new_set(rows)), None)
            })
            .collect())
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::array::ArrayRef;
    use teseladb_columns::datatypes::Field;
    use teseladb_sqlplan::common::ScalarValue;
    use teseladb_sqlplan::common::tree_node::{Transformed, TransformedResult, TreeNode};

    use super::*;
    use crate::physical_expr::expressions::{Literal, binary};

    const FLOATS: [Option<f64>; 14] = [
        Some(0.0),
        Some(-0.0),
        Some(1.5),
        Some(-1.5),
        Some(f64::NAN),
        None,
        Some(f64::INFINITY),
        Some(f64::NEG_INFINITY),
        Some(f64::MIN_POSITIVE),
        Some(-f64::MIN_POSITIVE),
        Some(f64::MAX),
        Some(f64::MIN),
        Some(100.0),
        Some(99.99),
    ];
    const WHOLE: [Option<i64>; 9] = [
        Some(0),
        Some(-1),
        Some(1),
        None,
        Some(i64::MAX),
        Some(i64::MIN),
        Some(i64::MAX - 1),
        Some(i64::MIN + 1),
        Some(100),
    ];

    /// The rows of `left` the expression `filter` admits with row `row` of `right`: the condition with that
    /// row's values in place of its columns, as the join asks it of a right side of few rows.
    fn by_the_expression(
        filter: &Rc<dyn PhysicalExpr>,
        left: &RecordBatch,
        right: &RecordBatch,
        row: usize,
    ) -> Vec<bool> {
        let left_columns = left.num_columns();
        let of_the_row = Rc::clone(filter)
            .transform_up(|node| match node.downcast_ref::<Column>() {
                Some(column) if column.index() >= left_columns => {
                    let values = right.column(column.index() - left_columns);
                    let value = ScalarValue::try_from_array(values.as_ref(), row)?;
                    let literal: Rc<dyn PhysicalExpr> = Rc::new(Literal::new(value));
                    Ok(Transformed::yes(literal))
                }
                _ => Ok(Transformed::no(node)),
            })
            .data()
            .expect("the condition of a row");
        let answers = of_the_row
            .evaluate(left)
            .expect("evaluated")
            .into_array(left.num_rows())
            .expect("answers");
        let answers = answers.as_any().downcast_ref::<BooleanArray>().expect("booleans");
        (0..left.num_rows()).map(|at| answers.is_valid(at) && answers.value(at)).collect()
    }

    /// Whatever the values of both sides, the rows a right row admits by its spans are those the expression
    /// admits: floats with their NaN of either sign, both zeros and the infinities, whole numbers up to the
    /// ends of their type, nulls on either side, each way of comparing with the columns in either order, and
    /// one, two or three comparisons over one or two left columns.
    #[test]
    fn the_spans_of_a_right_row_admit_the_left_rows_its_condition_admits() {
        let left_schema = Rc::new(Schema::new(vec![
            Field::new("x", DataType::Float64, true),
            Field::new("n", DataType::Int64, true),
        ]));
        let right_schema = Rc::new(Schema::new(vec![
            Field::new("lo", DataType::Float64, true),
            Field::new("hi", DataType::Float64, true),
            Field::new("from", DataType::Int64, true),
        ]));
        let pairs = Schema::new(
            left_schema
                .fields()
                .iter()
                .chain(right_schema.fields().iter())
                .cloned()
                .collect::<Vec<_>>(),
        );
        // Every float against every whole number on the left; on the right, every pair of floats with a whole
        // number that goes round its own values. Among the floats, a NaN whose sign is set, which their total
        // order has below every number.
        let negative_nan = f64::from_bits(f64::NAN.to_bits() | (1 << 63));
        let values: Vec<Option<f64>> = FLOATS.iter().copied().chain([Some(negative_nan)]).collect();
        let (many, few) = (values.len(), WHOLE.len());
        let floats = |of: &dyn Fn(usize) -> usize, rows: usize| -> ArrayRef {
            Rc::new(Float64Array::from(
                (0..rows).map(|at| values[of(at) % many]).collect::<Vec<Option<f64>>>(),
            ))
        };
        let whole = |of: &dyn Fn(usize) -> usize, rows: usize| -> ArrayRef {
            Rc::new(Int64Array::from(
                (0..rows).map(|at| WHOLE[of(at) % few]).collect::<Vec<Option<i64>>>(),
            ))
        };
        let left = RecordBatch::try_new(
            Rc::clone(&left_schema),
            vec![floats(&|at| at, many * few), whole(&|at| at / many, many * few)],
        )
        .expect("a batch");
        let right = RecordBatch::try_new(
            Rc::clone(&right_schema),
            vec![
                floats(&|at| at / many, many * many),
                floats(&|at| at, many * many),
                whole(&|at| at, many * many),
            ],
        )
        .expect("a batch");
        let column =
            |name: &str, index| -> Rc<dyn PhysicalExpr> { Rc::new(Column::new(name, index)) };
        let compare = |left: (&str, usize), op: Operator, right: (&str, usize)| {
            binary(column(left.0, left.1), op, column(right.0, right.1), &pairs)
                .expect("a comparison")
        };
        let both = |first: Rc<dyn PhysicalExpr>, second: Rc<dyn PhysicalExpr>| {
            binary(first, Operator::And, second, &pairs).expect("a conjunction")
        };
        let (x, n, lo, hi, from) = (("x", 0), ("n", 1), ("lo", 2), ("hi", 3), ("from", 4));
        let ordered = [Operator::Lt, Operator::LtEq, Operator::Gt, Operator::GtEq];
        let mut conditions: Vec<Rc<dyn PhysicalExpr>> = Vec::new();
        for op in ordered {
            conditions.push(compare(x, op, lo));
            conditions.push(compare(lo, op, x));
            conditions.push(compare(n, op, from));
            conditions.push(compare(from, op, n));
            for other in ordered {
                conditions.push(both(compare(x, op, lo), compare(x, other, hi)));
                conditions.push(both(compare(x, op, lo), compare(from, other, n)));
            }
        }
        conditions.push(both(
            both(compare(x, Operator::GtEq, lo), compare(x, Operator::Lt, hi)),
            compare(n, Operator::GtEq, from),
        ));
        for condition in &conditions {
            let mut ranges = Ranges::of(condition, &pairs, left.num_columns(), &right)
                .unwrap_or_else(|| panic!("{condition} is a condition of ranges"));
            let admitted = ranges.admitted(&left).expect("admitted");
            assert_eq!(admitted.len(), right.num_rows());
            for (row, admitted) in admitted.iter().enumerate() {
                assert_eq!(admitted.null_count(), 0);
                let admitted: Vec<bool> =
                    (0..left.num_rows()).map(|at| admitted.value(at)).collect();
                assert_eq!(
                    admitted,
                    by_the_expression(condition, &left, &right, row),
                    "{condition} with right row {row}"
                );
            }
        }
    }

    /// A condition that is anything else is left to the expression: an equality, another operator, a column
    /// against a literal, two columns of one side, and columns of other types.
    #[test]
    fn a_condition_that_is_not_of_ranges_has_none() {
        let pairs = Schema::new(vec![
            Field::new("x", DataType::Float64, true),
            Field::new("n", DataType::Int64, true),
            Field::new("lo", DataType::Float64, true),
            Field::new("from", DataType::Int64, true),
            Field::new("name", DataType::Utf8, true),
        ]);
        let right = RecordBatch::try_new(
            Rc::new(Schema::new(pairs.fields().iter().skip(2).cloned().collect::<Vec<_>>())),
            vec![
                Rc::new(Float64Array::from(vec![1.0])),
                Rc::new(Int64Array::from(vec![1])),
                Rc::new(teseladb_columns::array::StringArray::from(vec!["a"])),
            ],
        )
        .expect("a batch");
        let column =
            |name: &str, index| -> Rc<dyn PhysicalExpr> { Rc::new(Column::new(name, index)) };
        let literal: Rc<dyn PhysicalExpr> = Rc::new(Literal::new(ScalarValue::Float64(Some(1.0))));
        let refused: Vec<Rc<dyn PhysicalExpr>> = vec![
            binary(column("x", 0), Operator::Eq, column("lo", 2), &pairs).expect("an equality"),
            binary(column("x", 0), Operator::NotEq, column("lo", 2), &pairs)
                .expect("an inequality"),
            binary(column("x", 0), Operator::Lt, literal, &pairs).expect("against a literal"),
            binary(column("x", 0), Operator::Lt, column("n", 1), &pairs).expect("two left columns"),
            binary(column("lo", 2), Operator::Lt, column("from", 3), &pairs)
                .expect("two right columns"),
            binary(column("x", 0), Operator::Lt, column("from", 3), &pairs)
                .expect("a float and a whole"),
            binary(column("n", 1), Operator::Lt, column("name", 4), &pairs).expect("a text"),
            binary(
                binary(column("x", 0), Operator::Lt, column("lo", 2), &pairs)
                    .expect("a comparison"),
                Operator::Or,
                binary(column("n", 1), Operator::Lt, column("from", 3), &pairs)
                    .expect("a comparison"),
                &pairs,
            )
            .expect("a disjunction"),
            column("x", 0),
        ];
        for condition in &refused {
            assert!(Ranges::of(condition, &pairs, 2, &right).is_none(), "{condition}");
        }
    }
}
