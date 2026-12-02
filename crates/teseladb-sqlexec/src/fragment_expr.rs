//! The expressions of a leaf fragment and the physical expressions of the node (025 FR-044,
//! `contracts/exchange-frames.md`): [`spec_of`] writes a physical expression of the planner as its [`ExprSpec`], and
//! [`physical_of`] makes it physical again on the node that runs the fragment, against the schema of the columns the
//! fragment reads.
//!
//! The functions of the node travel by their name, with their arguments. The other kinds of expression travel as a
//! call whose name starts with `$`, which no function's name does: `$` and the operator for a binary operator (`$+`,
//! `$AND`, `$IS DISTINCT FROM`), `$not`, `$negative`, `$is_null`, `$is_not_null`, `$cast` and `$try_cast` (the
//! expression, then the type, the nullability and the name of the target as literals), `$in` and `$not_in` (the
//! expression, then the list), `$like`, `$ilike`, `$not_like` and `$not_ilike` (the expression and the pattern),
//! `$similar` (a `SIMILAR TO` whose pattern is not a literal), and `$case` (a literal that says whether it has a
//! base expression and an `ELSE`, then the base, the pairs of `WHEN` and `THEN`, and the `ELSE`). A literal of a type
//! other than a boolean, a 64-bit integer, a double, a string or bytes travels with its type and as one row of the
//! node's row format.
//!
//! What a fragment cannot carry is refused with `CommandNotSupported`, and its operator stays at the coordinator:
//! the scalar subqueries (their values are the coordinator's), the higher-order functions with their lambdas, the
//! volatile functions (each fragment would draw other values than the statement, FR-040), and literals or casts with
//! metadata of their field.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::str::FromStr;

use teseladb_columns::array::ArrayRef;
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema};
use teseladb_columns::row::{RowConverter, SortField};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::format::DEFAULT_CAST_OPTIONS;
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::type_coercion::functions::fields_with_udf;
use teseladb_sqlplan::expr::{AggregateUDF, Operator, ScalarUDF};
use teseladb_sqlplan::expr_common::signature::Volatility;

use crate::error::{self, Invariant};
use crate::fragment::{ExprSpec, Literal};
use crate::physical_expr::expressions::{
    BinaryExpr, CaseExpr, CastExpr, Column, InListExpr, IsNotNullExpr, IsNullExpr, LikeExpr,
    Literal as LiteralExpr, NegativeExpr, NotExpr, SqlSimilarToPattern, TryCastExpr, binary, case,
    cast_with_target_field, in_list, is_not_null, is_null, like, negative, not,
    try_cast_with_target_field,
};
use crate::physical_expr::{PhysicalExpr, ScalarFunctionExpr};

/// Every operator of a binary expression, to read one back by its name.
const OPERATORS: [Operator; 43] = [
    Operator::Eq,
    Operator::NotEq,
    Operator::Lt,
    Operator::LtEq,
    Operator::Gt,
    Operator::GtEq,
    Operator::Plus,
    Operator::Minus,
    Operator::Multiply,
    Operator::Divide,
    Operator::Modulo,
    Operator::And,
    Operator::Or,
    Operator::IsDistinctFrom,
    Operator::IsNotDistinctFrom,
    Operator::RegexMatch,
    Operator::RegexIMatch,
    Operator::RegexNotMatch,
    Operator::RegexNotIMatch,
    Operator::LikeMatch,
    Operator::ILikeMatch,
    Operator::NotLikeMatch,
    Operator::NotILikeMatch,
    Operator::BitwiseAnd,
    Operator::BitwiseOr,
    Operator::BitwiseXor,
    Operator::BitwiseShiftRight,
    Operator::BitwiseShiftLeft,
    Operator::StringConcat,
    Operator::AtArrow,
    Operator::ArrowAt,
    Operator::Arrow,
    Operator::LongArrow,
    Operator::HashArrow,
    Operator::HashLongArrow,
    Operator::AtAt,
    Operator::IntegerDivide,
    Operator::HashMinus,
    Operator::AtQuestion,
    Operator::Question,
    Operator::QuestionAnd,
    Operator::QuestionPipe,
    Operator::Colon,
];

const NOT: &str = "$not";
const NEGATIVE: &str = "$negative";
const IS_NULL: &str = "$is_null";
const IS_NOT_NULL: &str = "$is_not_null";
const CAST: &str = "$cast";
const TRY_CAST: &str = "$try_cast";
const IN: &str = "$in";
const NOT_IN: &str = "$not_in";
const LIKE: &str = "$like";
const ILIKE: &str = "$ilike";
const NOT_LIKE: &str = "$not_like";
const NOT_ILIKE: &str = "$not_ilike";
const SIMILAR: &str = "$similar";
const CASE: &str = "$case";
/// Bits of the first argument of `$case`.
const CASE_HAS_BASE: i64 = 1;
const CASE_HAS_ELSE: i64 = 2;

/// Whether `name` names a kind of expression rather than a function.
pub fn is_structural(name: &str) -> bool {
    name.starts_with('$')
}

/// The scalar and aggregate functions of the node by their names and aliases, which a fragment's calls are looked up
/// in.
#[derive(Debug, Clone, Default)]
pub struct NodeFunctions {
    scalars: BTreeMap<String, Rc<ScalarUDF>>,
    aggregates: BTreeMap<String, Rc<AggregateUDF>>,
}

impl NodeFunctions {
    /// The same functions, with `functions` in place of those of their names (the statement's seeded `random()`
    /// and `uuid()`).
    pub fn with_functions(mut self, functions: Vec<Rc<ScalarUDF>>) -> Self {
        for function in functions {
            self.insert(function);
        }
        self
    }

    fn insert(&mut self, function: Rc<ScalarUDF>) {
        for name in
            std::iter::once(function.name()).chain(function.aliases().iter().map(String::as_str))
        {
            self.scalars.insert(name.to_owned(), Rc::clone(&function));
        }
    }

    /// The function `name`.
    pub fn get(&self, name: &str) -> Option<&Rc<ScalarUDF>> {
        self.scalars.get(name)
    }

    /// The aggregate function `name`.
    pub fn aggregate(&self, name: &str) -> Option<&Rc<AggregateUDF>> {
        self.aggregates.get(name)
    }

    /// Whether the node knows `name`: a function, an aggregate function, or a kind of expression.
    pub fn knows(&self, name: &str) -> bool {
        is_structural(name) || self.scalars.contains_key(name) || self.aggregates.contains_key(name)
    }
}

/// Every scalar and aggregate function of the node.
pub fn node_functions() -> NodeFunctions {
    let mut functions = NodeFunctions::default();
    for function in teseladb_sqlfn::scalar::all_default_functions()
        .into_iter()
        .chain(teseladb_sqlfn::scalar::nested::all_default_nested_functions())
    {
        functions.insert(function);
    }
    for function in teseladb_sqlfn::aggregate::all_default_aggregate_functions() {
        for name in
            std::iter::once(function.name()).chain(function.aliases().iter().map(String::as_str))
        {
            functions.aggregates.insert(name.to_owned(), Rc::clone(&function));
        }
    }
    functions
}

fn refused(what: impl std::fmt::Display) -> SqlError {
    error::not_supported(format!("a fragment cannot carry {what}"))
}

fn call(name: impl Into<String>, args: Vec<ExprSpec>) -> ExprSpec {
    ExprSpec::Call { name: name.into(), args }
}

fn text(value: impl Into<String>) -> ExprSpec {
    ExprSpec::Literal(Literal::Utf8(value.into()))
}

/// The name of `data_type` that reads back as it; refused when it does not.
fn type_name(data_type: &DataType) -> Result<String> {
    let name = data_type.to_string();
    match DataType::from_str(&name) {
        Ok(back) if &back == data_type => Ok(name),
        _ => Err(refused(format!("a value of type {data_type}"))),
    }
}

fn row_converter(data_type: &DataType) -> Result<RowConverter> {
    Ok(RowConverter::new(vec![SortField::new(data_type.clone())])?)
}

/// The literal of a fragment specification for `value`, which [`scalar_of`] gives back exact: a dynamic filter's bound
/// travels so (025 FR-052).
///
/// # Errors
///
/// A value of a type the specification cannot name.
pub fn literal_of_value(value: &ScalarValue) -> Result<Literal> {
    literal_spec(value)
}

fn literal_spec(value: &ScalarValue) -> Result<Literal> {
    Ok(match value {
        ScalarValue::Null => Literal::Null,
        ScalarValue::Boolean(Some(value)) => Literal::Boolean(*value),
        ScalarValue::Int64(Some(value)) => Literal::Int64(*value),
        ScalarValue::Float64(Some(value)) => Literal::Float64(*value),
        ScalarValue::Utf8(Some(value)) => Literal::Utf8(value.clone()),
        ScalarValue::Binary(Some(value)) => Literal::Binary(value.clone()),
        other => {
            let data_type = other.data_type();
            let name = type_name(&data_type)?;
            let array = other.to_array_of_size(1)?;
            let rows = row_converter(&data_type)?.convert_columns(&[array])?;
            Literal::Typed { data_type: name, row: rows.row(0).data().to_vec() }
        }
    })
}

/// The value of `literal`.
///
/// # Errors
///
/// A typed literal whose type the node does not know.
pub fn scalar_of(literal: &Literal) -> Result<ScalarValue> {
    Ok(match literal {
        Literal::Null => ScalarValue::Null,
        Literal::Boolean(value) => ScalarValue::Boolean(Some(*value)),
        Literal::Int64(value) => ScalarValue::Int64(Some(*value)),
        Literal::Float64(value) => ScalarValue::Float64(Some(*value)),
        Literal::Utf8(value) => ScalarValue::Utf8(Some(value.clone())),
        Literal::Binary(value) => ScalarValue::Binary(Some(value.clone())),
        Literal::Typed { data_type, row } => {
            let data_type = parse_type(data_type)?;
            let converter = row_converter(&data_type)?;
            // The row comes from another node: checked before the row decoders, which take it as well formed.
            converter.check_row(row)?;
            let parser = converter.parser();
            let columns: Vec<ArrayRef> = converter.convert_rows([parser.parse(row)])?;
            let column = columns.first().invariant("the column of a converter of one field")?;
            let value = ScalarValue::try_from_array(column, 0)?;
            // The rows decode a dictionary as its values: the literal is given back its dictionary, the type the
            // coordinator's planner gave it and the one the functions' signatures were checked with.
            match data_type {
                DataType::Dictionary(key, _) if value.data_type() != data_type => {
                    ScalarValue::Dictionary(key, Box::new(value))
                }
                _ => value,
            }
        }
    })
}

fn bad(what: impl std::fmt::Display) -> SqlError {
    SqlError::Plan(format!("an expression of a fragment with {what}"))
}

fn parse_type(name: &str) -> Result<DataType> {
    DataType::from_str(name).map_err(|_| bad(format!("an unknown type {name}")))
}

/// The target of a cast as its three literals: type, nullability and name.
fn target_spec(field: &FieldRef) -> Result<Vec<ExprSpec>> {
    if !field.metadata().is_empty() {
        return Err(refused("a cast with metadata of its target"));
    }
    Ok(vec![
        text(type_name(field.data_type())?),
        ExprSpec::Literal(Literal::Boolean(field.is_nullable())),
        text(field.name().clone()),
    ])
}

/// The specification of `expr`, a physical expression over `schema`.
///
/// # Errors
///
/// `CommandNotSupported` for an expression a fragment cannot carry.
pub fn spec_of(expr: &Rc<dyn PhysicalExpr>, schema: &Schema) -> Result<ExprSpec> {
    let each = |exprs: &[Rc<dyn PhysicalExpr>]| -> Result<Vec<ExprSpec>> {
        exprs.iter().map(|expr| spec_of(expr, schema)).collect()
    };
    if let Some(column) = expr.downcast_ref::<Column>() {
        return Ok(ExprSpec::Column(column.name().to_owned()));
    }
    if let Some(literal) = expr.downcast_ref::<LiteralExpr>() {
        if !expr.return_field(schema)?.metadata().is_empty() {
            return Err(refused("a literal with metadata"));
        }
        return Ok(ExprSpec::Literal(literal_spec(literal.value())?));
    }
    if let Some(binary) = expr.downcast_ref::<BinaryExpr>() {
        let args = vec![spec_of(binary.left(), schema)?, spec_of(binary.right(), schema)?];
        return Ok(call(format!("${}", binary.op()), args));
    }
    if let Some(function) = expr.downcast_ref::<ScalarFunctionExpr>() {
        if function.fun().signature().volatility == Volatility::Volatile {
            return Err(refused(format!("the volatile function {}", function.name())));
        }
        return Ok(call(function.fun().name(), each(function.args())?));
    }
    if let Some(not) = expr.downcast_ref::<NotExpr>() {
        return Ok(call(NOT, vec![spec_of(not.arg(), schema)?]));
    }
    if let Some(negative) = expr.downcast_ref::<NegativeExpr>() {
        return Ok(call(NEGATIVE, vec![spec_of(negative.arg(), schema)?]));
    }
    if let Some(is) = expr.downcast_ref::<IsNullExpr>() {
        return Ok(call(IS_NULL, vec![spec_of(is.arg(), schema)?]));
    }
    if let Some(is) = expr.downcast_ref::<IsNotNullExpr>() {
        return Ok(call(IS_NOT_NULL, vec![spec_of(is.arg(), schema)?]));
    }
    if let Some(cast) = expr.downcast_ref::<CastExpr>() {
        if cast.cast_options() != DEFAULT_CAST_OPTIONS {
            return Err(refused("a cast with options of its own"));
        }
        let mut args = vec![spec_of(cast.expr(), schema)?];
        args.extend(target_spec(cast.target_field())?);
        return Ok(call(CAST, args));
    }
    if let Some(cast) = expr.downcast_ref::<TryCastExpr>() {
        let mut args = vec![spec_of(cast.expr(), schema)?];
        args.extend(target_spec(cast.target_field())?);
        return Ok(call(TRY_CAST, args));
    }
    if let Some(list) = expr.downcast_ref::<InListExpr>() {
        let mut args = vec![spec_of(list.expr(), schema)?];
        args.extend(each(list.list())?);
        return Ok(call(if list.negated() { NOT_IN } else { IN }, args));
    }
    if let Some(like) = expr.downcast_ref::<LikeExpr>() {
        let name = match (like.negated(), like.case_insensitive()) {
            (false, false) => LIKE,
            (false, true) => ILIKE,
            (true, false) => NOT_LIKE,
            (true, true) => NOT_ILIKE,
        };
        return Ok(call(
            name,
            vec![spec_of(like.expr(), schema)?, spec_of(like.pattern(), schema)?],
        ));
    }
    if let Some(similar) = expr.downcast_ref::<SqlSimilarToPattern>() {
        return Ok(call(SIMILAR, vec![spec_of(similar.expr(), schema)?]));
    }
    if let Some(case) = expr.downcast_ref::<CaseExpr>() {
        let flags = i64::from(case.expr().is_some()) * CASE_HAS_BASE
            + i64::from(case.else_expr().is_some()) * CASE_HAS_ELSE;
        let mut args = vec![ExprSpec::Literal(Literal::Int64(flags))];
        if let Some(base) = case.expr() {
            args.push(spec_of(base, schema)?);
        }
        for (when, then) in case.when_then_expr() {
            args.push(spec_of(when, schema)?);
            args.push(spec_of(then, schema)?);
        }
        if let Some(otherwise) = case.else_expr() {
            args.push(spec_of(otherwise, schema)?);
        }
        return Ok(call(CASE, args));
    }
    Err(refused(format!("the expression {expr}")))
}

fn arity(name: &str, args: &[ExprSpec], count: usize) -> Result<()> {
    if args.len() == count {
        Ok(())
    } else {
        Err(bad(format!("{name} of {} arguments", args.len())))
    }
}

fn literal_of<'a>(spec: &'a ExprSpec, what: &str) -> Result<&'a Literal> {
    match spec {
        ExprSpec::Literal(literal) => Ok(literal),
        _ => Err(bad(format!("a {what} that is not a literal"))),
    }
}

fn target_of(args: &[ExprSpec]) -> Result<FieldRef> {
    let [data_type, nullable, name] = args else { return Err(bad("a cast without its target")) };
    let (Literal::Utf8(data_type), Literal::Boolean(nullable), Literal::Utf8(name)) = (
        literal_of(data_type, "type")?,
        literal_of(nullable, "nullability")?,
        literal_of(name, "name")?,
    ) else {
        return Err(bad("a cast with a target of other kinds"));
    };
    Ok(Rc::new(Field::new(name, parse_type(data_type)?, *nullable)))
}

/// Checks that `args` have the very types `function` takes: the coordinator's planner cast every argument to them,
/// so an expression from another node whose arguments the signature takes only after a cast is not one the planner
/// gave, and a function's kernel may assume the types its signature names. `ScalarFunctionExpr::try_new` checks only
/// that the signature accepts them, casts included.
fn exact_arguments(
    function: &ScalarUDF,
    args: &[Rc<dyn PhysicalExpr>],
    schema: &Schema,
) -> Result<()> {
    let fields = args.iter().map(|arg| arg.return_field(schema)).collect::<Result<Vec<_>>>()?;
    let taken = fields_with_udf(&fields, function)?;
    let exact = fields.len() == taken.len()
        && fields.iter().zip(&taken).all(|(given, taken)| given.data_type() == taken.data_type());
    if exact {
        Ok(())
    } else {
        Err(bad(format!("{} with arguments of types it takes only after a cast", function.name())))
    }
}

/// Checks that the operand of `$not` is a boolean (or a null literal).
fn boolean_operand(arg: &Rc<dyn PhysicalExpr>, schema: &Schema) -> Result<()> {
    match arg.data_type(schema)? {
        DataType::Boolean | DataType::Null => Ok(()),
        other => Err(bad(format!("$not of a {other}"))),
    }
}

/// The physical expression of `spec` over `schema`, the columns the fragment reads, with the functions `functions`
/// configured by `config` (the statement's zone).
///
/// # Errors
///
/// A column the schema lacks, a call with the wrong arguments, a type the node does not know; a function the node
/// does not know is `CommandNotSupported`.
pub fn physical_of(
    spec: &ExprSpec,
    schema: &Schema,
    functions: &NodeFunctions,
    config: &Rc<ConfigOptions>,
) -> Result<Rc<dyn PhysicalExpr>> {
    let lower = |spec: &ExprSpec| physical_of(spec, schema, functions, config);
    let each = |specs: &[ExprSpec]| -> Result<Vec<Rc<dyn PhysicalExpr>>> {
        specs.iter().map(lower).collect()
    };
    let (name, args) = match spec {
        ExprSpec::Column(name) => {
            return Ok(Rc::new(Column::new(name, schema.index_of(name)?)));
        }
        ExprSpec::Literal(literal) => return Ok(Rc::new(LiteralExpr::new(scalar_of(literal)?))),
        ExprSpec::Call { name, args } => (name.as_str(), args.as_slice()),
    };
    if !is_structural(name) {
        let function = functions.get(name).ok_or_else(|| {
            error::not_supported(format!("the function {name} of a fragment is not known here"))
        })?;
        // In the statement's configuration, as the coordinator's catalogue gave it to the planner: a function whose
        // type depends on the zone (`to_timestamp_seconds`) gives here the type the plan has.
        let function = match function.inner().with_updated_config(config) {
            Some(configured) => Rc::new(configured),
            None => Rc::clone(function),
        };
        let args = each(args)?;
        exact_arguments(&function, &args, schema)?;
        let expr = ScalarFunctionExpr::try_new(function, args, schema, Rc::clone(config))?;
        return Ok(Rc::new(expr));
    }
    let one = |count: usize| -> Result<Rc<dyn PhysicalExpr>> {
        arity(name, args, count)?;
        lower(&args[0])
    };
    match name {
        NOT => {
            let arg = one(1)?;
            boolean_operand(&arg, schema)?;
            not(arg)
        }
        NEGATIVE => negative(one(1)?, schema),
        IS_NULL => is_null(one(1)?),
        IS_NOT_NULL => is_not_null(one(1)?),
        CAST | TRY_CAST => {
            arity(name, args, 4)?;
            let expr = lower(&args[0])?;
            let target = target_of(&args[1..])?;
            if name == CAST {
                cast_with_target_field(expr, schema, &target, None)
            } else {
                try_cast_with_target_field(expr, schema, &target)
            }
        }
        IN | NOT_IN => {
            let (expr, list) =
                args.split_first().ok_or_else(|| bad("a list without its expression"))?;
            in_list(lower(expr)?, each(list)?, &(name == NOT_IN), schema)
        }
        LIKE | ILIKE | NOT_LIKE | NOT_ILIKE => {
            arity(name, args, 2)?;
            let negated = name == NOT_LIKE || name == NOT_ILIKE;
            let insensitive = name == ILIKE || name == NOT_ILIKE;
            like(negated, insensitive, lower(&args[0])?, lower(&args[1])?, schema)
        }
        SIMILAR => Ok(Rc::new(SqlSimilarToPattern::new(one(1)?))),
        CASE => {
            let (flags, rest) = args.split_first().ok_or_else(|| bad("a case without its form"))?;
            let Literal::Int64(flags) = literal_of(flags, "form of a case")? else {
                return Err(bad("a case whose form is not a number"));
            };
            if flags & !(CASE_HAS_BASE | CASE_HAS_ELSE) != 0 {
                return Err(bad(format!("a case of form {flags}")));
            }
            let mut rest = each(rest)?.into_iter();
            let base = if flags & CASE_HAS_BASE != 0 { rest.next() } else { None };
            let mut rest: Vec<_> = rest.collect();
            let otherwise = if flags & CASE_HAS_ELSE != 0 { rest.pop() } else { None };
            if rest.len() % 2 != 0 || (flags & CASE_HAS_BASE != 0 && base.is_none()) {
                return Err(bad("a case with its arguments out of pairs"));
            }
            let pairs =
                rest.chunks(2).map(|pair| (Rc::clone(&pair[0]), Rc::clone(&pair[1]))).collect();
            case(base, pairs, otherwise)
        }
        _ => {
            let operator = OPERATORS
                .iter()
                .find(|operator| name[1..] == operator.to_string())
                .ok_or_else(|| {
                    error::not_supported(format!(
                        "the operator {name} of a fragment is not known here"
                    ))
                })?;
            arity(name, args, 2)?;
            let expr = binary(lower(&args[0])?, *operator, lower(&args[1])?, schema)?;
            // `binary` builds without a look at the operands: the type of the result says whether the operator
            // takes them, before any row is evaluated.
            expr.data_type(schema)?;
            Ok(expr)
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::datatypes::Metadata;

    use super::*;

    #[test]
    fn a_value_travels_only_with_a_type_whose_name_reads_back_as_the_same_type() {
        assert_eq!(type_name(&DataType::Utf8).expect("a name"), "Utf8");
        // The name of a type does not carry the metadata of its fields.
        let tagged = Field::new("i", DataType::Int32, true)
            .with_metadata([("tag".to_owned(), "x".to_owned())].into_iter().collect::<Metadata>());
        let error = type_name(&DataType::List(Rc::new(tagged))).expect_err("no name");
        assert!(error.to_string().contains("a value of type"), "{error}");
    }
}
