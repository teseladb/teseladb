//! Translated from tcop/fastpath.c of the reference (see NOTICE): the call of a function by its identifier, which is how
//! the clients read large objects.

use teseladb_rel_core::ids::{pg_namespace, pg_proc};
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_sqlwire::rel::message::Body;
use teseladb_sqlwire::rel::out;

use super::{check_block, logged, output, params};
use crate::channel::{self, Channel};
use crate::portal;

const KIND_FUNCTION: u8 = b'f';

/// `FunctionCall`.
pub(super) fn call(s: &mut Session, body: Body<'_>) -> SqlResult<()> {
    check_block(s, false)?;
    let (was_logged, what) = portal::with_snapshot(s, |s| call_active(s, body))?;
    logged::ended(s, was_logged, |_| (what, None));
    Ok(())
}

fn denied(kind: &str, name: &str) -> SqlError {
    let message = format!("permission denied for {kind} {name}");
    SqlError::new(states::INSUFFICIENT_PRIVILEGE, message)
}

fn may(s: &mut Session, check: Oid, object: Oid, privilege: &str) -> SqlResult<bool> {
    let args = [Some(object.into()), Some(Datum::text(privilege))];
    Ok(s.call(check, Oid::INVALID, &args)?.map(|v| v.as_bool()).transpose()? == Some(true))
}

/// Calls it, and says whether the call went to the log and what goes.
fn call_active(s: &mut Session, mut body: Body<'_>) -> SqlResult<(bool, String)> {
    let channel = channel::of(s)?;
    let function = Oid(body.u32()?);
    let row = s.lookup(CacheId::Procoid, &[function.into()])?.ok_or_else(|| {
        let message = format!("function with OID {function} does not exist");
        SqlError::new(states::UNDEFINED_FUNCTION, message)
    })?;
    let name = row.str(pg_proc::PRONAME)?;
    if row.char(pg_proc::PROKIND)? != KIND_FUNCTION || row.bool(pg_proc::PRORETSET)? {
        let message = format!("cannot call function \"{name}\" via fastpath interface");
        return Err(SqlError::unsupported(message));
    }
    let what = format!("fastpath function call: \"{name}\" (OID {function})");
    let was_logged = logged::call(s, &what);
    let schema = row.oid(pg_proc::PRONAMESPACE)?;
    if !may(s, functions::F_HAS_SCHEMA_PRIVILEGE_OID_TEXT, schema, "USAGE")? {
        let schema = s.need(CacheId::Namespaceoid, &[schema.into()])?;
        return Err(denied("schema", schema.str(pg_namespace::NSPNAME)?));
    }
    if !may(s, functions::F_HAS_FUNCTION_PRIVILEGE_OID_TEXT, function, "EXECUTE")? {
        return Err(denied("function", name));
    }
    let info = s.function(function)?;
    let args = arguments(s, &channel, &mut body, &info.arg_types)?;
    let format = body.i16()?;
    body.end()?;
    let result = s.call(function, Oid::INVALID, &args)?;
    s.check()?;
    let result = match result {
        Some(value) => Some(output::value(s, &channel, info.result_type, format, value)?),
        None => None,
    };
    channel.write(s, |out| out::function_result(out, result.as_deref()))?;
    Ok((was_logged, what))
}

fn arguments(
    s: &mut Session,
    channel: &Channel,
    body: &mut Body<'_>,
    types: &[Oid],
) -> SqlResult<Vec<Option<Datum>>> {
    let violation = |message| Err(SqlError::new(states::PROTOCOL_VIOLATION, message));
    let formats = body.formats()?;
    let (count, needed) = (body.count()?, types.len());
    if count != needed {
        return violation(format!(
            "function call message contains {count} arguments but function requires {needed}"
        ));
    }
    if formats.len() > 1 && formats.len() != count {
        return violation(format!(
            "function call message contains {} argument formats but {count} arguments",
            formats.len()
        ));
    }
    let mut args = Vec::with_capacity(count);
    for (i, type_oid) in types.iter().enumerate() {
        let bytes = match body.i32()? {
            -1 => None,
            length => match usize::try_from(length) {
                Ok(length) => Some(body.take(length)?),
                Err(_) => {
                    let message = "in function call message";
                    return violation(format!("invalid argument size {length} {message}"));
                }
            },
        };
        let format = formats.get(if formats.len() == 1 { 0 } else { i }).copied().unwrap_or(0);
        let what = format!("function argument {}", i + 1);
        let given =
            params::read(s, channel, *type_oid, format, bytes, &what).map_err(|(e, _)| e)?;
        args.push(given);
    }
    Ok(args)
}
