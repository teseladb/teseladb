//! Translated from utils/misc/guc_funcs.c of the reference (see NOTICE): `SET` and `RESET`.

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_nodes::{A_Const, Node, TypeName, VariableSetKind, VariableSetStmt};

use super::state::{self, Action, Change, set};
use super::table::{Context, Source, flag};
use super::{check, show};
use teseladb_sqlwire::rel::out;

use teseladb_rel_txn::xact::block;

use crate::{channel, encoding, prepare};

/// A name as the grammar reads it back: between quotes if it needs them.
fn quoted(s: &mut Session, name: &str) -> SqlResult<String> {
    let args = [Some(Datum::text(name))];
    let quoted = s.call(functions::F_QUOTE_IDENT, Oid::INVALID, &args)?;
    let quoted = quoted.ok_or_else(|| SqlError::internal("a name was quoted as null"))?;
    Ok(quoted.as_str()?.to_owned())
}

/// An interval of `SET TIME ZONE`, written with the parts its type asks for.
fn interval(s: &mut Session, text: &str, type_name: &TypeName) -> SqlResult<String> {
    let (type_oid, type_mod) = prepare::type_named(s, type_name, "")?;
    if type_oid != pg_type::INTERVALOID {
        return Err(SqlError::internal("SET has a constant of a type that is not an interval"));
    }
    let args = [Some(Datum::text(text)), Some(Oid::INVALID.into()), Some(Datum::Int4(type_mod))];
    let read = s.call(functions::F_INTERVAL_IN, Oid::INVALID, &args)?;
    let written = s.call(functions::F_INTERVAL_OUT, Oid::INVALID, &[read])?;
    let written = written.ok_or_else(|| SqlError::internal("an interval was written as null"))?;
    Ok(format!("INTERVAL '{}'", written.as_str()?))
}

/// The arguments of `SET` as one text; `None` when there are none.
pub(super) fn flatten(s: &mut Session, name: &str, args: &[Node]) -> SqlResult<Option<String>> {
    if args.is_empty() {
        return Ok(None);
    }
    let invalid = |message: String| Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    let flags = state::find(s, name).map_or(0, |v| v.flags);
    let is_null = |n: &Node| matches!(n, Node::A_Const(c) if c.isnull);
    if flags & flag::LIST_INPUT != 0 {
        if let [one] = args
            && is_null(one)
        {
            return Ok(Some(String::new()));
        }
    } else if args.len() != 1 {
        return invalid(format!("SET {name} takes only one argument"));
    }
    let mut texts = Vec::with_capacity(args.len());
    for arg in args {
        let (constant, type_name) = match arg {
            Node::TypeCast(cast) => (cast.arg.as_ref(), cast.type_name.as_deref()),
            other => (Some(other), None),
        };
        let Some(Node::A_Const(constant)) = constant else {
            return Err(SqlError::internal("SET has an argument that is not a constant"));
        };
        if constant.isnull {
            return invalid(format!("NULL is an invalid value for {name}"));
        }
        texts.push(text_of(s, constant, type_name, flags)?);
    }
    Ok(Some(texts.join(", ")))
}

fn text_of(
    s: &mut Session,
    constant: &A_Const,
    type_name: Option<&TypeName>,
    flags: u32,
) -> SqlResult<String> {
    match (&constant.val, type_name) {
        (Node::Integer(n), _) => Ok(n.to_string()),
        (Node::Float(n), _) => Ok(n.to_string()),
        (Node::String(text), Some(type_name)) => interval(s, text, type_name),
        (Node::String(text), None) if flags & flag::LIST_QUOTE != 0 => quoted(s, text),
        (Node::String(text), None) => Ok(text.clone()),
        _ => Err(SqlError::internal("SET has a constant of an unknown kind")),
    }
}

/// Changes a variable for a statement of the client.
pub fn set_from_client(
    s: &mut Session,
    name: &str,
    value: Option<&str>,
    local: bool,
) -> SqlResult<()> {
    let user = s.user;
    let context = if check::is_superuser(s, user)? { Context::Suset } else { Context::Userset };
    let action = if local { Action::Local } else { Action::Set };
    set(s, Change { name, value, context, source: Source::Session, action }, true)?;
    Ok(())
}

/// The modes of a list of options, with a prefix for the names of their variables.
fn set_modes(s: &mut Session, options: &[Node], prefix: &str, local: bool) -> SqlResult<()> {
    const KNOWN: [&str; 3] =
        ["transaction_isolation", "transaction_read_only", "transaction_deferrable"];
    for option in options {
        let Node::DefElem(option) = option else {
            return Err(SqlError::internal("a mode of a transaction is not an option"));
        };
        let name = option.defname.as_deref().unwrap_or_default();
        if !KNOWN.contains(&name) {
            let message = format!("unexpected SET TRANSACTION element: {name}");
            return Err(SqlError::internal(message));
        }
        let name = format!("{prefix}{name}");
        let value = flatten(s, &name, option.arg.as_slice())?;
        set_from_client(s, &name, value.as_deref(), local)?;
    }
    Ok(())
}

/// The modes of `BEGIN`.
pub fn set_transaction_modes(s: &mut Session, options: &[Node]) -> SqlResult<()> {
    set_modes(s, options, "", true)
}

/// `SET` and `RESET`.
pub fn set_statement(s: &mut Session, command: &VariableSetStmt, top: bool) -> SqlResult<()> {
    let name = command.name.as_deref().unwrap_or_default();
    let local = command.is_local;
    match command.kind {
        VariableSetKind::VarSetValue | VariableSetKind::VarSetCurrent => {
            if local {
                block::warn_no_transaction_block(s, top, "SET LOCAL");
            }
            let value = if command.kind == VariableSetKind::VarSetValue {
                flatten(s, name, &command.args)?
            } else {
                Some(show::by_name(s, name)?.1)
            };
            set_from_client(s, name, value.as_deref(), local)
        }
        VariableSetKind::VarSetMulti => match name {
            "TRANSACTION" => {
                block::warn_no_transaction_block(s, top, "SET TRANSACTION");
                set_modes(s, &command.args, "", local)
            }
            "SESSION CHARACTERISTICS" => set_modes(s, &command.args, "default_", local),
            "TRANSACTION SNAPSHOT" => {
                if local {
                    let message = "SET LOCAL TRANSACTION SNAPSHOT is not implemented";
                    return Err(SqlError::unsupported(message));
                }
                block::warn_no_transaction_block(s, top, "SET TRANSACTION");
                let id = flatten(s, name, &command.args)?.unwrap_or_default();
                s.txn().import_snapshot(s, &id)
            }
            other => Err(SqlError::internal(format!("unexpected SET MULTI element: {other}"))),
        },
        VariableSetKind::VarSetDefault | VariableSetKind::VarReset => {
            if local && command.kind == VariableSetKind::VarSetDefault {
                block::warn_no_transaction_block(s, top, "SET LOCAL");
            }
            set_from_client(s, name, None, local)
        }
        VariableSetKind::VarResetAll => state::reset_all(s),
    }
}

/// Tells the client of the variables that changed.
pub fn report_changes(s: &mut Session) -> SqlResult<()> {
    let changes = state::take_changes(s);
    if changes.is_empty() {
        return Ok(());
    }
    let channel = channel::of(s)?;
    for (name, value) in changes {
        let value = encoding::to_client(s, &channel.encoding(), &value)?.into_owned();
        channel.write(s, |out| out::parameter_status(out, &name, &value))?;
    }
    Ok(())
}
