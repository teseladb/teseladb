//! What the functions of this crate share: how they take their arguments, give their results and report their errors.

use teseladb_rel_core::fmgr::AggState;
use teseladb_rel_core::{Datum, FnCall, Oid, Session, SqlError, SqlResult, states};

/// The result of a function of SQL.
pub type Ret = SqlResult<Option<Datum>>;

/// A type an argument is read as.
pub trait Arg<'a>: Sized {
    /// Reads it.
    fn read(value: &'a Datum) -> SqlResult<Self>;
}

macro_rules! args {
    ($($type:ty = $method:ident),*) => {
        $(impl<'a> Arg<'a> for $type {
            fn read(value: &'a Datum) -> SqlResult<Self> {
                value.$method()
            }
        })*
    };
}
args!(bool = as_bool, u8 = as_char, i16 = as_i16, i32 = as_i32, i64 = as_i64, Oid = as_oid, f32 = as_f32,
    f64 = as_f64, &'a [u8] = as_bytes, &'a str = as_str);

impl<'a> Arg<'a> for u32 {
    fn read(value: &'a Datum) -> SqlResult<Self> {
        Ok(value.as_oid()?.0)
    }
}

impl<'a> Arg<'a> for u64 {
    fn read(value: &'a Datum) -> SqlResult<Self> {
        Ok(value.as_i64()? as u64)
    }
}

impl<'a> Arg<'a> for &'a Datum {
    fn read(value: &'a Datum) -> SqlResult<Self> {
        Ok(value)
    }
}

impl<'a, T: Arg<'a>> Arg<'a> for Option<T> {
    fn read(value: &'a Datum) -> SqlResult<Self> {
        T::read(value).map(Some)
    }
}

/// The argument `n`, which cannot be null.
pub fn get<'a, T: Arg<'a>>(args: &'a [Option<Datum>], n: usize) -> SqlResult<T> {
    match args.get(n) {
        Some(Some(value)) => T::read(value),
        _ => Err(SqlError::internal(format!("function called without its argument {n}"))),
    }
}

/// The argument `n`, if it was given and is not null.
pub fn get_opt<'a, T: Arg<'a>>(args: &'a [Option<Datum>], n: usize) -> SqlResult<Option<T>> {
    match args.get(n) {
        Some(Some(value)) => T::read(value).map(Some),
        _ => Ok(None),
    }
}

/// A result that is not null.
pub fn ok(value: impl Into<Datum>) -> Ret {
    Ok(Some(value.into()))
}

/// The result of a function that can leave its error to the caller (029 FR-010).
pub fn give<T: Into<Datum>>(call: &mut FnCall<'_>, result: SqlResult<T>) -> Ret {
    match result {
        Ok(value) => ok(value),
        Err(e) if is_soft(&e) => call.soft_fail(e),
        Err(e) => Err(e),
    }
}

/// Whether an error is of the data, not of the server or of the statement being stopped.
pub fn is_soft(e: &SqlError) -> bool {
    !matches!(&e.code.0[..2], b"XX" | b"53" | b"54" | b"57" | b"58")
}

/// A function that takes these arguments and gives a value: `f!(|a: i32, b: i32| add(a, b)?)`.
macro_rules! f {
    (|$($name:ident : $type:ty),*| $body:expr) => {
        (|_s: &mut teseladb_rel_core::Session, c: &mut teseladb_rel_core::FnCall<'_>| -> $crate::support::Ret {
            let _args = c.args;
            let mut _n = 0;
            $(let $name: $type = $crate::support::get(_args, _n)?; _n += 1;)*
            $crate::support::ok($body)
        }) as teseladb_rel_core::PgFn
    };
}

/// The same for a body that is a `SqlResult`, whose error can be left to the caller.
macro_rules! soft {
    (|$($name:ident : $type:ty),*| $body:expr) => {
        (|_s: &mut teseladb_rel_core::Session, c: &mut teseladb_rel_core::FnCall<'_>| -> $crate::support::Ret {
            let _args = c.args;
            let mut _n = 0;
            $(let $name: $type = $crate::support::get(_args, _n)?; _n += 1;)*
            let result = $body;
            $crate::support::give(c, result)
        }) as teseladb_rel_core::PgFn
    };
}

/// The six comparisons and the largest and smallest of a type with a function that gives an `Ordering`.
macro_rules! compare {
    ($type:ty, $cmp:expr, [$eq:literal, $ne:literal, $lt:literal, $le:literal, $gt:literal, $ge:literal]) => {
        compare!($type, $type, $cmp, [$eq, $ne, $lt, $le, $gt, $ge])
    };
    ($a:ty, $b:ty, $cmp:expr, [$eq:literal, $ne:literal, $lt:literal, $le:literal, $gt:literal, $ge:literal]) => {
        [
            ($eq, f!(|a: $a, b: $b| $cmp(a, b).is_eq())),
            ($ne, f!(|a: $a, b: $b| $cmp(a, b).is_ne())),
            ($lt, f!(|a: $a, b: $b| $cmp(a, b).is_lt())),
            ($le, f!(|a: $a, b: $b| $cmp(a, b).is_le())),
            ($gt, f!(|a: $a, b: $b| $cmp(a, b).is_gt())),
            ($ge, f!(|a: $a, b: $b| $cmp(a, b).is_ge())),
        ]
    };
}

/// The same for a body that needs the collation of the call, which it gets as `l`, for the given purpose.
macro_rules! collated {
    ($purpose:literal, |$l:ident, $($name:ident : $type:ty),*| $body:expr) => {
        (|s: &mut teseladb_rel_core::Session, c: &mut teseladb_rel_core::FnCall<'_>| -> $crate::support::Ret {
            let $l = $crate::collation::needed(s, c.collation, $purpose)?;
            let _args = c.args;
            let mut _n = 0;
            $(let $name: $type = $crate::support::get(_args, _n)?; _n += 1;)*
            $crate::support::ok($body)
        }) as teseladb_rel_core::PgFn
    };
}

/// The same as `f!` for a body that needs the session.
macro_rules! with {
    (|$s:ident, $($name:ident : $type:ty),*| $body:expr) => {
        (|$s: &mut teseladb_rel_core::Session, c: &mut teseladb_rel_core::FnCall<'_>| -> $crate::support::Ret {
            let _args = c.args;
            let mut _n = 0;
            $(let $name: $type = $crate::support::get(_args, _n)?; _n += 1;)*
            $crate::support::ok($body)
        }) as teseladb_rel_core::PgFn
    };
}

/// The same as `soft!` for a body that needs the session.
macro_rules! soft_with {
    (|$s:ident, $($name:ident : $type:ty),*| $body:expr) => {
        (|$s: &mut teseladb_rel_core::Session, c: &mut teseladb_rel_core::FnCall<'_>| -> $crate::support::Ret {
            let _args = c.args;
            let mut _n = 0;
            $(let $name: $type = $crate::support::get(_args, _n)?; _n += 1;)*
            let result = $body;
            $crate::support::give(c, result)
        }) as teseladb_rel_core::PgFn
    };
}

pub(crate) use {collated, compare, f, soft, soft_with, with};

/// The most bytes a value has.
pub const MAX_ALLOC: usize = 0x3fff_ffff;

/// Adds to a buffer, which has a limit.
pub fn append(out: &mut Vec<u8>, more: &[u8]) -> SqlResult<()> {
    if out.len() + more.len() >= MAX_ALLOC {
        return Err(SqlError::new(
            states::PROGRAM_LIMIT_EXCEEDED,
            format!("string buffer exceeds maximum allowed length ({MAX_ALLOC} bytes)"),
        )
        .detail(format!(
            "Cannot enlarge string buffer containing {} bytes by {} more bytes.",
            out.len(),
            more.len()
        )));
    }
    out.extend_from_slice(more);
    Ok(())
}

/// The start of a text that fits in some bytes, without breaking a character.
pub fn clip(text: &str, bytes: usize) -> &str {
    &text[..text.floor_char_boundary(bytes)]
}

/// The text of a value, by the output function of its type.
pub fn type_output(s: &mut Session, type_oid: Oid, value: &Datum) -> SqlResult<Datum> {
    let output = s.type_info(type_oid)?.io[1];
    s.call(output, Oid::INVALID, &[Some(value.clone())])?
        .ok_or_else(|| SqlError::internal(format!("function {output} returned NULL")))
}

/// `invalid input syntax for type …`.
#[cold]
pub fn bad_syntax(type_name: &str, text: &str) -> SqlError {
    SqlError::new(
        states::INVALID_TEXT_REPRESENTATION,
        format!("invalid input syntax for type {type_name}: \"{text}\""),
    )
}

/// `value … is out of range for type …`.
#[cold]
pub fn text_out_of_range(type_name: &str, text: &str) -> SqlError {
    SqlError::new(
        states::NUMERIC_VALUE_OUT_OF_RANGE,
        format!("value \"{text}\" is out of range for type {type_name}"),
    )
}

/// `… out of range`.
#[cold]
pub fn out_of_range(what: &str) -> SqlError {
    SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, format!("{what} out of range"))
}

/// `division by zero`.
#[cold]
pub fn division_by_zero() -> SqlError {
    SqlError::new(states::DIVISION_BY_ZERO, "division by zero")
}

/// An invalid parameter.
#[cold]
pub fn bad_parameter(message: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, message)
}

/// The error of a frame offset below zero.
#[cold]
pub fn bad_frame_size() -> SqlError {
    SqlError::new(
        states::INVALID_PRECEDING_OR_FOLLOWING_SIZE,
        "invalid preceding or following size in window function",
    )
}

/// The aggregate the call is of.
pub fn agg<'a>(call: &'a mut FnCall<'_>) -> SqlResult<&'a mut AggState> {
    call.state
        .agg
        .as_mut()
        .ok_or_else(|| SqlError::internal("aggregate function called in non-aggregate context"))
}

/// The state of an aggregate whose transition is `internal`, made on the first row. It lives in the aggregate and the
/// functions that change it return null.
pub fn agg_state<'a, T: 'static>(
    call: &'a mut FnCall<'_>,
    init: impl FnOnce() -> T,
) -> SqlResult<&'a mut T> {
    agg(call)?
        .internal
        .get_or_insert_with(|| Box::new(init()))
        .downcast_mut::<T>()
        .ok_or_else(|| SqlError::internal("the state of an aggregate is of another function"))
}

/// The state of an aggregate, if it had any row.
pub fn agg_state_opt<'a, T: 'static>(call: &'a mut FnCall<'_>) -> SqlResult<Option<&'a mut T>> {
    match agg(call)?.internal.as_mut() {
        None => Ok(None),
        Some(state) => state
            .downcast_mut::<T>()
            .map(Some)
            .ok_or_else(|| SqlError::internal("the state of an aggregate is of another function")),
    }
}

/// Adds to the state of an aggregate the one of another part of its rows, which the caller leaves in `FnState::extra`.
pub fn combine_states<T: 'static>(call: &mut FnCall<'_>, add: impl FnOnce(&mut T, &T)) -> Ret {
    let Some(other) = call.state.extra.take() else { return Ok(None) };
    let state = &mut agg(call)?.internal;
    let Some(all) = state else {
        *state = Some(other);
        return Ok(None);
    };
    match (all.downcast_mut::<T>(), other.downcast_ref::<T>()) {
        (Some(all), Some(other)) => add(all, other),
        _ => return Err(SqlError::internal("the state of an aggregate is of another function")),
    }
    Ok(None)
}

/// Gives the values of an iterator, one in each call, for a function that returns a set.
pub fn next_of_set<I: Iterator<Item: Into<Option<Datum>>> + 'static>(
    call: &mut FnCall<'_>,
    start: impl FnOnce() -> SqlResult<I>,
) -> Ret {
    if call.state.extra.is_none() {
        call.state.extra = Some(Box::new(start()?));
    }
    let values = call.state.extra.as_mut().and_then(|e| e.downcast_mut::<I>());
    match values.and_then(Iterator::next) {
        Some(value) => Ok(value.into()),
        None => {
            (call.state.extra, call.state.set.done) = (None, true);
            Ok(None)
        }
    }
}

/// What the function keeps in its call site.
pub fn call_cache<'a, T: 'static>(
    call: &'a mut FnCall<'_>,
    make: impl FnOnce() -> T,
) -> SqlResult<&'a mut T> {
    call.state
        .extra
        .get_or_insert_with(|| Box::new(make()))
        .downcast_mut::<T>()
        .ok_or_else(|| SqlError::internal("a call site was used for two functions"))
}
