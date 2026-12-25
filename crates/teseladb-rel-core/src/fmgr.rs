//! The functions of SQL written in Rust, and how one is called (027 FR-007).

use std::any::Any;
use std::rc::Rc;

use crate::HashMap;
use crate::datum::{Datum, Oid};
use crate::error::{SqlError, SqlResult};
use crate::extension::{Extension, library_name};
use crate::row::{Row, TupleDesc};
use crate::session::Session;
use crate::states;

/// A function of SQL written in Rust. `None` is the null result.
pub type PgFn = fn(&mut Session, &mut FnCall<'_>) -> SqlResult<Option<Datum>>;

/// What a call needs of the function, from `pg_proc`, resolved once per call site.
#[derive(Clone, Debug)]
pub struct FnInfo {
    /// Its identifier.
    pub oid: Oid,
    /// `proname`.
    pub name: Rc<str>,
    /// `prosrc`.
    pub source: Rc<str>,
    /// `prolang`.
    pub language: Oid,
    /// Whether a null argument makes a null result without a call.
    pub strict: bool,
    /// Whether it returns rows.
    pub returns_set: bool,
    /// The types of the arguments of this call, the polymorphic ones resolved.
    pub arg_types: Vec<Oid>,
    /// The type of the result of this call.
    pub result_type: Oid,
    /// Whether the last argument was given as `VARIADIC`.
    pub variadic: bool,
    /// The implementation, when it is written in Rust.
    pub function: Option<PgFn>,
}

/// The state of a function that returns rows.
#[derive(Debug, Default)]
pub struct SetState {
    /// The columns of the rows, when the result is not a scalar. The caller sets the ones it expects, if it knows them,
    /// and a function that gives others puts its own.
    pub desc: Option<Rc<TupleDesc>>,
    /// The rows of a function that gives them all in one call.
    pub rows: Option<Vec<Row>>,
    /// Set by the function that gives a row in each call when there are no more.
    pub done: bool,
}

/// What an aggregate's functions see of where they run.
pub struct AggState {
    /// The state between rows of a transition of type `internal`.
    pub internal: Option<Box<dyn Any>>,
    /// The types of the aggregate's arguments, the direct ones first.
    pub input_types: Vec<Oid>,
    /// How many arguments are direct.
    pub direct_args: usize,
    /// Whether the call is of a window, where a transition can be undone.
    pub window: bool,
}

/// What a call site keeps between calls.
#[derive(Default)]
pub struct FnState {
    /// What the function keeps for itself.
    pub extra: Option<Box<dyn Any>>,
    /// The aggregate the call is of.
    pub agg: Option<AggState>,
    /// The rows it returns.
    pub set: SetState,
    /// Where it is called from: the data of a trigger or the window of a window function.
    pub context: Option<Rc<dyn Any>>,
    /// Where an input function leaves its error when the caller asked not to fail (`pg_input_is_valid`).
    pub soft_error: Option<Option<SqlError>>,
    /// Whether the statement makes the first argument, which is not then what a column has (`pg_column_size`).
    pub computed: bool,
}

/// A call.
pub struct FnCall<'a> {
    /// The arguments. Those of a strict function are never null.
    pub args: &'a [Option<Datum>],
    /// The collation of the call.
    pub collation: Oid,
    /// The function.
    pub info: &'a FnInfo,
    /// What the call site keeps.
    pub state: &'a mut FnState,
}

macro_rules! arg {
    ($($name:ident: $type:ty = $as:ident),*) => {
        $(/// The argument `n`, from 0, which cannot be null.
        pub fn $name(&self, n: usize) -> SqlResult<$type> {
            self.arg(n)?.$as()
        })*
    };
}

impl FnCall<'_> {
    /// The argument `n`, from 0, when a null is an error of the caller.
    pub fn arg(&self, n: usize) -> SqlResult<&Datum> {
        self.args.get(n).and_then(Option::as_ref).ok_or_else(|| {
            SqlError::internal(format!(
                "function {} called without its argument {n}",
                self.info.name
            ))
        })
    }

    /// The argument `n`, or `None` when it is null or was not given.
    pub fn arg_opt(&self, n: usize) -> Option<&Datum> {
        self.args.get(n).and_then(Option::as_ref)
    }

    arg!(arg_bool: bool = as_bool, arg_char: u8 = as_char, arg_i16: i16 = as_i16, arg_i32: i32 = as_i32,
        arg_i64: i64 = as_i64, arg_oid: Oid = as_oid, arg_f32: f32 = as_f32, arg_f64: f64 = as_f64,
        arg_bytes: &[u8] = as_bytes, arg_str: &str = as_str);

    /// Fails with an error of the data, or leaves it for the caller that asked not to fail and gives a null.
    pub fn soft_fail(&mut self, error: SqlError) -> SqlResult<Option<Datum>> {
        match &mut self.state.soft_error {
            Some(slot) => {
                slot.get_or_insert(error);
                Ok(None)
            }
            None => Err(error),
        }
    }
}

/// The functions written in Rust, by `prosrc`.
#[derive(Default)]
pub struct FnTable {
    functions: HashMap<&'static str, PgFn>,
    libraries: HashMap<&'static str, HashMap<&'static str, PgFn>>,
    extensions: Vec<&'static Extension>,
}

impl FnTable {
    /// Adds functions. A name given twice is a mistake of the crates that a test finds: the last one stays.
    pub fn add(&mut self, functions: &[(&'static str, PgFn)]) {
        self.functions.extend(functions.iter().copied());
    }

    /// The function of a `prosrc`.
    pub fn get(&self, source: &str) -> Option<PgFn> {
        self.functions.get(source).copied()
    }

    /// Adds the functions of a library: those of the language C, whose `probin` names it.
    pub fn add_library(&mut self, library: &'static str, functions: &[(&'static str, PgFn)]) {
        self.libraries.entry(library).or_default().extend(functions.iter().copied());
    }

    /// Adds an extension and its functions.
    pub fn add_extension(&mut self, extension: &'static Extension) {
        self.add_library(extension.library, extension.functions);
        self.extensions.push(extension);
    }

    /// The function of a library: `None` without the library, `Some(None)` without the function in it.
    pub fn in_library(&self, file: &str, source: &str) -> Option<Option<PgFn>> {
        Some(self.libraries.get(library_name(file))?.get(source).copied())
    }

    /// The name a library was added with.
    pub fn library(&self, file: &str) -> Option<&'static str> {
        self.libraries.get_key_value(library_name(file)).map(|(name, _)| *name)
    }

    /// The extensions there are.
    pub fn extensions(&self) -> &[&'static Extension] {
        &self.extensions
    }

    /// How many there are.
    pub fn len(&self) -> usize {
        self.functions.len()
    }

    /// Whether there is none.
    pub fn is_empty(&self) -> bool {
        self.functions.is_empty()
    }
}

/// The error of a function of the catalogs without an implementation.
#[cold]
pub fn missing(info: &FnInfo) -> SqlError {
    SqlError::new(
        states::FEATURE_NOT_SUPPORTED,
        format!("function {} is not available in this server", info.name),
    )
}
