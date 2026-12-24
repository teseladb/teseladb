//! Translated from src/backend/utils/adt/lockfuncs.c of the reference (see NOTICE): the functions of the advisory locks
//! (033 FR-006).

use teseladb_rel_core::error::Severity;
use teseladb_rel_core::fmgr::{FnCall, PgFn};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Datum, Session, SqlError, SqlResult, states};

use super::{EXCLUSIVE, Object, SHARE, mode_name};
use crate::service::Txns;

type Answer = SqlResult<Option<Datum>>;

/// The functions, by `prosrc`.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_advisory_lock_int8", take::<false, false, false>),
    ("pg_try_advisory_lock_int8", take::<true, false, false>),
    ("pg_advisory_xact_lock_int8", take::<false, true, false>),
    ("pg_try_advisory_xact_lock_int8", take::<true, true, false>),
    ("pg_advisory_lock_shared_int8", take::<false, false, true>),
    ("pg_try_advisory_lock_shared_int8", take::<true, false, true>),
    ("pg_advisory_xact_lock_shared_int8", take::<false, true, true>),
    ("pg_try_advisory_xact_lock_shared_int8", take::<true, true, true>),
    ("pg_advisory_lock_int4", take::<false, false, false>),
    ("pg_try_advisory_lock_int4", take::<true, false, false>),
    ("pg_advisory_xact_lock_int4", take::<false, true, false>),
    ("pg_try_advisory_xact_lock_int4", take::<true, true, false>),
    ("pg_advisory_lock_shared_int4", take::<false, false, true>),
    ("pg_try_advisory_lock_shared_int4", take::<true, false, true>),
    ("pg_advisory_xact_lock_shared_int4", take::<false, true, true>),
    ("pg_try_advisory_xact_lock_shared_int4", take::<true, true, true>),
    ("pg_advisory_unlock_int8", release::<false>),
    ("pg_advisory_unlock_shared_int8", release::<true>),
    ("pg_advisory_unlock_int4", release::<false>),
    ("pg_advisory_unlock_shared_int4", release::<true>),
    ("pg_advisory_unlock_all", release_all),
];

/// What the arguments name: a number of 64 bits, or two of 32.
fn object(s: &Session, call: &FnCall<'_>) -> SqlResult<Object> {
    let database = s.database;
    Ok(match call.arg(0)? {
        Datum::Int8(key) => {
            let (high, low) = ((key.cast_unsigned() >> 32) as u32, key.cast_unsigned() as u32);
            Object::Advisory { database, high, low, kind: 1 }
        }
        _ => {
            let (high, low) = (call.arg_i32(0)?.cast_unsigned(), call.arg_i32(1)?.cast_unsigned());
            Object::Advisory { database, high, low, kind: 2 }
        }
    })
}

fn mode(shared: bool) -> u8 {
    if shared { SHARE } else { EXCLUSIVE }
}

/// What a function of `void` gives, a zero of four bytes: one declared again over the same code as giving an `int` reads
/// it, and nobody else does.
const VOID: Datum = Datum::Int4(0);

fn take<const TRY: bool, const XACT: bool, const SHARED: bool>(
    s: &mut Session,
    call: &mut FnCall<'_>,
) -> Answer {
    let object = object(s, call)?;
    let txns = Txns::of(s)?;
    let wait = if TRY { WaitPolicy::Skip } else { WaitPolicy::Block };
    let taken = txns.lock_advisory(s, object, mode(SHARED), XACT, wait)?;
    Ok(Some(if TRY { Datum::Bool(taken) } else { VOID }))
}

fn release<const SHARED: bool>(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let object = object(s, call)?;
    let had = Txns::of(s)?.advisory(s, |a| a.release(object, mode(SHARED)))?;
    if !had {
        let message = format!("you don't own a lock of type {}", mode_name(mode(SHARED)));
        s.notice(SqlError::message(Severity::Warning, states::WARNING, message));
    }
    Ok(Some(Datum::Bool(had)))
}

fn release_all(s: &mut Session, _: &mut FnCall<'_>) -> Answer {
    Txns::of(s)?.advisory(s, |a| a.release_all())?;
    Ok(Some(VOID))
}
