//! `vec_cosine_distance`, `vec_l2_distance`, `vec_inner_product`, `vec_dims` and `vec_norm` (026 FR-051,
//! contracts/sql-vector.md), computed with the distances of `teseladb-embed`, the ones the search ranks by.
//!
//! An argument is a vector column (`VECTOR(n)` or `VECTOR`), an array of numbers, or a constant of either. Each row is
//! read in place from its column's buffer of Float32; a column of other numbers is cast to Float32 once for its batch.
//! A NULL argument, a NULL row or a vector with a NULL component gives NULL, as does a vector of norm zero in
//! `vec_cosine_distance`. Two vectors of different dimensions fail with `EmbeddingDimensionMismatch`, in the first
//! row where they differ.

use std::rc::Rc;

use teseladb_columns::array::builder::{Float64Builder, Int32Builder};
use teseladb_columns::array::{
    Array, ArrayRef, AsArray, FixedSizeListArray, Float32Array, ListArray,
};
use teseladb_columns::compute::cast;
use teseladb_columns::datatypes::{DataType, Field, Float32Type};
use teseladb_embed::distance::{cosine_of_nonzero, dot, squared_distance};
use teseladb_sqlplan::common::utils::take_function_args;
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::{
    ColumnarValue, ScalarFunctionArgs, ScalarUDFImpl, Signature, Volatility,
};
use teseladb_sqlplan::plan_err;

use super::{EMBEDDING_DIMENSION_MISMATCH, EMBEDDING_DIMENSION_MISMATCH_NAME};
use crate::coded::CodedError;

/// How the rows of a vector argument sit in its buffer of Float32.
#[derive(Debug)]
enum Layout {
    /// No vector: a NULL constant.
    Null,
    /// `n` components a row.
    Fixed(FixedSizeListArray),
    /// Each row between two offsets.
    Variable(ListArray),
}

/// The rows of one vector argument: each read in place, a constant the same in every row.
#[derive(Debug)]
struct VectorRows {
    layout: Layout,
    values: Float32Array,
    /// Whether each row holds a vector, when a component of some row is NULL.
    complete: Option<Vec<bool>>,
    constant: bool,
}

/// `data_type`, a list of numbers, as a list of Float32 of the same shape; `None` when it is not one.
fn as_float32(data_type: &DataType) -> Option<DataType> {
    let float32 = || Rc::new(Field::new_list_field(DataType::Float32, true));
    let numeric = |element: &Field| {
        element.data_type().is_numeric() || element.data_type() == &DataType::Null
    };
    match data_type {
        DataType::FixedSizeList(element, n) if numeric(element) => {
            Some(DataType::FixedSizeList(float32(), *n))
        }
        DataType::List(element) | DataType::LargeList(element) if numeric(element) => {
            Some(DataType::List(float32()))
        }
        _ => None,
    }
}

/// Whether an argument of `data_type` is a vector the functions take.
fn takes(data_type: &DataType) -> bool {
    data_type == &DataType::Null || as_float32(data_type).is_some()
}

impl VectorRows {
    fn of(value: &ColumnarValue) -> Result<Self> {
        let (array, constant) = match value {
            ColumnarValue::Array(array) => (Rc::clone(array), false),
            ColumnarValue::Scalar(scalar) => (scalar.to_array_of_size(1)?, true),
        };
        let Some(target) = as_float32(array.data_type()) else {
            let values = Float32Array::from(Vec::<f32>::new());
            return Ok(Self { layout: Layout::Null, values, complete: None, constant });
        };
        let array: ArrayRef =
            if array.data_type() == &target { array } else { cast(array.as_ref(), &target)? };
        let (layout, values) = match target {
            DataType::FixedSizeList(..) => {
                let list = array.as_fixed_size_list().clone();
                let values = list.values().as_primitive::<Float32Type>().clone();
                (Layout::Fixed(list), values)
            }
            _ => {
                let list = array.as_list::<i32>().clone();
                let values = list.values().as_primitive::<Float32Type>().clone();
                (Layout::Variable(list), values)
            }
        };
        let mut rows = Self { layout, values, complete: None, constant };
        if rows.values.null_count() > 0 {
            let len = rows.len();
            let complete = (0..len).map(|row| {
                rows.range(row).is_some_and(|r| rows.values.slice(r.0, r.1 - r.0).null_count() == 0)
            });
            rows.complete = Some(complete.collect());
        }
        Ok(rows)
    }

    fn len(&self) -> usize {
        match &self.layout {
            Layout::Null => 1,
            Layout::Fixed(list) => list.len(),
            Layout::Variable(list) => list.len(),
        }
    }

    /// Where row `row` sits in the values, when it holds a vector.
    fn range(&self, row: usize) -> Option<(usize, usize)> {
        match &self.layout {
            Layout::Null => None,
            Layout::Fixed(list) => list.is_valid(row).then(|| {
                let start = list.value_offset_at(row);
                (start, start + list.value_length() as usize)
            }),
            Layout::Variable(list) => list.is_valid(row).then(|| {
                let offsets = list.value_offsets();
                (offsets[row] as usize, offsets[row + 1] as usize)
            }),
        }
    }

    /// The vector of row `row`, or `None` for NULL.
    fn get(&self, row: usize) -> Option<&[f32]> {
        let row = if self.constant { 0 } else { row };
        if self.complete.as_ref().is_some_and(|complete| !complete[row]) {
            return None;
        }
        let (start, end) = self.range(row)?;
        Some(&self.values.values()[start..end])
    }
}

/// `EmbeddingDimensionMismatch` for row `row` of `function`.
fn mismatch(function: &str, row: usize, left: usize, right: usize) -> SqlError {
    SqlError::External(Box::new(CodedError {
        code: EMBEDDING_DIMENSION_MISMATCH,
        name: EMBEDDING_DIMENSION_MISMATCH_NAME,
        message: format!("{function}: row {row} has vectors of {left} and {right} dimensions"),
        retryable: false,
    }))
}

/// The rows a call gives: one when every argument is a constant.
fn rows_of(args: &[ColumnarValue], number_rows: usize) -> usize {
    match args.iter().all(|arg| matches!(arg, ColumnarValue::Scalar(_))) {
        true => 1,
        false => number_rows,
    }
}

/// The value of a call over `rows` rows: a constant when every argument is one.
fn value_of(array: ArrayRef, args: &[ColumnarValue]) -> Result<ColumnarValue> {
    if args.iter().all(|arg| matches!(arg, ColumnarValue::Scalar(_))) {
        return Ok(ColumnarValue::Scalar(ScalarValue::try_from_array(array.as_ref(), 0)?));
    }
    Ok(ColumnarValue::Array(array))
}

/// A function of two vectors that gives a Float64.
fn binary(
    function: &str,
    args: ScalarFunctionArgs,
    measure: impl Fn(&[f32], &[f32]) -> Option<f64>,
) -> Result<ColumnarValue> {
    let rows = rows_of(&args.args, args.number_rows);
    let [left, right] = take_function_args(function, &args.args)?;
    let (left, right) = (VectorRows::of(left)?, VectorRows::of(right)?);
    let mut out = Float64Builder::with_capacity(rows);
    for row in 0..rows {
        match (left.get(row), right.get(row)) {
            (Some(a), Some(b)) if a.len() != b.len() => {
                return Err(mismatch(function, row, a.len(), b.len()));
            }
            (Some(a), Some(b)) => out.append_option(measure(a, b)),
            _ => out.append_null(),
        }
    }
    value_of(Rc::new(out.finish()), &args.args)
}

/// The type a function of `arity` vectors gives, `output`, when every argument is a vector.
fn checked(function: &str, arg_types: &[DataType], output: DataType) -> Result<DataType> {
    match arg_types.iter().find(|t| !takes(t)) {
        Some(other) => plan_err!("{function} takes vectors, not {other}"),
        None => Ok(output),
    }
}

/// The types the arguments of a vector function of `arity` arguments are taken as: a text is a `VECTOR`, read as
/// `CAST(text AS VECTOR)` reads it, since the BI protocol sends a vector parameter as its text `[v1,v2,…]` (026
/// FR-050, contracts/sql-vector.md); every other type stays as it is, for [`checked`] to judge.
fn coerced(function: &str, arity: usize, arg_types: &[DataType]) -> Result<Vec<DataType>> {
    if arg_types.len() != arity {
        return plan_err!("{function} takes {arity} arguments, not {}", arg_types.len());
    }
    Ok(arg_types
        .iter()
        .map(|t| match t {
            DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => {
                super::variable_vector_type()
            }
            other => other.clone(),
        })
        .collect())
}

/// The documentation of a vector function: what it gives and how it is called.
fn documentation_of(
    description: &str,
    syntax: &str,
    arity: usize,
) -> teseladb_sqlplan::doc::Documentation {
    let mut builder = teseladb_sqlplan::doc::Documentation::builder(
        crate::doc::section("Vector Functions"),
        description,
        syntax,
    );
    for argument in ["a", "b"].into_iter().take(arity) {
        builder = builder.with_argument(
            argument,
            "A vector: a VECTOR column, an array of numbers, a constant such as \
             CAST('[1, 2]' AS VECTOR(2)), or a text such as '[1, 2]', read as that cast reads it.",
        );
    }
    builder.build()
}

/// Declares one vector function: its name, its number of arguments, its type, how it computes and its description.
macro_rules! vector_function {
    ($(#[$doc:meta])* $Type:ident, $name:literal, $arity:literal, $output:expr, $invoke:expr,
     $description:literal, $syntax:literal) => {
        $(#[$doc])*
        #[derive(Debug, PartialEq, Eq, Hash)]
        pub struct $Type {
            signature: Signature,
        }

        impl Default for $Type {
            fn default() -> Self {
                Self::new()
            }
        }

        impl $Type {
            /// Makes it with its signature: its arguments, a text taken as a vector ([`coerced`]), checked when
            /// planned.
            pub fn new() -> Self {
                Self { signature: Signature::user_defined(Volatility::Immutable) }
            }
        }

        impl ScalarUDFImpl for $Type {
            fn name(&self) -> &str {
                $name
            }

            fn signature(&self) -> &Signature {
                &self.signature
            }

            fn coerce_types(&self, arg_types: &[DataType]) -> Result<Vec<DataType>> {
                coerced($name, $arity, arg_types)
            }

            fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
                checked($name, arg_types, $output)
            }

            fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
                ($invoke)(args)
            }

            fn documentation(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
                crate::doc::documentation!(|| documentation_of($description, $syntax, $arity))
            }
        }
    };
}

vector_function!(
    /// `vec_cosine_distance(a, b)`: 1 minus the cosine; NULL with a vector of norm zero.
    VecCosineDistance,
    "vec_cosine_distance",
    2,
    DataType::Float64,
    |args| binary("vec_cosine_distance", args, |a, b| {
        cosine_of_nonzero(a, b).map(|cos| 1.0 - f64::from(cos))
    }),
    "1 minus the cosine of the angle between two vectors; NULL with a vector of norm zero.",
    "vec_cosine_distance(a, b)"
);

vector_function!(
    /// `vec_l2_distance(a, b)`: the euclidean distance.
    VecL2Distance,
    "vec_l2_distance",
    2,
    DataType::Float64,
    |args| binary("vec_l2_distance", args, |a, b| Some(f64::from(squared_distance(a, b)).sqrt())),
    "The euclidean distance between two vectors.",
    "vec_l2_distance(a, b)"
);

vector_function!(
    /// `vec_inner_product(a, b)`: the dot product.
    VecInnerProduct,
    "vec_inner_product",
    2,
    DataType::Float64,
    |args| binary("vec_inner_product", args, |a, b| Some(f64::from(dot(a, b)))),
    "The inner product of two vectors.",
    "vec_inner_product(a, b)"
);

vector_function!(
    /// `vec_norm(a)`: the euclidean norm.
    VecNorm,
    "vec_norm",
    1,
    DataType::Float64,
    |args: ScalarFunctionArgs| {
        let rows = rows_of(&args.args, args.number_rows);
        let [vector] = take_function_args("vec_norm", &args.args)?;
        let vector = VectorRows::of(vector)?;
        let mut out = Float64Builder::with_capacity(rows);
        for row in 0..rows {
            out.append_option(vector.get(row).map(|v| f64::from(dot(v, v)).sqrt()));
        }
        value_of(Rc::new(out.finish()), &args.args)
    },
    "The euclidean norm of a vector.",
    "vec_norm(a)"
);

vector_function!(
    /// `vec_dims(a)`: the number of components.
    VecDims,
    "vec_dims",
    1,
    DataType::Int32,
    |args: ScalarFunctionArgs| {
        let rows = rows_of(&args.args, args.number_rows);
        let [vector] = take_function_args("vec_dims", &args.args)?;
        let vector = VectorRows::of(vector)?;
        let mut out = Int32Builder::with_capacity(rows);
        for row in 0..rows {
            out.append_option(vector.get(row).and_then(|v| i32::try_from(v.len()).ok()));
        }
        value_of(Rc::new(out.finish()), &args.args)
    },
    "The number of dimensions of a vector.",
    "vec_dims(a)"
);
