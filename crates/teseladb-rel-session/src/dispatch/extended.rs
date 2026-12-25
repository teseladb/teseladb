//! Translated from `exec_parse_message`, `exec_bind_message`, `exec_execute_message` and the two that describe, of the
//! reference (see NOTICE): the extended protocol, by parts.

use std::rc::Rc;

use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::pipeline::{ParamTypes, Params, Pipeline};
use teseladb_rel_nodes::{CURSOR_OPT_PARALLEL_OK, Node};
use teseladb_rel_txn::xact::block;
use teseladb_sqlwire::rel::message::Body;
use teseladb_sqlwire::rel::out;

use super::output::{self, ToClient};
use super::{
    State, check_block, ends_block, finish_command, logged, only_command, params, start_command,
    utility,
};
use crate::channel::{self, Channel};
use crate::encoding;
use crate::node::activity;
use crate::portal::{self, Completion, Definition, Portal, Same};
use crate::prepare::{self, Source};

fn text(s: &mut Session, channel: &Channel, bytes: &[u8]) -> SqlResult<String> {
    Ok(encoding::to_server(s, channel.encoding(), bytes)?.into_owned())
}

/// `Parse`.
pub(super) fn parse(s: &mut Session, mut body: Body<'_>) -> SqlResult<()> {
    let channel = channel::of(s)?;
    let name = text(s, &channel, body.string()?)?;
    let query = body.string()?;
    let count = body.count()?;
    let types = (0..count).map(|_| body.u32().map(Oid)).collect::<SqlResult<Vec<_>>>()?;
    body.end()?;
    activity::running(s, &String::from_utf8_lossy(query));
    start_command(s)?;
    if name.is_empty() {
        prepare::set_unnamed(s, None);
    }
    let query = text(s, &channel, query)?;
    let parse = s.slot::<Pipeline>().parse;
    let mut statements = parse(s, &query)?;
    super::trees::raw(s, &statements);
    if statements.len() > 1 {
        let message = "cannot insert multiple commands into a prepared statement";
        return Err(SqlError::new(states::SYNTAX_ERROR, message));
    }
    let raw = statements.pop();
    if let Some(raw) = &raw {
        check_block(s, ends_block(raw.stmt.as_ref()))?;
    }
    let types = ParamTypes { types, fixed: false };
    let source = Rc::new(Source::new(s, raw, &query, types, CURSOR_OPT_PARALLEL_OK)?);
    s.check()?;
    if name.is_empty() {
        prepare::set_unnamed(s, Some(source));
    } else {
        prepare::store(s, &name, source, false)?;
    }
    // A block that failed has no commands to count: only what ends it, or nothing at all, comes this far.
    if !block::is_aborted_transaction_block_state(s) {
        s.txn().command_counter_increment(s)?;
    }
    channel.write(s, out::parse_complete)?;
    logged::parse_ended(s, &name, &query);
    Ok(())
}

fn source(s: &mut Session, name: &str) -> SqlResult<Rc<Source>> {
    if !name.is_empty() {
        return Ok(prepare::need(s, name)?.source.clone());
    }
    prepare::unnamed(s).ok_or_else(|| {
        let message = "unnamed prepared statement does not exist";
        SqlError::new(states::UNDEFINED_PSTATEMENT, message)
    })
}

fn violation(message: String) -> SqlError {
    SqlError::new(states::PROTOCOL_VIOLATION, message)
}

/// `Bind`.
pub(super) fn bind(s: &mut Session, mut body: Body<'_>) -> SqlResult<()> {
    let channel = channel::of(s)?;
    let portal_name = text(s, &channel, body.string()?)?;
    let name = text(s, &channel, body.string()?)?;
    let source = source(s, &name)?;
    activity::running(s, &source.text);
    start_command(s)?;
    let formats = body.formats()?;
    let count = body.count()?;
    if formats.len() > 1 && formats.len() != count {
        let formats = formats.len();
        return Err(violation(format!(
            "bind message has {formats} parameter formats but {count} parameters"
        )));
    }
    let needed = source.param_types.len();
    if count != needed {
        return Err(violation(format!(
            "bind message supplies {count} parameters, but prepared statement \"{name}\" requires {needed}"
        )));
    }
    let command = source.raw.as_ref().and_then(|r| r.stmt.as_ref());
    check_block(s, ends_block(command) && count == 0)?;
    // The name has to be free before the values are read.
    match portal::get(s, &portal_name) {
        Some(old) if portal_name.is_empty() => portal::drop_portal(s, &old)?,
        Some(_) => {
            let message = format!("cursor \"{portal_name}\" already exists");
            return Err(SqlError::new(states::DUPLICATE_CURSOR, message));
        }
        None => {}
    }
    let needs_snapshot = count > 0 || source.raw.as_ref().is_some_and(utility::is_analyzed);
    let mut make = |s: &mut Session| {
        let params = values(s, &channel, &mut body, &source.param_types, &formats, &portal_name)?;
        let result = body
            .formats()
            .and_then(|formats| body.end().map(|()| formats))
            .and_then(|formats| Ok((source.plans(s, &params)?, formats)));
        match result {
            Ok((statements, formats)) => Ok((params, statements, formats)),
            Err(e) => Err(params::with_params(s, e, &portal_name, &params)),
        }
    };
    let (params, statements, formats) =
        if needs_snapshot { portal::with_snapshot(s, make)? } else { make(s)? };
    let definition = Definition {
        prepared: (!name.is_empty()).then_some(name),
        text: source.text.clone(),
        tag: source.tag,
        statements,
        params: params.clone(),
        options: 0,
        visible: true,
    };
    let portal = portal::create(s, &portal_name, Same::Fail, definition)?;
    portal::start(s, &portal)
        .and_then(|()| portal::set_formats(&portal, &formats))
        .map_err(|e| params::with_params(s, e, &portal_name, &params))?;
    channel.write(s, out::bind_complete)?;
    logged::bind_ended(s, &portal_name, &portal);
    Ok(())
}

fn values(
    s: &mut Session,
    channel: &Channel,
    body: &mut Body<'_>,
    types: &[Oid],
    formats: &[i16],
    portal: &str,
) -> SqlResult<Params> {
    let mut values = Vec::with_capacity(types.len());
    for (i, type_oid) in types.iter().enumerate() {
        let format = match formats {
            [] => 0,
            [one] => *one,
            many => many.get(i).copied().unwrap_or_default(),
        };
        let what = format!("bind parameter {}", i + 1);
        let given = body
            .i32()
            .and_then(|length| match length {
                -1 => Ok(None),
                length => {
                    // A length under zero is more than the message has.
                    body.take(usize::try_from(length).unwrap_or(usize::MAX)).map(Some)
                }
            })
            .map_err(|e| (e, None))
            .and_then(|bytes| params::read(s, channel, *type_oid, format, bytes, &what));
        match given {
            Ok(value) => values.push((*type_oid, value)),
            Err((e, text)) => {
                let limit = s.guc.int("log_parameter_max_length_on_error", 0);
                let who = match portal {
                    "" => "unnamed portal".to_owned(),
                    name => format!("portal \"{name}\""),
                };
                let value = text.map(|t| format!(" = {}", params::quoted(&t, limit)));
                let value = value.unwrap_or_default();
                return Err(e.within(format!("{who} parameter ${}{value}", i + 1)));
            }
        }
    }
    Ok(values.into())
}

fn need_portal(s: &mut Session, name: &str) -> SqlResult<Rc<Portal>> {
    portal::get(s, name).ok_or_else(|| {
        let message = format!("portal \"{name}\" does not exist");
        SqlError::new(states::UNDEFINED_CURSOR, message)
    })
}

/// `Execute`.
pub(super) fn execute(s: &mut Session, mut body: Body<'_>) -> SqlResult<()> {
    let channel = channel::of(s)?;
    let name = text(s, &channel, body.string()?)?;
    let count = body.i32()?;
    body.end()?;
    let portal = need_portal(s, &name)?;
    if portal.tag.is_empty() {
        return channel.write(s, out::empty_query);
    }
    let command = only_command(&portal.statements);
    let ends = ends_block(command);
    let of_transaction = matches!(command, Some(Node::TransactionStmt(_)));
    activity::running(s, &portal.text);
    start_command(s)?;
    let is_fetch = !portal.is_at_start();
    let was_logged = logged::portal(s, &name, &portal, is_fetch);
    check_block(s, ends)?;
    s.check()?;
    let count = if count <= 0 { portal::ALL } else { i64::from(count) };
    // The client asks for the columns with `Describe`.
    let mut dest = ToClient::new(s, &portal, false)?;
    let mut nowhere = portal::Nowhere;
    let ran = if portal.desc().is_some() {
        portal::run(s, &portal, count, true, &mut dest)
    } else {
        portal::run(s, &portal, count, true, &mut nowhere)
    };
    let (ended, done) = match ran {
        Ok(ran) => ran,
        Err(e) => return Err(params::with_params(s, e, &name, &portal.params)),
    };
    if !ended {
        s.slot::<State>().pipelining = true;
        channel.write(s, out::portal_suspended)?;
        logged::portal_ended(s, was_logged, &name, &portal, (is_fetch, false));
        return Ok(());
    }
    let commits = of_transaction || s.slot::<State>().commit_at_once;
    if commits {
        finish_command(s)?;
    } else {
        s.txn().command_counter_increment(s)?;
        s.slot::<State>().pipelining = true;
        channel.unlimit_statement();
    }
    crate::stat::meter::completed(s, portal.tag);
    let text = done.unwrap_or_else(|| Completion::new(portal.tag, 0)).text();
    channel.write(s, |out| out::command_complete(out, &text))?;
    logged::portal_ended(s, was_logged, &name, &portal, (is_fetch, commits));
    Ok(())
}

/// `Describe`, of a statement or of a portal.
pub(super) fn describe(s: &mut Session, mut body: Body<'_>) -> SqlResult<()> {
    let channel = channel::of(s)?;
    let kind = body.byte()?;
    let name = text(s, &channel, body.string()?)?;
    body.end()?;
    match kind {
        b'S' => {
            start_command(s)?;
            let source = source(s, &name)?;
            check_block(s, source.desc().is_none())?;
            let types: Vec<u32> = source.param_types.iter().map(|t| t.0).collect();
            channel.write(s, |out| out::parameter_description(out, &types))?;
            let Some(desc) = source.desc() else { return channel.write(s, out::no_data) };
            // What it reads may be gone, which the client hears after its parameters.
            let origins = output::origins_of_source(s, &source)?;
            output::describe_rows(s, &channel, &desc, &origins, &[])
        }
        b'P' => {
            start_command(s)?;
            let portal = need_portal(s, &name)?;
            check_block(s, portal.desc().is_none())?;
            output::describe_portal(s, &portal)
        }
        other => Err(violation(format!("invalid DESCRIBE message subtype {other}"))),
    }
}

/// `Close`, of a statement or of a portal. It is no error if it is not there.
pub(super) fn close(s: &mut Session, mut body: Body<'_>) -> SqlResult<()> {
    let channel = channel::of(s)?;
    let kind = body.byte()?;
    let name = text(s, &channel, body.string()?)?;
    body.end()?;
    match kind {
        b'S' if name.is_empty() => prepare::set_unnamed(s, None),
        b'S' => prepare::forget(s, &name),
        b'P' => {
            if let Some(portal) = portal::get(s, &name) {
                portal::drop_portal(s, &portal)?;
            }
        }
        other => return Err(violation(format!("invalid CLOSE message subtype {other}"))),
    }
    channel.write(s, out::close_complete)
}
