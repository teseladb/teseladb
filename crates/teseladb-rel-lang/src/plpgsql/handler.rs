//! Translated from src/pl/plpgsql/src/pl_handler.c of the reference (see NOTICE): how the session calls the procedural
//! language.

use std::any::Any;
use std::rc::Rc;

use teseladb_rel_core::fmgr::FnCall;
use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::trigger::{EventTriggerData, TriggerData};
use teseladb_rel_core::{CacheId, Datum, Oid, Row, Session, SqlError, SqlResult};

use super::ast::TriggerKind;
use super::compile::{self, CallShape};
use super::exec;
use crate::language::{Language, can_end_transaction};
use crate::types::{self, Arguments};

/// The procedural language.
pub struct Plpgsql;

/// What a function is called with, when a trigger calls it.
fn context<T: Any>(call: &FnCall<'_>) -> Option<Rc<T>> {
    call.state.context.clone()?.downcast().ok()
}

/// Whether the statement in course can end the transaction from this function.
fn is_atomic(s: &mut Session, function: Oid) -> SqlResult<bool> {
    let row = s.need(CacheId::Procoid, &[function.into()])?;
    let is_procedure = row.char(pg_proc::PROKIND)? == pg_proc::PROKIND_PROCEDURE;
    Ok(!is_procedure || !can_end_transaction(s))
}

/// The types a function cannot have, before its text is read.
fn check_types(s: &mut Session, row: &Row) -> SqlResult<TriggerKind> {
    let result = row.oid(pg_proc::PRORETTYPE)?;
    let mut trigger = TriggerKind::Not;
    if s.type_info(result)?.kind == pg_type::TYPTYPE_PSEUDO {
        match result {
            pg_type::TRIGGEROID => trigger = TriggerKind::Row,
            pg_type::EVENT_TRIGGEROID => trigger = TriggerKind::Event,
            pg_type::RECORDOID | pg_type::VOIDOID => {}
            _ if types::is_polymorphic(result) => {}
            _ => return Err(refused(s, "return", result)?),
        }
    }
    for argument in Arguments::of(row)?.types {
        let is_pseudo = s.type_info(argument)?.kind == pg_type::TYPTYPE_PSEUDO;
        if is_pseudo && argument != pg_type::RECORDOID && !types::is_polymorphic(argument) {
            return Err(refused(s, "accept", argument)?);
        }
    }
    Ok(trigger)
}

fn refused(s: &mut Session, what: &str, oid: Oid) -> SqlResult<SqlError> {
    let of = types::format_type(s, oid)?;
    Ok(SqlError::unsupported(format!("PL/pgSQL functions cannot {what} type {of}")))
}

impl Language for Plpgsql {
    fn validate(&self, s: &mut Session, function: Oid) -> SqlResult<()> {
        let row = s.need(CacheId::Procoid, &[function.into()])?;
        let trigger = check_types(s, &row)?;
        if s.guc.on("check_function_bodies", true) {
            let shape = CallShape { function, trigger, ..CallShape::default() };
            compile::compile(s, &row, &shape, true)?;
        }
        Ok(())
    }

    fn call(&self, s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
        let function = call.info.oid;
        let shape = CallShape { function, collation: call.collation, ..CallShape::default() };
        if let Some(data) = context::<TriggerData>(call) {
            let shape = CallShape { trigger: TriggerKind::Row, of: data.trigger.oid, ..shape };
            let function = compile::function(s, shape)?;
            return exec::call_trigger(s, function, data).map(|()| None);
        }
        if let Some(data) = context::<EventTriggerData>(call) {
            let function =
                compile::function(s, CallShape { trigger: TriggerKind::Event, ..shape })?;
            return exec::call_event_trigger(s, function, data).map(|()| None);
        }
        let atomic = is_atomic(s, function)?;
        let (arguments, result) = (call.info.arg_types.clone(), call.info.result_type);
        let function = compile::function(s, CallShape { arguments, result, ..shape })?;
        exec::call_function(s, function, call, atomic)
    }

    fn inline(&self, s: &mut Session, text: &str) -> SqlResult<()> {
        let atomic = !can_end_transaction(s);
        let function = Rc::new(compile::compile_inline(s, text)?);
        exec::run_inline(s, function, atomic)
    }
}
