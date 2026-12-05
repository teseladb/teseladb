//! The statements of a session (025 FR-041, data-model.md §1): a text analysed into its statements, the tables
//! each names, its parameters as BSON values, and a statement prepared once and run many times.

use std::borrow::Cow;
use std::rc::Rc;

use teseladb_bson::Value;
use teseladb_sqlparse::ast::Statement;
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;
use teseladb_sqlplan::common::{Result as PlanResult, ScalarValue, SqlError};
use teseladb_sqlplan::expr::LogicalPlan;
use teseladb_sqlplan::sql::resolve::resolve_table_references;
use teseladb_sqlplan::sql::scope::{StatementKind, kind_of};

use teseladb_bson::RawValue;
use teseladb_columns::array::{FixedSizeListArray, Float32Array};
use teseladb_sqlfn::scalar::vector::vector_element;

use crate::catalog::TableName;
use crate::types::{DATE_ZONE, VECTOR_SUBTYPE, read_vector, vector_len};

/// The most digits of a decimal parameter.
const DECIMAL_PRECISION: u8 = 38;

/// A statement analysed from its text.
#[derive(Debug, Clone)]
pub struct Analysed {
    statement: Statement,
    kind: StatementKind,
    /// The statement as parsed and the catalogue's tables it names without schema whose columns a rewrite reads,
    /// when there are any: a collection of the session's database with one of those names is what the name means,
    /// so the statement is normalized again over it ([`Analysed::statement_over`]).
    shadowable: Option<Rc<(Statement, Vec<String>)>>,
}

impl Analysed {
    /// The statements of `sql`, in their order; none for a text without one. The protocol's own syntax the BI tools
    /// write in their introspection is taken to the planner's terms ([`crate::introspection::syntax`]).
    pub fn parse_all(sql: &str) -> PlanResult<Vec<Self>> {
        let statements =
            Parser::parse_sql(&Dialect, sql).map_err(|e| SqlError::SQL(Box::new(e), None))?;
        Ok(statements
            .into_iter()
            .map(|mut statement| {
                let bare = crate::introspection::syntax::shadowable_tables(&statement);
                let shadowable = (!bare.is_empty()).then(|| Rc::new((statement.clone(), bare)));
                crate::introspection::syntax::normalize(&mut statement);
                Self { kind: kind_of(&statement), statement, shadowable }
            })
            .collect())
    }

    /// The statement.
    pub fn statement(&self) -> &Statement {
        &self.statement
    }

    /// The statement as it reads where `shadowed(table)` says the session's database has its own collection named
    /// like a catalogue table the statement writes without schema: normalized again with that collection's columns
    /// taken as its own; the statement itself when no such name is shadowed.
    pub fn statement_over(&self, shadowed: &dyn Fn(&str) -> bool) -> Cow<'_, Statement> {
        match &self.shadowable {
            Some(parsed) if parsed.1.iter().any(|table| shadowed(table)) => {
                let mut statement = parsed.0.clone();
                crate::introspection::syntax::normalize_over(&mut statement, shadowed);
                Cow::Owned(statement)
            }
            _ => Cow::Borrowed(&self.statement),
        }
    }

    /// What it is.
    pub fn kind(&self) -> StatementKind {
        self.kind
    }

    /// The tables it names, with the session's database for the names without one; common table expressions are
    /// not tables, and neither is a search function in `FROM` (026 FR-054), whose table its search gives.
    pub fn tables(&self, database: &str) -> PlanResult<Vec<TableName>> {
        let (tables, _) = resolve_table_references(&self.statement, false)?;
        let searches = search_calls(&self.statement);
        Ok(tables
            .iter()
            .filter(|table| {
                table.schema().is_some() || !searches.contains(&table.table().to_owned())
            })
            .map(|table| TableName::new(table.schema().unwrap_or(database), table.table()))
            .collect())
    }
}

/// The names of the table functions `statement` calls in `FROM` (the search functions and `chunks()`), as written.
fn search_calls(statement: &Statement) -> Vec<String> {
    use std::ops::ControlFlow;

    use teseladb_sqlparse::ast::{TableFactor, Visit, Visitor};

    struct Calls(Vec<String>);
    impl Visitor for Calls {
        type Break = ();
        fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
            let name = match factor {
                TableFactor::Table { name, args: Some(_), .. }
                | TableFactor::Function { name, .. } => {
                    name.0.last().map(|part| part.as_ident().value.clone())
                }
                _ => None,
            };
            if let Some(name) = name.filter(|name| crate::table_chunks::is_table_function(name)) {
                self.0.push(name);
            }
            ControlFlow::Continue(())
        }
    }
    let mut calls = Calls(Vec::new());
    let _ = statement.visit(&mut calls);
    calls.0
}

/// The scalar of a parameter's BSON value: integers are Int64, a date a Timestamp in UTC, an ObjectId its twelve
/// bytes, a decimal a Decimal128 at the scale of its text. A BSON vector (binary subtype 9, of any of its encodings)
/// or a non-empty array of numbers is a `VECTOR(n)` of Float32, the form a vector parameter takes in the `sql` command
/// and in `POST /v1/sql` (026 FR-050, contracts/sql-vector.md). A subdocument, another array and the other types are
/// refused.
pub fn scalar_of(value: &Value) -> PlanResult<ScalarValue> {
    if let Some(vector) = vector_of(value) {
        return Ok(vector);
    }
    Ok(match value {
        Value::Null | Value::Undefined => ScalarValue::Null,
        Value::Int32(v) => ScalarValue::Int64(Some(i64::from(*v))),
        Value::Int64(v) => ScalarValue::Int64(Some(*v)),
        Value::Double(v) => ScalarValue::Float64(Some(*v)),
        Value::String(v) => ScalarValue::Utf8(Some(v.clone())),
        Value::Boolean(v) => ScalarValue::Boolean(Some(*v)),
        Value::DateTime(v) => ScalarValue::TimestampMillisecond(Some(*v), Some(DATE_ZONE.into())),
        Value::ObjectId(v) => ScalarValue::FixedSizeBinary(12, Some(v.to_vec())),
        Value::Binary { bytes, .. } => ScalarValue::Binary(Some(bytes.clone())),
        Value::Decimal128(v) => {
            let text = v.to_string();
            let (digits, scale) = decimal_digits(&text).ok_or_else(|| {
                SqlError::Plan(format!("the parameter {text} is not a decimal of 38 digits"))
            })?;
            ScalarValue::Decimal128(Some(digits), DECIMAL_PRECISION, scale)
        }
        other => {
            return Err(SqlError::Plan(format!("a parameter cannot be a {}", type_name(other))));
        }
    })
}

/// The `VECTOR(n)` of a parameter that is a vector: a BSON vector, its components read as Float32 as a column reads
/// them, or a non-empty array of numbers. `None` for any other value.
fn vector_of(value: &Value) -> Option<ScalarValue> {
    let components: Vec<f32> = match value {
        Value::Binary { subtype: VECTOR_SUBTYPE, bytes } => {
            let raw = RawValue::Binary { subtype: VECTOR_SUBTYPE, bytes };
            let mut out = vec![0.0; vector_len(&raw)?];
            read_vector(&raw, &mut out).then_some(out)?
        }
        Value::Array(items) if !items.is_empty() => items
            .iter()
            .map(|item| match item {
                Value::Double(v) => Some(*v as f32),
                Value::Int32(v) => Some(*v as f32),
                Value::Int64(v) => Some(*v as f32),
                _ => None,
            })
            .collect::<Option<_>>()?,
        _ => return None,
    };
    let n = i32::try_from(components.len()).ok().filter(|n| *n > 0)?;
    let values = Rc::new(Float32Array::from(components));
    let list = FixedSizeListArray::try_new(vector_element(), n, values, None).ok()?;
    Some(ScalarValue::FixedSizeList(Rc::new(list)))
}

/// The name of a BSON type, for an error.
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Document(_) => "subdocument",
        Value::Array(_) => "array",
        _ => "value of this type",
    }
}

/// The digits and the scale of a decimal text, such as `12.50` (1250, 2) or `1.2E+3` (1200, 0).
fn decimal_digits(text: &str) -> Option<(i128, i8)> {
    let (mantissa, exponent) = match text.find(['E', 'e']) {
        Some(at) => (&text[..at], text[at + 1..].parse::<i32>().ok()?),
        None => (text, 0),
    };
    let (negative, unsigned) = match mantissa.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, mantissa.strip_prefix('+').unwrap_or(mantissa)),
    };
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let mut digits: i128 = 0;
    for c in whole.bytes().chain(fraction.bytes()) {
        if !c.is_ascii_digit() {
            return None;
        }
        digits = digits.checked_mul(10)?.checked_add(i128::from(c - b'0'))?;
    }
    let mut scale = i32::try_from(fraction.len()).ok()? - exponent;
    if scale < 0 {
        digits = digits.checked_mul(10_i128.checked_pow(u32::try_from(-scale).ok()?)?)?;
        scale = 0;
    }
    if digits >= 10_i128.pow(u32::from(DECIMAL_PRECISION)) || scale > i32::from(DECIMAL_PRECISION) {
        return None;
    }
    Some((if negative { -digits } else { digits }, i8::try_from(scale).ok()?))
}

/// The scalars of a statement's parameters.
pub fn scalars_of(params: &[Value]) -> PlanResult<Vec<ScalarValue>> {
    params.iter().map(scalar_of).collect()
}

/// A statement prepared once: analysed and, when it is planned, planned with its parameters still to bind.
#[derive(Debug, Clone)]
pub struct Prepared {
    analysed: Rc<Analysed>,
    plan: Option<LogicalPlan>,
}

impl Prepared {
    /// The statement `analysed`, with its plan when it has one.
    pub fn new(analysed: Analysed, plan: Option<LogicalPlan>) -> Self {
        Self { analysed: Rc::new(analysed), plan }
    }

    /// The statement.
    pub fn analysed(&self) -> &Analysed {
        &self.analysed
    }

    /// Its plan with the parameters still to bind, for a statement the node runs.
    pub fn plan(&self) -> Option<&LogicalPlan> {
        self.plan.as_ref()
    }

    /// The type of each parameter (`$1`, `$2`...) as the plan infers it, `None` where it cannot.
    pub fn param_types(&self) -> Vec<Option<teseladb_columns::datatypes::DataType>> {
        let Some(plan) = &self.plan else { return Vec::new() };
        let Ok(types) = plan.get_parameter_types() else { return Vec::new() };
        by_number(types)
    }
}

/// The types of a plan's parameters (`$1`, `$2`…) by name, as a list by number: `None` where the plan cannot infer
/// one and for a number the statement skips (`$1`, `$3`), up to its highest; a parameter of another name is not
/// counted.
pub fn by_number(
    types: impl IntoIterator<Item = (String, Option<teseladb_columns::datatypes::DataType>)>,
) -> Vec<Option<teseladb_columns::datatypes::DataType>> {
    let numbered: Vec<(usize, Option<_>)> = types
        .into_iter()
        .filter_map(|(name, ty)| Some((name.strip_prefix('$')?.parse::<usize>().ok()?, ty)))
        .filter(|(number, _)| *number > 0)
        .collect();
    let count = numbered.iter().map(|(number, _)| *number).max().unwrap_or(0);
    let mut out = vec![None; count];
    for (number, ty) in numbered {
        out[number - 1] = ty;
    }
    out
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::datatypes::{DataType, Field, Schema};
    use teseladb_sqlplan::sql::planner::SqlToRel;

    use super::*;
    use crate::catalog::StatementCatalog;

    #[test]
    fn a_decimal_text_gives_its_digits_and_scale_or_nothing_past_38_digits() {
        assert_eq!(decimal_digits("12.50"), Some((1250, 2)));
        assert_eq!(decimal_digits("1.2E+3"), Some((1200, 0)));
        assert_eq!(decimal_digits("-0.5"), Some((-5, 1)));
        assert_eq!(decimal_digits("+7"), Some((7, 0)));
        // No digits, a character that is not one, too many digits or too large a scale.
        assert_eq!(decimal_digits("."), None);
        assert_eq!(decimal_digits("1x"), None);
        assert_eq!(decimal_digits("1E+38"), None);
        assert_eq!(decimal_digits("1E-39"), None);
        assert_eq!(decimal_digits("1Ex"), None);
    }

    #[test]
    fn a_decimal_parameter_that_is_not_a_number_is_refused() {
        let nan = Value::Decimal128(teseladb_bson::Decimal128::nan());
        let error = scalar_of(&nan).unwrap_err();
        assert!(error.to_string().contains("is not a decimal of 38 digits"), "{error}");
        let ok = Value::Decimal128("-1.25".parse().unwrap());
        assert_eq!(
            scalar_of(&ok).unwrap(),
            ScalarValue::Decimal128(Some(-125), DECIMAL_PRECISION, 2)
        );
    }

    #[test]
    fn a_text_that_does_not_parse_is_a_syntax_error() {
        let error = Analysed::parse_all("SELEC 1").unwrap_err();
        assert!(matches!(error, SqlError::SQL(..)), "{error}");
    }

    #[test]
    fn a_prepared_statement_without_a_plan_or_with_conflicting_parameters_has_no_types() {
        let analysed = Analysed::parse_all("SELECT 1").unwrap().remove(0);
        let prepared = Prepared::new(analysed.clone(), None);
        assert!(prepared.plan().is_none());
        assert_eq!(prepared.analysed().statement(), analysed.statement());
        assert!(prepared.param_types().is_empty());

        let schema = Schema::new(vec![
            Field::new("a", DataType::Int64, true),
            Field::new("b", DataType::Utf8, true),
        ]);
        let catalog =
            StatementCatalog::new("shop").with_table(TableName::new("shop", "t"), &schema);
        let plan_of = |sql: &str| {
            let analysed = Analysed::parse_all(sql).unwrap().remove(0);
            let plan = SqlToRel::new(&catalog).sql_statement_to_plan(analysed.statement().clone());
            Prepared::new(analysed, Some(plan.unwrap()))
        };
        assert_eq!(
            plan_of("SELECT a FROM t WHERE a = $1 AND b = $2").param_types(),
            vec![Some(DataType::Int64), Some(DataType::Utf8)]
        );
        // `$1` compared with a number and with a text has two types: none is told.
        assert!(plan_of("SELECT a FROM t WHERE a = $1 AND b = $1").param_types().is_empty());
    }
}
