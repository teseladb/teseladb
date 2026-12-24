//! The state of an aggregate between rows, and the calls of the functions that change it. Translated from
//! executor/nodeAgg.c of the reference (see NOTICE).

use std::any::Any;

use teseladb_rel_core::fmgr::AggState;
use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult};

use crate::lookup::{Site, check_execute_as};

/// The state of an aggregate for a group.
#[derive(Default)]
pub(crate) struct Value {
    pub value: Option<Datum>,
    /// The state of a type that is not of SQL, which its functions keep.
    pub internal: Option<Box<dyn Any>>,
    /// Whether the first value that is not null is the state.
    pub fresh: bool,
}

impl Value {
    pub fn new(initial: Option<Datum>) -> Value {
        Value { fresh: initial.is_none(), value: initial, internal: None }
    }

    pub fn is_null(&self) -> bool {
        self.value.is_none() && self.internal.is_none()
    }

    /// The bytes it takes out of its place.
    pub fn bytes(&self) -> usize {
        match &self.value {
            Some(Datum::Bytes(bytes)) => bytes.len(),
            _ => 0,
        }
    }

    /// Calls a function whose first argument is this state. The state it keeps for itself goes with the call.
    pub fn pass(
        &mut self,
        s: &mut Session,
        site: &mut Site,
        args: &mut [Option<Datum>],
    ) -> SqlResult<Option<Datum>> {
        // A strict function is not called with a null, and the state of its own is not one.
        args[0] = match &self.internal {
            Some(_) => Some(Datum::Bool(true)),
            None => self.value.clone(),
        };
        *own_state(site)? = self.internal.take();
        let result = site.call(s, args);
        self.internal = own_state(site)?.take();
        result
    }

    /// Adds a row, whose values are in `args` from the second one on.
    pub fn advance(
        &mut self,
        s: &mut Session,
        site: &mut Site,
        args: &mut [Option<Datum>],
    ) -> SqlResult<()> {
        if site.info.strict {
            if args[1..].iter().any(Option::is_none) {
                return Ok(());
            }
            if self.fresh {
                self.value = args.get(1).cloned().flatten();
                self.fresh = false;
                return Ok(());
            }
            if self.is_null() {
                return Ok(());
            }
        }
        self.value = self.pass(s, site, args)?;
        Ok(())
    }
}

/// Where the functions of an aggregate keep a state that is not of SQL.
pub(crate) fn own_state(site: &mut Site) -> SqlResult<&mut Option<Box<dyn Any>>> {
    let agg = site.state.agg.as_mut();
    agg.map(|a| &mut a.internal)
        .ok_or_else(|| SqlError::internal("a function of an aggregate has no place for its state"))
}

/// What the functions of an aggregate see of it.
#[derive(Clone)]
pub(crate) struct Seen {
    pub input_types: Vec<Oid>,
    pub direct_args: usize,
    pub window: bool,
    pub collation: Oid,
    pub owner: Oid,
}

impl Seen {
    /// One of the functions of the aggregate, which its owner has to be able to call.
    pub fn site(
        &self,
        s: &mut Session,
        function: Oid,
        types: Vec<Oid>,
        result: Oid,
        variadic: bool,
    ) -> SqlResult<Site> {
        check_execute_as(s, self.owner, function, "function")?;
        let mut site = Site::new(s, function, self.collation)?.typed(types, result, variadic);
        site.state.agg = Some(AggState {
            internal: None,
            input_types: self.input_types.clone(),
            direct_args: self.direct_args,
            window: self.window,
        });
        Ok(site)
    }
}

/// Who owns a function.
pub(crate) fn owner(s: &mut Session, function: Oid) -> SqlResult<Oid> {
    s.need(CacheId::Procoid, &[function.into()])?.oid(pg_proc::PROOWNER)
}

/// The state an aggregate starts with, from the text the catalog has.
pub(crate) fn initial(s: &mut Session, text: Option<&Datum>, of: Oid) -> SqlResult<Option<Datum>> {
    let Some(text) = text else { return Ok(None) };
    if of == pg_type::INTERNALOID {
        return Err(SqlError::internal("cannot accept a value of type internal"));
    }
    let info = s.type_info(of)?;
    let element = if info.element.is_valid() { info.element } else { of };
    let args = [Some(text.clone()), Some(element.into()), Some((-1).into())];
    s.call(info.io[0], Oid::INVALID, &args)
}
