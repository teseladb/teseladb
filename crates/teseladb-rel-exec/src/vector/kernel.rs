//! The functions of the list over columns.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, AsArray, BooleanArray, Datum, PrimitiveArray};
use teseladb_columns::buffer::NullBuffer;
use teseladb_columns::compute::kernels::{cmp, numeric};
use teseladb_columns::compute::{CastOptions, cast_with_options};
use teseladb_columns::datatypes::{ArrowPrimitiveType, DataType, Float32Type, Float64Type};
use teseladb_columns::error::ArrowError;

use super::allowed::{Allowed, Arith, Kernel, Order};
use teseladb_rel_core::columns::data_type;

type Result<T> = std::result::Result<T, ArrowError>;

/// A column, or one value for all the rows.
#[derive(Clone, Debug)]
pub(super) struct Values {
    pub array: ArrayRef,
    pub one: bool,
}

impl Datum for Values {
    fn get(&self) -> (&dyn Array, bool) {
        (&*self.array, self.one)
    }
}

impl Values {
    pub fn column(array: ArrayRef) -> Values {
        Values { array, one: false }
    }

    fn cast(&self, to: &DataType) -> Result<Values> {
        if self.array.data_type() == to {
            return Ok(self.clone());
        }
        // A value that does not fit is an error, and not a null.
        let options = CastOptions { safe: false, ..CastOptions::default() };
        Ok(Values { array: cast_with_options(&self.array, to, &options)?, one: self.one })
    }
}

fn failed(what: &str) -> ArrowError {
    ArrowError::ComputeError(what.to_owned())
}

/// Works out a function whose arguments have the types of the list.
pub(super) fn run(function: &Allowed, args: &[Values]) -> Result<Values> {
    let one = args.iter().all(|a| a.one);
    let result = data_type(function.result);
    let array: ArrayRef = match (function.kernel, args) {
        (Kernel::Compare(order), [a, b]) => {
            let same = a.array.data_type() == b.array.data_type();
            // Two texts can come in two forms, and two integers with two sizes.
            let to = match a.array.data_type() {
                _ if same => None,
                DataType::Binary | DataType::BinaryView => Some(DataType::BinaryView),
                _ => Some(DataType::Int64),
            };
            Rc::new(match to {
                None => compare(order, a, b)?,
                Some(to) => compare(order, &a.cast(&to)?, &b.cast(&to)?)?,
            })
        }
        (Kernel::CompareFloats(order), [a, b]) => {
            let (a, b) = (a.cast(&DataType::Float64)?, b.cast(&DataType::Float64)?);
            Rc::new(compare_floats(order, &a, &b))
        }
        (Kernel::Arith(op), [a, b]) => {
            let (a, b) = (a.cast(&result)?, b.cast(&result)?);
            match op {
                Arith::Add => numeric::add(&a, &b)?,
                Arith::Sub => numeric::sub(&a, &b)?,
                Arith::Mul => numeric::mul(&a, &b)?,
                Arith::Div => numeric::div(&a, &b)?,
                Arith::Rem => numeric::rem(&a, &b)?,
            }
        }
        (Kernel::Floats(op), [a, b]) => {
            let (a, b) = (a.cast(&result)?, b.cast(&result)?);
            if result == DataType::Float32 {
                Rc::new(floats::<Float32Type>(op, &a, &b, |a, b| match op {
                    Arith::Add => a + b,
                    Arith::Sub => a - b,
                    Arith::Mul => a * b,
                    Arith::Div | Arith::Rem => a / b,
                })?)
            } else {
                Rc::new(floats::<Float64Type>(op, &a, &b, |a, b| match op {
                    Arith::Add => a + b,
                    Arith::Sub => a - b,
                    Arith::Mul => a * b,
                    Arith::Div | Arith::Rem => a / b,
                })?)
            }
        }
        (Kernel::Negate, [a]) => numeric::neg(&*a.array)?,
        (Kernel::Cast, [a]) => a.cast(&result)?.array,
        _ => return Err(failed("a function has another number of arguments")),
    };
    Ok(Values { array, one })
}

pub(super) fn compare(order: Order, a: &dyn Datum, b: &dyn Datum) -> Result<BooleanArray> {
    match order {
        Order::Eq => cmp::eq(a, b),
        Order::Ne => cmp::neq(a, b),
        Order::Lt => cmp::lt(a, b),
        Order::Le => cmp::lt_eq(a, b),
        Order::Gt => cmp::gt(a, b),
        Order::Ge => cmp::gt_eq(a, b),
    }
}

/// How many rows two arguments make, and the ones where one of them is null.
fn rows_of(a: &Values, b: &Values) -> (usize, Option<NullBuffer>) {
    let rows = if a.one { b.array.len() } else { a.array.len() };
    let nulls = |v: &Values| match (v.one && rows != 1, v.array.nulls()) {
        (true, Some(nulls)) if nulls.is_null(0) => Some(NullBuffer::new_null(rows)),
        (true, _) => None,
        (false, nulls) => nulls.cloned(),
    };
    (rows, NullBuffer::union(nulls(a).as_ref(), nulls(b).as_ref()))
}

/// The value of a row, when there is one for each or one for all.
fn at<T: ArrowPrimitiveType>(values: &Values) -> impl Fn(usize) -> T::Native {
    let slice = values.array.as_primitive::<T>().values().clone();
    let one = values.one;
    move |row| slice[if one { 0 } else { row }]
}

fn compare_floats(order: Order, a: &Values, b: &Values) -> BooleanArray {
    let (rows, nulls) = rows_of(a, b);
    let (a, b) = (at::<Float64Type>(a), at::<Float64Type>(b));
    let less = |a: f64, b: f64| a < b || (b.is_nan() && !a.is_nan());
    let equal = |a: f64, b: f64| a == b || (a.is_nan() && b.is_nan());
    let values = (0..rows).map(|row| {
        let (a, b) = (a(row), b(row));
        match order {
            Order::Eq => equal(a, b),
            Order::Ne => !equal(a, b),
            Order::Lt => less(a, b),
            Order::Le => !less(b, a),
            Order::Gt => less(b, a),
            Order::Ge => !less(a, b),
        }
    });
    BooleanArray::new(values.collect::<Vec<_>>().into(), nulls)
}

/// An operation on floats with the errors of the reference: an infinity or a zero out of numbers that are not, and a division by
/// zero.
fn floats<T: ArrowPrimitiveType<Native: Into<f64> + Default>>(
    op: Arith,
    a: &Values,
    b: &Values,
    work: impl Fn(T::Native, T::Native) -> T::Native,
) -> Result<PrimitiveArray<T>> {
    let (rows, nulls) = rows_of(a, b);
    let (a, b) = (at::<T>(a), at::<T>(b));
    let mut values = Vec::with_capacity(rows);
    for row in 0..rows {
        if nulls.as_ref().is_some_and(|n| n.is_null(row)) {
            values.push(T::Native::default());
            continue;
        }
        let (a, b) = (a(row), b(row));
        let result = work(a, b);
        let (a, b, wide): (f64, f64, f64) = (a.into(), b.into(), result.into());
        let bad = match op {
            Arith::Div | Arith::Rem => {
                (b == 0.0 && !a.is_nan())
                    || (wide.is_infinite() && !a.is_infinite())
                    || (wide == 0.0 && a != 0.0 && !b.is_infinite())
            }
            _ if wide.is_infinite() => !a.is_infinite() && !b.is_infinite(),
            Arith::Mul => wide == 0.0 && a != 0.0 && b != 0.0,
            Arith::Add | Arith::Sub => false,
        };
        if bad {
            return Err(failed("an operation on floats has no result"));
        }
        values.push(result);
    }
    Ok(PrimitiveArray::new(values.into(), nulls))
}

/// Floats in a form whose order by their bits is the one of the type: one zero and one NaN, the greatest.
pub(super) fn plain_floats(values: &ArrayRef) -> ArrayRef {
    match values.data_type() {
        DataType::Float32 => {
            let of = |v: f32| if v.is_nan() { f32::NAN } else { v + 0.0 };
            Rc::new(values.as_primitive::<Float32Type>().unary::<_, Float32Type>(of))
        }
        DataType::Float64 => {
            let of = |v: f64| if v.is_nan() { f64::NAN } else { v + 0.0 };
            Rc::new(values.as_primitive::<Float64Type>().unary::<_, Float64Type>(of))
        }
        _ => values.clone(),
    }
}
