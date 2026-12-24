//! A new slot like another.

use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult, states};

use super::{
    Persistence, Slot, check_permissions, check_requirements, check_to_decode, create,
    does_not_exist, end_session, find, finished, release, start_logical, unfinished,
};
use crate::logical::node::slots;
use crate::logical::{Value, not_now, record, some_lsn};

/// The arguments are the slot, the new one, whether it is temporary and the plugin, the last two if they are given.
pub(super) fn copy(s: &mut Session, call: &mut FnCall<'_>, logical: bool) -> Value {
    let (from, name) = (call.arg_str(0)?, call.arg_str(1)?);
    if logical {
        check_to_decode(s)?;
    } else {
        check_permissions(s)?;
        check_requirements(s)?;
    }
    let source = find(s, from)?.ok_or_else(|| does_not_exist(from))?;
    check_source(&source, logical)?;
    let temporary = call.arg_opt(2).map(Datum::as_bool).transpose()?;
    let temporary = temporary.unwrap_or(source.persistence == Persistence::Temporary);
    let mut slot = Slot { name: name.to_owned(), ..Slot::default() };
    if logical {
        slot.plugin = call.arg_opt(3).map_or(Ok(source.plugin.as_str()), Datum::as_str)?.to_owned();
        slot.database = s.database;
        slot.persistence = unfinished(temporary);
        start_logical(s, &slot, source.restart)?;
    } else {
        slot.restart = source.restart;
        slot.persistence = if temporary { Persistence::Temporary } else { Persistence::Persistent };
        create(s, &slot)?;
    }
    let confirmed = match fill(s, &source, name) {
        Ok(confirmed) => confirmed,
        Err(error) => {
            // A physical one that was to last stays, as one that is not used.
            release(s, name)?;
            end_session(s)?;
            return Err(error);
        }
    };
    release(s, name)?;
    record(s, call, vec![Some(name.into()), some_lsn(confirmed)])
}

fn check_source(source: &Slot, logical: bool) -> SqlResult<()> {
    let name = &source.name;
    if source.is_logical() != logical {
        // The reference says it the other way round.
        let (is, wanted) =
            if source.is_logical() { ("physical", "logical") } else { ("logical", "physical") };
        let text =
            format!("cannot copy {is} replication slot \"{name}\" as a {wanted} replication slot");
        return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, text));
    }
    if source.restart == 0 {
        return Err(not_now("cannot copy a replication slot that doesn't reserve WAL"));
    }
    if source.invalidated.is_some() {
        return Err(not_now(format!("cannot copy invalidated replication slot \"{name}\"")));
    }
    Ok(())
}

/// Gives the new slot what the other has now, which may have moved meanwhile.
fn fill(s: &mut Session, source: &Slot, name: &str) -> SqlResult<u64> {
    let from = &source.name;
    slots(s, &mut |all| {
        let now = all.iter().find(|slot| slot.name == *from).cloned().unwrap_or_default();
        if now.restart < source.restart
            || now.is_logical() != source.is_logical()
            || now.name != *from
        {
            return Err(SqlError::internal(format!("could not copy replication slot \"{from}\""))
                .detail("The source replication slot was modified incompatibly during the copy operation."));
        }
        if now.is_logical() && now.confirmed == 0 {
            let text = format!("cannot copy unfinished logical replication slot \"{from}\"");
            return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, text)
                .hint("Retry when the source replication slot's confirmed_flush_lsn is valid."));
        }
        if now.invalidated.is_some() {
            return Err(SqlError::internal(format!("cannot copy replication slot \"{from}\""))
                .detail("The source replication slot was invalidated during the copy operation."));
        }
        let slot = all.iter_mut().find(|slot| slot.name == name);
        let slot = slot.ok_or_else(|| does_not_exist(name))?;
        (slot.restart, slot.confirmed) = (now.restart, now.confirmed);
        finished(slot);
        Ok(now.confirmed)
    })
}
