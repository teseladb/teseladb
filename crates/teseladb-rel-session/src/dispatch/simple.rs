//! Translated from `exec_simple_query` of the reference (see NOTICE): a text with some statements.

use std::rc::Rc;

use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::pipeline::{ParamTypes, Params, Pipeline};
use teseladb_rel_nodes::{
    CURSOR_OPT_BINARY, CURSOR_OPT_PARALLEL_OK, Node, PlannedStmtOrigin, RawStmt,
};
use teseladb_sqlwire::rel::out;

use teseladb_rel_txn::xact::block;

use super::output::ToClient;
use super::{check_block, ends_block, finish_command, logged, start_command, tag, trees, utility};
use crate::node::activity;
use crate::portal::{self, Completion, Definition, Same};
use crate::{channel, encoding, prepare};

/// Runs the statements of a text. If there are several, they are one transaction unless they say otherwise.
pub(super) fn query(s: &mut Session, text: &[u8]) -> SqlResult<()> {
    let channel = channel::of(s)?;
    activity::running(s, &String::from_utf8_lossy(text));
    start_command(s)?;
    prepare::set_unnamed(s, None);
    let text = encoding::to_server(s, channel.encoding(), text)?;
    let text: Rc<str> = Rc::from(&*text);
    let parse = s.slot::<Pipeline>().parse;
    let statements = parse(s, &text)?;
    trees::raw(s, &statements);
    let was_logged = logged::query(s, &text, &statements);
    let last = statements.len().saturating_sub(1);
    for (i, raw) in statements.iter().enumerate() {
        statement(s, raw, &text, last > 0, i == last)?;
    }
    finish_command(s)?;
    if statements.is_empty() {
        channel.write(s, out::empty_query)?;
    }
    logged::query_ended(s, was_logged, &text, &statements);
    Ok(())
}

fn statement(
    s: &mut Session,
    raw: &RawStmt,
    text: &Rc<str>,
    several: bool,
    last: bool,
) -> SqlResult<()> {
    activity::query_id(s, 0, true);
    check_block(s, ends_block(raw.stmt.as_ref()))?;
    start_command(s)?;
    if several {
        block::begin_implicit_transaction_block(s);
    }
    s.check()?;
    let analyze = |s: &mut Session| {
        prepare::analyze(s, raw, text, ParamTypes { types: Vec::new(), fixed: true })
    };
    let (queries, _) =
        if utility::is_analyzed(raw) { portal::with_snapshot(s, analyze)? } else { analyze(s)? };
    let origin = PlannedStmtOrigin::PlanStmtStandard;
    let statements = prepare::plan(s, queries, CURSOR_OPT_PARALLEL_OK, None, origin)?;
    s.check()?;
    let tag = raw.stmt.as_ref().map_or("", tag::of);
    let (text, params) = (text.clone(), Params::default());
    let definition = Definition { text, tag, statements, params, ..Definition::default() };
    let portal = portal::create(s, "", Same::Replace, definition)?;
    portal::start(s, &portal)?;
    let format = format_of(s, raw);
    portal::set_formats(&portal, &[format])?;
    let mut dest = ToClient::new(s, &portal, true)?;
    let (_, done) = portal::run(s, &portal, portal::ALL, true, &mut dest)?;
    portal::drop_portal(s, &portal)?;
    let channel = channel::of(s)?;
    if last {
        if several {
            block::end_implicit_transaction_block(s);
        }
        // The client is told that a statement ended only when what it did is committed.
        finish_command(s)?;
    } else if matches!(raw.stmt, Some(Node::TransactionStmt(_))) {
        finish_command(s)?;
    } else {
        s.txn().command_counter_increment(s)?;
        channel.unlimit_statement();
    }
    crate::stat::meter::completed(s, tag);
    let text = done.unwrap_or_else(|| Completion::new(tag, 0)).text();
    channel.write(s, |out| out::command_complete(out, &text))
}

/// The rows go as text, but for those of a cursor declared `BINARY`.
fn format_of(s: &mut Session, raw: &RawStmt) -> i16 {
    let Some(Node::FetchStmt(n)) = &raw.stmt else { return 0 };
    let cursor = portal::get(s, n.portalname.as_deref().unwrap_or_default());
    i16::from(!n.ismove && cursor.is_some_and(|c| c.options & CURSOR_OPT_BINARY != 0))
}
