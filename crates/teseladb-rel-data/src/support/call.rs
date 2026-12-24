//! Calls to the functions of other types.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{
    Datum, FnCall, FnInfo, FnState, Oid, Session, SqlError, SqlResult, functions, states,
};

use super::{Fail, Read};

/// A function found once and called many times.
pub struct Func {
    info: Rc<FnInfo>,
    state: FnState,
}

impl Func {
    /// The function of an identifier.
    pub fn new(s: &mut Session, oid: Oid) -> SqlResult<Func> {
        Ok(Func { info: s.function(oid)?, state: FnState::default() })
    }

    /// Calls it.
    pub fn call(
        &mut self,
        s: &mut Session,
        collation: Oid,
        args: &[Option<Datum>],
    ) -> SqlResult<Option<Datum>> {
        s.invoke(&mut FnCall { args, collation, info: &self.info, state: &mut self.state })
    }

    /// Calls an operator of two values; a null result is `false`.
    pub fn test(
        &mut self,
        s: &mut Session,
        collation: Oid,
        a: &Datum,
        b: &Datum,
    ) -> SqlResult<bool> {
        let args = [Some(a.clone()), Some(b.clone())];
        self.call(s, collation, &args)?.map_or(Ok(false), |v| v.as_bool())
    }

    /// Calls the comparison of two values.
    pub fn compare(
        &mut self,
        s: &mut Session,
        collation: Oid,
        a: &Datum,
        b: &Datum,
    ) -> SqlResult<i32> {
        let args = [Some(a.clone()), Some(b.clone())];
        self.value(s, collation, &args)?.as_i32()
    }

    /// Calls a function that may keep an error of its data for the caller.
    pub fn read(&mut self, s: &mut Session, args: &[Option<Datum>]) -> Read<Option<Datum>> {
        self.state.soft_error = Some(None);
        let value = self.call(s, Oid::INVALID, args)?;
        match self.state.soft_error.take() {
            Some(Some(e)) => Err(Fail::Soft(e)),
            _ => Ok(value),
        }
    }

    /// Calls a function that never gives a null.
    pub fn value(
        &mut self,
        s: &mut Session,
        collation: Oid,
        args: &[Option<Datum>],
    ) -> SqlResult<Datum> {
        self.call(s, collation, args)?
            .ok_or_else(|| SqlError::internal(format!("function {} returned NULL", self.info.oid)))
    }
}

/// One of the four functions that read and write the values of a type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum IoKind {
    Input,
    Output,
    Receive,
    Send,
}

/// A function that reads or writes the values of a type.
pub struct Io {
    func: Func,
    param: Oid,
    /// The type.
    pub type_oid: Oid,
    /// The character between its values in the text of an array.
    pub delimiter: u8,
}

impl Io {
    /// The function of a type. The types without a binary format fail here.
    pub fn new(s: &mut Session, type_oid: Oid, kind: IoKind) -> SqlResult<Io> {
        let info = s.type_info(type_oid)?;
        let function = info.io[kind as usize];
        if !function.is_valid() {
            let name = format_type(s, type_oid)?;
            let message = match kind {
                IoKind::Input => format!("no input function available for type {name}"),
                IoKind::Output => format!("no output function available for type {name}"),
                IoKind::Receive => format!("no binary input function available for type {name}"),
                IoKind::Send => format!("no binary output function available for type {name}"),
            };
            return Err(SqlError::new(states::UNDEFINED_FUNCTION, message));
        }
        Ok(Io {
            func: Func::new(s, function)?,
            param: if info.element.is_valid() { info.element } else { type_oid },
            type_oid,
            delimiter: info.row.char(pg_type::TYPDELIM)?,
        })
    }

    /// Reads a value from its text, or from its binary form with `IoKind::Receive`. An error of the data comes as soft.
    pub fn read(
        &mut self,
        s: &mut Session,
        text: Option<&[u8]>,
        type_mod: i32,
    ) -> Read<Option<Datum>> {
        let args = [text.map(Datum::bytes), Some(self.param.into()), Some(type_mod.into())];
        self.func.read(s, &args)
    }

    /// Writes a value.
    pub fn write(&mut self, s: &mut Session, value: &Datum) -> SqlResult<Rc<[u8]>> {
        match self.func.value(s, Oid::INVALID, &[Some(value.clone())])? {
            Datum::Bytes(bytes) => Ok(bytes),
            other => Err(SqlError::internal(format!("an output function gave {other:?}"))),
        }
    }
}

/// The name of a type for an error.
pub fn format_type(s: &mut Session, oid: Oid) -> SqlResult<String> {
    let args = [Some(oid.into()), None];
    let name = s.call(functions::F_FORMAT_TYPE, Oid::INVALID, &args)?;
    name.map_or(Ok("???".into()), |v| v.as_str().map(str::to_owned))
}

struct Series(Box<dyn Iterator<Item = SqlResult<Option<Datum>>>>);

/// Gives the next value of a function that returns a set. `make` runs in the first call and gives them all.
pub fn next_of<I>(
    call: &mut FnCall<'_>,
    make: impl FnOnce(&mut FnCall<'_>) -> SqlResult<I>,
) -> SqlResult<Option<Datum>>
where
    I: Iterator<Item = SqlResult<Option<Datum>>> + 'static,
{
    if !call.state.extra.as_ref().is_some_and(|e| e.is::<Series>()) {
        let series = Series(Box::new(make(call)?));
        call.state.extra = Some(Box::new(series));
        call.state.set.done = false;
    }
    let series = call.state.extra.as_mut().and_then(|e| e.downcast_mut::<Series>());
    match series.and_then(|s| s.0.next()) {
        Some(value) => value,
        None => {
            call.state.extra = None;
            call.state.set.done = true;
            Ok(None)
        }
    }
}
