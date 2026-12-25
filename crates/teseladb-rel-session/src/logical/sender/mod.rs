//! Translated from replication/walsender.c of the reference (see NOTICE): the commands of a connection of replication, which
//! gives the changes of a slot as they are committed. There is no copy of the log of a server, so what a server that follows
//! another asks for is refused.

pub(crate) mod command;
pub(crate) mod status;
mod stream;

use teseladb_rel_catalog::forms::{Form, PgDatabase};
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::services::{Isolation, TxnModes};
use teseladb_rel_core::{
    Attribute, CacheId, Datum, Oid, Row, Session, SqlError, SqlResult, TupleDesc, states,
};
use teseladb_rel_nodes::pipeline::Dest;
use teseladb_rel_txn::snapshot;
use teseladb_rel_txn::xact::block;
use teseladb_sqlwire::rel::{out, tag};

use super::slots::{self, Persistence, Slot};
use super::{mark, node, shown};
use crate::dispatch::Flow;
use crate::dispatch::simple_rows::Simple;
use crate::node::{Kind, activity};
use crate::{channel, dispatch, guc};
use command::{Command, Opt};

/// The only history that a cluster has.
const TIMELINE: i64 = 1;
const IN_LOGICAL: &str = "CREATE_REPLICATION_SLOT ... (SNAPSHOT 'use')";

/// What a connection of replication keeps.
#[derive(Default)]
pub(crate) struct Sender {
    /// Whether the connection is one.
    pub(crate) is_one: bool,
    /// Whether the transaction in course is only there so that others read at its snapshot.
    exports: bool,
}

fn conflicting() -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, "conflicting or redundant options")
}

/// Keeps the value of an option that can be given once.
fn once<T>(place: &mut Option<T>, value: SqlResult<T>, is_right: bool) -> SqlResult<()> {
    if place.is_some() || !is_right {
        return Err(conflicting());
    }
    *place = Some(value?);
    Ok(())
}

fn unknown(name: &str) -> SqlError {
    SqlError::internal(format!("unrecognized option: {name}"))
}

/// What is done with the snapshot from which a slot starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Snapshot {
    Export,
    Nothing,
    Use,
}

fn snapshot_of(name: &str, value: &str) -> SqlResult<Snapshot> {
    Ok(match value {
        "export" => Snapshot::Export,
        "nothing" => Snapshot::Nothing,
        "use" => Snapshot::Use,
        _ => {
            let text = format!(
                "unrecognized value for CREATE_REPLICATION_SLOT option \"{name}\": \"{value}\""
            );
            return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text));
        }
    })
}

/// Forgets the snapshot that was left for others until the next command.
pub(crate) fn clear_exported(s: &mut Session) -> SqlResult<()> {
    if std::mem::take(&mut s.slot::<Sender>().exports) {
        block::abort_current_transaction(s)?;
    }
    Ok(())
}

/// `exec_replication_command`: runs a text if it is a command of replication, or gives nothing.
pub(crate) fn run(s: &mut Session, text: &[u8]) -> SqlResult<Option<Flow>> {
    clear_exported(s)?;
    s.check()?;
    let text = String::from_utf8_lossy(text);
    let Some(command) = command::parse(s, &text)? else {
        if s.database.is_valid() {
            return Ok(None);
        }
        let text = "cannot execute SQL commands in WAL sender for physical replication";
        return Err(SqlError::unsupported(text));
    };
    activity::running(s, &text);
    let level = if s.guc.on("log_replication_commands", false) {
        teseladb_rel_core::Severity::Log
    } else {
        teseladb_rel_core::Severity::Debug(1)
    };
    let received = format!("received replication command: {text}");
    s.notice(SqlError::message(level, states::SUCCESSFUL_COMPLETION, received));
    if block::is_aborted_transaction_block_state(s) {
        return Err(crate::prepare::failed_block());
    }
    s.check()?;
    let tag = command.tag();
    let is_alone = matches!(
        command,
        Command::BaseBackup
            | Command::StartPhysical
            | Command::StartLogical { .. }
            | Command::TimelineHistory(_)
            | Command::UploadManifest
    );
    if is_alone {
        block::prevent_in_transaction_block(s, true, tag)?;
    }
    if execute(s, command)? == Flow::End {
        return Ok(Some(Flow::End));
    }
    channel::of(s)?.write(s, |out| out::command_complete(out, tag))?;
    Ok(Some(Flow::Next))
}

fn execute(s: &mut Session, command: Command) -> SqlResult<Flow> {
    let refused = |what: &str| Err(SqlError::unsupported(format!("{what} is not supported")));
    match command {
        Command::IdentifySystem => dispatch::in_transaction(s, identify)?,
        Command::Show(name) => dispatch::in_transaction(s, |s| {
            let mut dest = Simple::new(s)?;
            guc::show(s, Some(&name), &mut dest)
        })?,
        Command::ReadSlot(name) => dispatch::in_transaction(s, |s| read_slot(s, &name))?,
        Command::CreateSlot { name, temporary, plugin, options } => {
            create(s, &name, temporary, plugin, &options)?;
        }
        Command::DropSlot { name, wait } => slots::drop_slot(s, &name, wait)?,
        Command::AlterSlot { name, options } => alter(s, &name, &options)?,
        Command::StartLogical { slot, from, options } => {
            return stream::run(s, &slot, from, &options);
        }
        Command::StartPhysical => return refused("physical replication"),
        Command::BaseBackup | Command::UploadManifest => return refused("a base backup"),
        Command::TimelineHistory(n) => {
            let text = format!(
                "could not open file \"pg_wal/{n:08X}.history\": No such file or directory"
            );
            return Err(SqlError::new(states::UNDEFINED_FILE, text));
        }
    }
    Ok(Flow::Next)
}

/// Gives the client a row.
fn answer(s: &mut Session, columns: &[(&str, Oid)], row: Vec<Option<Datum>>) -> SqlResult<()> {
    let column = |(name, of): &(&str, Oid)| Attribute::new(*name, *of, -1, Oid::INVALID);
    let desc = std::rc::Rc::new(TupleDesc::new(columns.iter().map(column).collect()));
    let mut dest = Simple::new(s)?;
    dest.start(s, &desc)?;
    dest.row(s, &Row(row)).map(drop)
}

fn identify(s: &mut Session) -> SqlResult<()> {
    let system = node::system_identifier(s)?.to_string();
    let end = shown(node::end_of_log(s)?);
    let database = s.database;
    let row = s.lookup(CacheId::Databaseoid, &[database.into()])?;
    let name = row.map(|row| PgDatabase::of(&row)).transpose()?.map(|d| Datum::text(&d.datname));
    let text = pg_type::TEXTOID;
    let columns =
        [("systemid", text), ("timeline", pg_type::INT8OID), ("xlogpos", text), ("dbname", text)];
    let row = vec![
        Some(Datum::text(&system)),
        Some(Datum::Int8(TIMELINE)),
        Some(Datum::text(&end)),
        name,
    ];
    answer(s, &columns, row)
}

fn read_slot(s: &mut Session, name: &str) -> SqlResult<()> {
    let slot = slots::find(s, name)?;
    if slot.as_ref().is_some_and(Slot::is_logical) {
        let text = "cannot use READ_REPLICATION_SLOT with a logical replication slot";
        return Err(SqlError::unsupported(text));
    }
    let restart = slot.as_ref().map(|slot| slot.restart).filter(|at| *at != 0);
    let columns = [
        ("slot_type", pg_type::TEXTOID),
        ("restart_lsn", pg_type::TEXTOID),
        ("restart_tli", pg_type::INT8OID),
    ];
    let row = vec![
        slot.map(|_| Datum::text("physical")),
        restart.map(|at| Datum::text(shown(at))),
        restart.map(|_| Datum::Int8(TIMELINE)),
    ];
    answer(s, &columns, row)
}

fn create(
    s: &mut Session,
    name: &str,
    temporary: bool,
    plugin: Option<String>,
    options: &[Opt],
) -> SqlResult<()> {
    let is_logical = plugin.is_some();
    let (mut action, mut reserve, mut two_phase, mut failover) = (None, None, None, None);
    for (option, arg) in options {
        match option.as_str() {
            "snapshot" => {
                let value = arg.text(option).and_then(|value| snapshot_of(option, &value));
                once(&mut action, value, is_logical)?;
            }
            "reserve_wal" => once(&mut reserve, arg.bool(option), !is_logical)?,
            "two_phase" => once(&mut two_phase, arg.bool(option), is_logical)?,
            "failover" => once(&mut failover, arg.bool(option), is_logical)?,
            _ => return Err(unknown(option)),
        }
    }
    let persistence = if temporary { Persistence::Temporary } else { Persistence::Persistent };
    let mut slot = Slot { name: name.to_owned(), persistence, ..Slot::default() };
    let mut exported = None;
    if let Some(plugin) = &plugin {
        slots::check_decoding(s)?;
        slot.plugin.clone_from(plugin);
        slot.database = s.database;
        slot.two_phase = two_phase.unwrap_or(false);
        slot.failover = failover.unwrap_or(false);
        slot.persistence = slots::unfinished(temporary);
        slots::create(s, &slot)?;
        let action = action.unwrap_or(Snapshot::Export);
        check_action(s, action)?;
        (slot.restart, slot.confirmed) = slots::begin(s, &slot, 0)?;
        exported = start_reading(s, action, slot.confirmed)?;
        slots::finish(s, name, (slot.restart, slot.confirmed))?;
    } else {
        if reserve == Some(true) {
            slot.restart = node::end_of_log(s)?;
        }
        slots::create(s, &slot)?;
    }
    slots::release(s, name)?;
    let text = pg_type::TEXTOID;
    let columns = [
        ("slot_name", text),
        ("consistent_point", text),
        ("snapshot_name", text),
        ("output_plugin", text),
    ];
    let row = vec![
        Some(Datum::text(name)),
        Some(Datum::text(shown(slot.confirmed))),
        exported.map(Datum::text),
        plugin.map(Datum::text),
    ];
    if s.slot::<Sender>().exports {
        // The transaction that keeps the snapshot goes on.
        return answer(s, &columns, row);
    }
    dispatch::in_transaction(s, |s| answer(s, &columns, row))
}

/// Whether what is asked for of the snapshot can be done here.
fn check_action(s: &mut Session, action: Snapshot) -> SqlResult<()> {
    let refused = |what: &str| Err(SqlError::internal(format!("{IN_LOGICAL} must {what}")));
    match action {
        Snapshot::Nothing => return Ok(()),
        Snapshot::Export if !block::is_transaction_block(s) => return Ok(()),
        Snapshot::Export => {
            let text = "CREATE_REPLICATION_SLOT ... (SNAPSHOT 'export') must not be called inside a transaction";
            return Err(SqlError::internal(text));
        }
        Snapshot::Use => {}
    }
    if !block::is_transaction_block(s) {
        return refused("be called inside a transaction");
    }
    let txn = s.txn();
    if txn.isolation(s) != Isolation::RepeatableRead {
        return refused("be called in REPEATABLE READ isolation mode transaction");
    }
    if !txn.read_only(s) {
        return refused("be called in a read-only transaction");
    }
    if snapshot::is_taken(s)? {
        return refused("be called before any query");
    }
    if block::is_sub_transaction(s) {
        return refused("not be called in a subtransaction");
    }
    Ok(())
}

/// Reads the tables as they were where the slot starts: whoever does has all that the slot will not give.
fn start_reading(s: &mut Session, action: Snapshot, from: super::Lsn) -> SqlResult<Option<String>> {
    let at = mark(from.saturating_sub(1));
    match action {
        Snapshot::Nothing => Ok(None),
        Snapshot::Use => snapshot::read_at(s, at).map(|()| None),
        Snapshot::Export => {
            if block::is_transaction_or_transaction_block(s) {
                return Err(SqlError::internal(
                    "cannot export a snapshot from within a transaction",
                ));
            }
            block::start_transaction_command(s)?;
            s.slot::<Sender>().exports = true;
            let (isolation, read_only) = (Some(Isolation::RepeatableRead), Some(true));
            let txn = s.txn();
            txn.set_modes(s, TxnModes { isolation, read_only, deferrable: None })?;
            snapshot::read_at(s, at)?;
            let taken = txn.statement_snapshot(s)?;
            txn.push_snapshot(s, taken);
            let name = snapshot::leave(s);
            txn.pop_snapshot(s);
            name.map(Some)
        }
    }
}

fn alter(s: &mut Session, name: &str, options: &[Opt]) -> SqlResult<()> {
    let (mut failover, mut two_phase) = (None, None);
    for (option, arg) in options {
        match option.as_str() {
            "failover" => once(&mut failover, arg.bool(option), true)?,
            "two_phase" => once(&mut two_phase, arg.bool(option), true)?,
            _ => return Err(unknown(option)),
        }
    }
    slots::alter(s, name, failover, two_phase)
}

/// Fails for a message that a connection of replication cannot send: `forbidden_in_wal_sender`.
pub(crate) fn check_message(s: &mut Session, message: u8) -> SqlResult<()> {
    let what = match message {
        tag::PARSE | tag::BIND | tag::EXECUTE | tag::DESCRIBE | tag::CLOSE => {
            "extended query protocol"
        }
        tag::FUNCTION_CALL => "fastpath function calls",
        _ => return Ok(()),
    };
    if !s.slot::<Sender>().is_one {
        return Ok(());
    }
    let text = format!("{what} not supported in a replication connection");
    Err(SqlError::new(states::PROTOCOL_VIOLATION, text))
}

/// The connection is one of replication.
pub(crate) fn become_one(s: &mut Session) {
    s.slot::<Sender>().is_one = true;
    activity::note(s, |a| a.kind = Kind::Sender);
    status::set(s, Some(status::Sending::default()));
}
