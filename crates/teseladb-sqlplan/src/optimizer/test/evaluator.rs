//! What the tests of the rules evaluate constants with, in place of the physical expressions of the execution:
//! the scalar values of literals, casts, arithmetic, comparisons, logic, `CASE`, `IN` and `BETWEEN`, with the nulls
//! of SQL. A column is a null, which is what the rules evaluate against. Anything else is an error, and the rules
//! keep such an expression as it is.

use std::cmp::Ordering;
use std::fmt;
use std::rc::Rc;

use teseladb_columns::array::RecordBatch;
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema};

use crate::common::error::_not_impl_err as not_impl_err;
use crate::common::{DFSchema, Result, ScalarValue};
use crate::expr::execution_props::ExecutionProps;
use crate::expr::expr::{Between, BinaryExpr, Case, InList};
use crate::expr::physical_planning_context::PhysicalPlanningContext;
use crate::expr::{ColumnarValue, Expr, Operator};
use crate::physical_common::physical_expr::PhysicalExpr;

thread_local! {
    /// The batch and the row being evaluated, when the expression reads real columns.
    static ROW: std::cell::RefCell<Option<(RecordBatch, usize)>> = const { std::cell::RefCell::new(None) };
}

fn column(name: &str) -> Result<ScalarValue> {
    ROW.with(|current| match &*current.borrow() {
        Some((batch, row)) => match batch.column_by_name(name) {
            Some(array) => ScalarValue::try_from_array(array.as_ref(), *row),
            None => Ok(ScalarValue::Null),
        },
        None => Ok(ScalarValue::Null),
    })
}

/// The physical expression of the tests: the logical expression, evaluated as a scalar.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Scalar(Expr);

impl fmt::Display for Scalar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl PhysicalExpr for Scalar {
    fn return_field(&self, _input_schema: &Schema) -> Result<FieldRef> {
        let value = evaluate(&self.0)?;
        Ok(Rc::new(Field::new(self.0.to_string(), value.data_type(), true)))
    }

    fn evaluate(&self, batch: &RecordBatch) -> Result<ColumnarValue> {
        let reads_columns =
            batch.schema().fields().iter().any(|f| !matches!(f.name().as_str(), "." | "?"));
        if !reads_columns {
            return evaluate(&self.0).map(ColumnarValue::Scalar);
        }
        // A batch of real columns is evaluated row by row, each column read at its row.
        let values = (0..batch.num_rows())
            .map(|row| {
                ROW.with(|current| *current.borrow_mut() = Some((batch.clone(), row)));
                let value = evaluate(&self.0);
                ROW.with(|current| *current.borrow_mut() = None);
                value
            })
            .collect::<Result<Vec<_>>>()?;
        ScalarValue::iter_to_array(values).map(ColumnarValue::Array)
    }

    fn children(&self) -> Vec<&Rc<dyn PhysicalExpr>> {
        vec![]
    }

    fn with_new_children(
        self: Rc<Self>,
        _children: Vec<Rc<dyn PhysicalExpr>>,
    ) -> Result<Rc<dyn PhysicalExpr>> {
        Ok(self)
    }

    fn fmt_sql(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// The physical expression of `expr` for the tests.
pub(crate) fn create(
    expr: &Expr,
    _schema: &DFSchema,
    _props: &ExecutionProps,
    _context: &PhysicalPlanningContext,
) -> Result<Rc<dyn PhysicalExpr>> {
    Ok(Rc::new(Scalar(expr.clone())))
}

fn boolean(value: Option<bool>) -> ScalarValue {
    ScalarValue::Boolean(value)
}

fn as_bool(value: &ScalarValue) -> Result<Option<bool>> {
    match value {
        ScalarValue::Boolean(b) => Ok(*b),
        ScalarValue::Null => Ok(None),
        other => not_impl_err!("{other} is not a boolean"),
    }
}

/// Two values made of one type, the wider of theirs, as the planner coerced them.
fn aligned(left: ScalarValue, right: ScalarValue) -> Result<(ScalarValue, ScalarValue)> {
    let (lt, rt) = (left.data_type(), right.data_type());
    if lt == rt || left.is_null() || right.is_null() {
        return Ok((left, right));
    }
    match crate::expr_common::type_coercion::binary::comparison_coercion(&lt, &rt) {
        Some(common) => Ok((left.cast_to(&common)?, right.cast_to(&common)?)),
        None => not_impl_err!("{lt} and {rt} have no common type"),
    }
}

fn compare(left: ScalarValue, right: ScalarValue) -> Result<Option<Ordering>> {
    if left.is_null() || right.is_null() {
        return Ok(None);
    }
    let (left, right) = aligned(left, right)?;
    match left.partial_cmp(&right) {
        Some(order) => Ok(Some(order)),
        None => not_impl_err!("{left} and {right} do not compare"),
    }
}

fn binary(op: Operator, left: ScalarValue, right: ScalarValue) -> Result<ScalarValue> {
    use Operator::*;
    match op {
        And => {
            let (l, r) = (as_bool(&left)?, as_bool(&right)?);
            Ok(boolean(match (l, r) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            }))
        }
        Or => {
            let (l, r) = (as_bool(&left)?, as_bool(&right)?);
            Ok(boolean(match (l, r) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            }))
        }
        Eq | NotEq | Lt | LtEq | Gt | GtEq => {
            let order = compare(left, right)?;
            Ok(boolean(order.map(|order| match op {
                Eq => order == Ordering::Equal,
                NotEq => order != Ordering::Equal,
                Lt => order == Ordering::Less,
                LtEq => order != Ordering::Greater,
                Gt => order == Ordering::Greater,
                _ => order != Ordering::Less,
            })))
        }
        IsDistinctFrom | IsNotDistinctFrom => {
            let same = match (left.is_null(), right.is_null()) {
                (true, true) => true,
                (false, false) => compare(left, right)? == Some(Ordering::Equal),
                _ => false,
            };
            Ok(boolean(Some(same == (op == IsNotDistinctFrom))))
        }
        Plus | Minus | Multiply | Divide | Modulo => {
            if left.is_null() || right.is_null() {
                let data_type = if left.is_null() { right.data_type() } else { left.data_type() };
                return ScalarValue::try_from(&data_type);
            }
            // A date and a whole number of days.
            if let (Plus | Minus, ScalarValue::IntervalMonthDayNano(Some(interval))) = (op, &right)
                && interval.months == 0
                && interval.nanoseconds == 0
            {
                let days = if op == Minus { -interval.days } else { interval.days };
                match left {
                    ScalarValue::Date32(Some(date)) => {
                        return Ok(ScalarValue::Date32(Some(date + days)));
                    }
                    ScalarValue::Date64(Some(millis)) => {
                        return Ok(ScalarValue::Date64(Some(
                            millis + i64::from(days) * 86_400_000,
                        )));
                    }
                    _ => {}
                }
            }
            let (left, right) = aligned(left, right)?;
            match op {
                Plus => left.add_checked(right),
                Minus => left.sub_checked(right),
                Multiply => left.mul_checked(right),
                Divide => left.div(right),
                _ => left.rem(right),
            }
        }
        RegexMatch | RegexIMatch | RegexNotMatch | RegexNotIMatch => match (left, right) {
            (ScalarValue::Utf8(Some(text)), ScalarValue::Utf8(Some(pattern))) => {
                let fold = matches!(op, RegexIMatch | RegexNotIMatch);
                let (text, pattern) = if fold {
                    (text.to_lowercase(), pattern.to_lowercase())
                } else {
                    (text, pattern)
                };
                let matched = regex_matches(&text, &pattern)?;
                Ok(boolean(Some(matched != matches!(op, RegexNotMatch | RegexNotIMatch))))
            }
            (l, r) if l.is_null() || r.is_null() => Ok(boolean(None)),
            (l, r) => not_impl_err!("{l} ~ {r}"),
        },
        StringConcat => match (left, right) {
            (ScalarValue::Utf8(Some(l)), ScalarValue::Utf8(Some(r))) => {
                Ok(ScalarValue::Utf8(Some(l + &r)))
            }
            (l, r) if l.is_null() || r.is_null() => Ok(ScalarValue::Utf8(None)),
            (l, r) => not_impl_err!("{l} || {r}"),
        },
        other => not_impl_err!("the tests do not evaluate {other}"),
    }
}

fn case(case: &Case) -> Result<ScalarValue> {
    let base = case.expr.as_deref().map(evaluate).transpose()?;
    for (when, then) in &case.when_then_expr {
        let when = evaluate(when)?;
        let hit = match &base {
            Some(base) => compare(base.clone(), when)? == Some(Ordering::Equal),
            None => as_bool(&when)? == Some(true),
        };
        if hit {
            return evaluate(then);
        }
    }
    match &case.else_expr {
        Some(otherwise) => evaluate(otherwise),
        None => {
            let then = evaluate(&case.when_then_expr[0].1)?;
            ScalarValue::try_from(&then.data_type())
        }
    }
}

fn in_list(in_list: &InList) -> Result<ScalarValue> {
    let value = evaluate(&in_list.expr)?;
    // Nothing is in an empty list, not even a null.
    if in_list.list.is_empty() {
        return Ok(boolean(Some(in_list.negated)));
    }
    if value.is_null() {
        return Ok(boolean(None));
    }
    let mut saw_null = false;
    for item in &in_list.list {
        match compare(value.clone(), evaluate(item)?)? {
            Some(Ordering::Equal) => return Ok(boolean(Some(!in_list.negated))),
            None => saw_null = true,
            Some(_) => {}
        }
    }
    Ok(boolean(if saw_null { None } else { Some(in_list.negated) }))
}

fn between(between: &Between) -> Result<ScalarValue> {
    let value = evaluate(&between.expr)?;
    let low = binary(Operator::GtEq, value.clone(), evaluate(&between.low)?)?;
    let high = binary(Operator::LtEq, value, evaluate(&between.high)?)?;
    let inside = binary(Operator::And, low, high)?;
    if between.negated { not(inside) } else { Ok(inside) }
}

/// Whether a pattern of literals, `.`, `*`, `+`, `?`, `^` and `$` matches somewhere in a text; any other piece is
/// not evaluated by the tests.
fn regex_matches(text: &str, pattern: &str) -> Result<bool> {
    if pattern.chars().any(|c| matches!(c, '[' | '(' | '|' | '{' | '\\')) {
        return not_impl_err!("the tests do not evaluate the pattern {pattern}");
    }
    let text: Vec<char> = text.chars().collect();
    let pattern: Vec<char> = pattern.chars().collect();
    if let Some(rest) = pattern.strip_prefix(&['^']) {
        return Ok(matches_here(&text, rest));
    }
    Ok((0..=text.len()).any(|start| matches_here(&text[start..], &pattern)))
}

fn matches_here(text: &[char], pattern: &[char]) -> bool {
    match pattern {
        [] => true,
        ['$'] => text.is_empty(),
        [c, op @ ('*' | '+' | '?'), rest @ ..] => {
            let fits = |t: &char| *c == '.' || t == c;
            let most = text.iter().take_while(|t| fits(t)).count();
            let least = usize::from(*op == '+');
            let most = if *op == '?' { most.min(1) } else { most };
            (least..=most).rev().any(|taken| matches_here(&text[taken..], rest))
        }
        [c, rest @ ..] => match text.split_first() {
            Some((t, tail)) if *c == '.' || t == c => matches_here(tail, rest),
            _ => false,
        },
    }
}

/// Whether `LIKE` matches: `%` is any run of characters and `_` any one.
fn like_matches(text: &[char], pattern: &[char]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some(('%', rest)) => (0..=text.len()).any(|skip| like_matches(&text[skip..], rest)),
        Some((p, rest)) => match text.split_first() {
            Some((t, tail)) if *p == '_' || p == t => like_matches(tail, rest),
            _ => false,
        },
    }
}

fn like(like: &crate::expr::expr::Like) -> Result<ScalarValue> {
    match (evaluate(&like.expr)?, evaluate(&like.pattern)?) {
        (ScalarValue::Utf8(Some(text)), ScalarValue::Utf8(Some(pattern)))
            if like.escape_char.is_none() =>
        {
            let fold = |s: String| if like.case_insensitive { s.to_lowercase() } else { s };
            let text: Vec<char> = fold(text).chars().collect();
            let pattern: Vec<char> = fold(pattern).chars().collect();
            Ok(boolean(Some(like_matches(&text, &pattern) != like.negated)))
        }
        (l, r) if l.is_null() || r.is_null() => Ok(boolean(None)),
        (l, r) => not_impl_err!("{l} LIKE {r}"),
    }
}

fn not(value: ScalarValue) -> Result<ScalarValue> {
    Ok(boolean(as_bool(&value)?.map(|b| !b)))
}

/// The value of an expression that reads no column but nulls.
pub(crate) fn evaluate(expr: &Expr) -> Result<ScalarValue> {
    match expr {
        Expr::Literal(value, _) => Ok(value.clone()),
        Expr::Column(c) => column(&c.name),
        Expr::Alias(alias) => evaluate(&alias.expr),
        Expr::Cast(cast) => evaluate(&cast.expr)?.cast_to(cast.field.data_type()),
        Expr::TryCast(cast) => Ok(evaluate(&cast.expr)?
            .cast_to(cast.field.data_type())
            .or_else(|_| ScalarValue::try_from(cast.field.data_type()))?),
        Expr::BinaryExpr(BinaryExpr { left, op, right }) => {
            binary(*op, evaluate(left)?, evaluate(right)?)
        }
        Expr::Not(inner) => not(evaluate(inner)?),
        Expr::Negative(inner) => {
            let value = evaluate(inner)?;
            if value.is_null() { Ok(value) } else { value.arithmetic_negate() }
        }
        Expr::IsNull(inner) => Ok(boolean(Some(evaluate(inner)?.is_null()))),
        Expr::IsNotNull(inner) => Ok(boolean(Some(!evaluate(inner)?.is_null()))),
        Expr::IsTrue(inner) => Ok(boolean(Some(as_bool(&evaluate(inner)?)? == Some(true)))),
        Expr::IsFalse(inner) => Ok(boolean(Some(as_bool(&evaluate(inner)?)? == Some(false)))),
        Expr::IsUnknown(inner) => Ok(boolean(Some(as_bool(&evaluate(inner)?)?.is_none()))),
        Expr::IsNotTrue(inner) => Ok(boolean(Some(as_bool(&evaluate(inner)?)? != Some(true)))),
        Expr::IsNotFalse(inner) => Ok(boolean(Some(as_bool(&evaluate(inner)?)? != Some(false)))),
        Expr::IsNotUnknown(inner) => Ok(boolean(Some(as_bool(&evaluate(inner)?)?.is_some()))),
        Expr::Case(c) => case(c),
        Expr::InList(list) => in_list(list),
        Expr::Between(b) => between(b),
        Expr::Like(l) => like(l),
        other => not_impl_err!("the tests do not evaluate {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expr::{col, lit, when};

    #[test]
    fn the_tests_evaluate_constants_with_the_nulls_of_sql() -> Result<()> {
        assert_eq!(evaluate(&(lit(1i64) + lit(2i64)))?, ScalarValue::Int64(Some(3)));
        assert_eq!(evaluate(&lit(1i64).lt(lit(2i64)))?, ScalarValue::Boolean(Some(true)));
        assert_eq!(evaluate(&col("a").eq(lit(1i64)))?, ScalarValue::Boolean(None));
        assert_eq!(evaluate(&col("a").is_null())?, ScalarValue::Boolean(Some(true)));
        assert_eq!(
            evaluate(&lit(false).and(col("a").eq(lit(1i64))))?,
            ScalarValue::Boolean(Some(false))
        );
        assert_eq!(
            evaluate(&when(lit(true), lit(5i64)).otherwise(lit(6i64))?)?,
            ScalarValue::Int64(Some(5))
        );
        assert_eq!(
            evaluate(&lit(2i64).in_list(vec![lit(1i64), lit(2i64)], false))?,
            ScalarValue::Boolean(Some(true))
        );
        assert_eq!(
            evaluate(&crate::expr::cast(lit("7"), DataType::Int32))?,
            ScalarValue::Int32(Some(7))
        );
        assert!(
            evaluate(&Expr::ScalarVariable(
                Rc::new(Field::new("x", DataType::Int32, true)),
                vec![]
            ))
            .is_err()
        );
        Ok(())
    }
}
