//! Translated from replication/logical/logicalfuncs.c of the reference (see NOTICE), with what CreateDecodingContext of
//! replication/logical/logical.c checks: the changes that a slot gives to a statement.

use teseladb_rel_catalog::describe::regtypes::format_procedure;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Datum, FnCall, Oid, PgFn, Row, Session, SqlError, SqlResult, states};

use super::changes::Changes;
use super::decoding::check_plugin;
use super::node::shared;
use super::pgoutput::{Options, PgOutput};
use super::slots::{Slot, acquire, check_to_decode, confirm, holding};
use super::{Lsn, Value, lsn, mark, not_now, position, rows};
use crate::encoding::Encoding;

pub(crate) const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_logical_slot_get_changes", |s, call| changes(s, call, true, false)),
    ("pg_logical_slot_peek_changes", |s, call| changes(s, call, false, false)),
    ("pg_logical_slot_get_binary_changes", |s, call| changes(s, call, true, true)),
    ("pg_logical_slot_peek_binary_changes", |s, call| changes(s, call, false, true)),
];

/// How long is waited for what was committed to be readable, in microseconds: what a transaction that has not ended holds
/// back is given another time.
const PATIENCE: i64 = 1_000_000;
/// And how long between one look and the next.
const PAUSE: u64 = 2_000;

/// The names and the values, one after the other.
fn options(s: &mut Session, value: &Datum) -> SqlResult<Vec<(String, String)>> {
    let layout = s.type_info(pg_type::TEXTOID)?.layout;
    let array = Array::from_datum(value, layout)?;
    if array.lengths.len() > 1 {
        return Err(SqlError::unsupported("array must be one-dimensional"));
    }
    let Some(values) = array.values.iter().map(Option::as_ref).collect::<Option<Vec<_>>>() else {
        return Err(SqlError::unsupported("array must not contain nulls"));
    };
    if values.len() % 2 != 0 {
        return Err(SqlError::unsupported("array must have even number of elements"));
    }
    let text = |of: &Datum| of.as_str().map(str::to_owned);
    values.as_chunks::<2>().0.iter().map(|[name, value]| Ok((text(name)?, text(value)?))).collect()
}

/// The line that says which slot was read when something failed.
pub(super) fn within(slot: &Slot, callback: &str, error: SqlError) -> SqlError {
    let Slot { name, plugin, .. } = slot;
    error.within(format!("slot \"{name}\", output plugin \"{plugin}\", in the {callback} callback"))
}

/// Whether changes can be read of a slot from here.
pub(super) fn check(s: &mut Session, slot: &Slot) -> SqlResult<()> {
    let name = &slot.name;
    if !slot.is_logical() {
        return Err(not_now("cannot use physical replication slot for logical decoding"));
    }
    if slot.database != s.database {
        let text = format!("replication slot \"{name}\" was not created in this database");
        return Err(not_now(text));
    }
    check_plugin(s, &slot.plugin)
}

/// How much of the changes is asked for.
struct Limits {
    /// The position after which no transaction begins, 0 for none.
    upto: Lsn,
    /// The number of messages, 0 for all.
    most: usize,
}

type Message = (Lsn, u32, Vec<u8>);

/// Reads what was committed until now and gives it with the position from which the next one goes on.
fn read(
    s: &mut Session,
    slot: &Slot,
    mut plugin: PgOutput,
    limits: &Limits,
) -> SqlResult<(Vec<Message>, Lsn)> {
    let end = shared(s)?.cluster.now();
    let mut changes = Changes::new(mark(slot.confirmed.saturating_sub(1)));
    let mut out = Vec::new();
    let until = s.env().now() + PATIENCE;
    while changes.upto < end {
        let before = changes.upto;
        let commits = changes.next(s, end, &mut plugin)?;
        for commit in commits {
            let past = changes.past()?;
            plugin
                .transaction(past, &commit, &mut |at, xid, text| {
                    out.push((at, xid, text));
                    Ok(())
                })
                .map_err(|e| within(slot, "change", e))?;
            let next = commit.position() + 1;
            let is_enough = limits.upto != 0 && limits.upto <= next
                || limits.most != 0 && limits.most <= out.len();
            if is_enough {
                return Ok((out, next));
            }
        }
        if limits.upto != 0 && limits.upto <= position(changes.upto) {
            break;
        }
        if changes.upto == before {
            if s.env().now() >= until {
                break;
            }
            s.env().sleep(PAUSE)?;
        }
        s.check()?;
    }
    Ok((out, position(changes.upto) + 1))
}

fn changes(s: &mut Session, call: &mut FnCall<'_>, confirms: bool, binary: bool) -> Value {
    check_to_decode(s)?;
    let missing = |what: &str| {
        SqlError::new(states::NULL_VALUE_NOT_ALLOWED, format!("{what} must not be null"))
    };
    let name = call.arg_opt(0).ok_or_else(|| missing("slot name"))?.as_str()?.to_owned();
    let upto = call.arg_opt(1).map_or(Ok(0), Datum::as_i64)? as Lsn;
    let most = call.arg_opt(2).map_or(Ok(0), Datum::as_i32)?;
    let limits = Limits { upto, most: if most < 0 { 1 } else { most as usize } };
    let given = call.arg_opt(3).ok_or_else(|| missing("options array"))?;
    let options = options(s, given)?;
    let slot = acquire(s, &name, true)?;
    let function = call.info.oid;
    let found = holding(s, &name, |s| {
        check(s, &slot)?;
        let options = Options::parse(&options).map_err(|e| within(&slot, "startup", e))?;
        if !binary {
            let function = format_procedure(s, function)?;
            return Err(SqlError::unsupported(format!(
                "logical decoding output plugin \"{}\" produces binary output, but function \"{function}\" expects textual data",
                slot.plugin
            )));
        }
        // The texts are given to a function of the server, so they are in its encoding.
        let plugin = PgOutput::new(options, Encoding::default());
        let (found, end) = read(s, &slot, plugin, &limits)?;
        if confirms {
            confirm(s, &name, end, end)?;
        }
        Ok(found)
    })?;
    let row = |(at, xid, text): Message| {
        Row(vec![Some(lsn(at)), Some(Datum::Oid(Oid(xid))), Some(Datum::bytes(text))])
    };
    rows(call, found.into_iter().map(row).collect())
}
