//! Translated from tcop/utility.c of the reference (see NOTICE): the commands that are not queries. Those of the session
//! run here, and the rest in the stage of 031.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::result_type::output_columns;
use teseladb_rel_core::security::SecurityContext;
use teseladb_rel_core::{Attribute, CacheId, Oid, Session, SqlError, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::kept::{CursorRow, Reserve};
use teseladb_rel_nodes::pipeline::{Dest, Params, Pipeline, TopLevel, UtilityResult};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{
    CallStmt, CmdType, ExplainStmt, Node, PlannedStmt, RawStmt, TransactionStmt,
    TransactionStmtKind,
};

use teseladb_rel_txn::xact::block;

use super::{State, checkpoint, tag, wait};
use crate::{limits, notify, portal, prepare};

/// The stage of 031, for the commands that are not of the session.
#[derive(Clone, Copy, Default)]
pub struct Rest(pub Option<Utility>);

/// The type of [`Pipeline::utility`].
pub type Utility =
    fn(&mut Session, &PlannedStmt, &str, Params, &mut dyn Dest) -> SqlResult<UtilityResult>;

/// Whether a statement has to be analyzed, and so reads the catalogs at a snapshot.
pub(crate) fn is_analyzed(raw: &RawStmt) -> bool {
    matches!(
        raw.stmt,
        Some(
            Node::InsertStmt(_)
                | Node::DeleteStmt(_)
                | Node::UpdateStmt(_)
                | Node::MergeStmt(_)
                | Node::SelectStmt(_)
                | Node::ReturnStmt(_)
                | Node::PLAssignStmt(_)
                | Node::DeclareCursorStmt(_)
                | Node::ExplainStmt(_)
                | Node::CreateTableAsStmt(_)
                | Node::CallStmt(_)
        )
    )
}

/// Whether a command reads data and needs a snapshot.
pub(crate) fn needs_snapshot(command: &Node) -> bool {
    !matches!(
        command,
        Node::TransactionStmt(_)
            | Node::LockStmt(_)
            | Node::VariableSetStmt(_)
            | Node::VariableShowStmt(_)
            | Node::ConstraintsSetStmt(_)
            | Node::FetchStmt(_)
            | Node::ListenStmt(_)
            | Node::NotifyStmt(_)
            | Node::UnlistenStmt(_)
            | Node::CheckPointStmt(_)
            | Node::WaitStmt(_)
    )
}

/// Whether a command gives rows.
pub(crate) fn gives_rows(s: &mut Session, command: &Node) -> bool {
    match command {
        Node::CallStmt(n) => {
            n.funcexpr.as_ref().is_some_and(|f| f.funcresulttype == pg_type::RECORDOID)
        }
        Node::FetchStmt(n) if n.ismove => false,
        Node::FetchStmt(n) => portal::get(s, n.portalname.as_deref().unwrap_or_default())
            .is_some_and(|p| p.desc().is_some()),
        Node::ExecuteStmt(n) => prepare::find(s, n.name.as_deref().unwrap_or_default())
            .is_some_and(|p| p.source.desc().is_some()),
        Node::ExplainStmt(_) | Node::VariableShowStmt(_) | Node::WaitStmt(_) => true,
        _ => false,
    }
}

fn one_column(name: &str, type_oid: Oid, collation: Oid) -> Option<Rc<TupleDesc>> {
    Some(Rc::new(TupleDesc::new(vec![Attribute::new(name, type_oid, -1, collation)])))
}

/// The default collation, which texts have.
const DEFAULT_COLLATION: Oid = Oid(100);

/// A column of texts.
pub(crate) fn text_column(name: &str) -> Option<Rc<TupleDesc>> {
    one_column(name, pg_type::TEXTOID, DEFAULT_COLLATION)
}

fn explain_desc(command: &ExplainStmt) -> Option<Rc<TupleDesc>> {
    // An option that is wrong fails when the command runs.
    let format = command.options.iter().rev().find_map(|o| match o {
        Node::DefElem(o) if o.defname.as_deref() == Some("format") => o.arg.as_ref()?.as_string(),
        _ => None,
    });
    let type_oid = match format {
        Some("xml") => pg_type::XMLOID,
        Some("json") => pg_type::JSONOID,
        _ => return text_column("QUERY PLAN"),
    };
    one_column("QUERY PLAN", type_oid, Oid::INVALID)
}

/// The columns of the row a `CALL` gives, with the types of its arguments (`CallStmtResultDesc`).
fn call_desc(s: &mut Session, call: &CallStmt) -> SqlResult<Option<Rc<TupleDesc>>> {
    let Some(function) = &call.funcexpr else { return Ok(None) };
    let row = s.need(CacheId::Procoid, &[function.funcid.into()])?;
    let Some(mut desc) = output_columns(s, &row)? else { return Ok(None) };
    let mut columns = Vec::with_capacity(desc.len());
    for (column, given) in desc.attributes.iter().zip(&call.outargs) {
        let oid = expr_type(s, given)?;
        columns.push(Attribute::new(&column.name, oid, -1, s.type_info(oid)?.collation));
    }
    desc.attributes = columns;
    Ok(Some(Rc::new(desc)))
}

/// The columns of the rows a command gives.
pub(crate) fn rows_desc(s: &mut Session, command: &Node) -> SqlResult<Option<Rc<TupleDesc>>> {
    Ok(match command {
        Node::CallStmt(n) => call_desc(s, n)?,
        Node::FetchStmt(n) if !n.ismove => {
            portal::get(s, n.portalname.as_deref().unwrap_or_default()).and_then(|p| p.desc())
        }
        Node::ExecuteStmt(n) => {
            prepare::find(s, n.name.as_deref().unwrap_or_default()).and_then(|p| p.source.desc())
        }
        Node::ExplainStmt(n) => explain_desc(n),
        Node::VariableShowStmt(n) => crate::guc::show_desc(s, n.name.as_deref())?,
        Node::WaitStmt(_) => text_column("status"),
        _ => None,
    })
}

/// Fails for a command that writes in a transaction that only reads.
fn check_read_only(s: &mut Session, command: &Node) -> SqlResult<()> {
    let allowed = match command {
        Node::AlterSystemStmt(_)
        | Node::CallStmt(_)
        | Node::DoStmt(_)
        | Node::CheckPointStmt(_)
        | Node::ClosePortalStmt(_)
        | Node::ConstraintsSetStmt(_)
        | Node::DeallocateStmt(_)
        | Node::DeclareCursorStmt(_)
        | Node::DiscardStmt(_)
        | Node::ExecuteStmt(_)
        | Node::FetchStmt(_)
        | Node::LoadStmt(_)
        | Node::PrepareStmt(_)
        | Node::UnlistenStmt(_)
        | Node::VariableSetStmt(_)
        | Node::WaitStmt(_)
        | Node::ReindexStmt(_)
        | Node::VacuumStmt(_)
        | Node::RepackStmt(_)
        // The tables it writes are checked when it starts.
        | Node::CopyStmt(_)
        | Node::ExplainStmt(_)
        | Node::VariableShowStmt(_)
        | Node::ListenStmt(_)
        | Node::NotifyStmt(_)
        | Node::LockStmt(_)
        | Node::TransactionStmt(_) => true,
        _ => false,
    };
    if allowed || !s.txn().read_only(s) {
        return Ok(());
    }
    Err(read_only(tag::of(command)))
}

/// The error of a command that writes in a transaction that only reads.
pub(crate) fn read_only(command: &str) -> SqlError {
    let message = format!("cannot execute {command} in a read-only transaction");
    SqlError::new(states::READ_ONLY_SQL_TRANSACTION, message)
}

/// Whether what a command did has to be committed at once, as it cannot be undone.
fn commits_at_once(command: &Node) -> bool {
    match command {
        Node::CreatedbStmt(_)
        | Node::DropdbStmt(_)
        | Node::CreateTableSpaceStmt(_)
        | Node::DropTableSpaceStmt(_)
        | Node::AlterSystemStmt(_)
        | Node::CreateSubscriptionStmt(_)
        | Node::DropSubscriptionStmt(_) => true,
        Node::VacuumStmt(n) => n.is_vacuumcmd,
        Node::IndexStmt(n) => n.concurrent,
        Node::DropStmt(n) => n.concurrent,
        Node::TransactionStmt(n) => matches!(
            n.kind,
            TransactionStmtKind::TransStmtCommitPrepared
                | TransactionStmtKind::TransStmtRollbackPrepared
        ),
        _ => false,
    }
}

/// Fails for what outlives what runs with that forbidden.
fn check_restricted(s: &mut Session, command: &str) -> SqlResult<()> {
    if !s.slot::<SecurityContext>().restricted {
        return Ok(());
    }
    let message = format!("cannot execute {command} within security-restricted operation");
    Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message))
}

/// Runs a command: this is the stage [`Pipeline::utility`] of a session.
pub fn process(
    s: &mut Session,
    plan: &PlannedStmt,
    text: &str,
    params: Params,
    dest: &mut dyn Dest,
) -> SqlResult<UtilityResult> {
    let top = std::mem::take(&mut s.slot::<TopLevel>().0);
    s.check_stack()?;
    if plan.command_type != CmdType::CmdUtility {
        return Err(SqlError::internal("a query came to the commands"));
    }
    let Some(command) = &plan.utility_stmt else {
        return Err(SqlError::internal("a command came without its statement"));
    };
    check_read_only(s, command)?;
    if limits::makes_index(command) {
        limits::has_room(s)?;
    }
    let mut done = tag::of(command).to_owned();
    match command {
        Node::TransactionStmt(n) => {
            if !transaction(s, n, top)? {
                done = "ROLLBACK".to_owned();
            }
        }
        Node::DeclareCursorStmt(n) => portal::open(s, n, text, params, top)?,
        Node::ClosePortalStmt(n) => {
            check_restricted(s, "CLOSE")?;
            portal::close(s, n.portalname.as_ref())?;
        }
        Node::NotifyStmt(n) => {
            let payload = n.payload.as_deref().unwrap_or_default();
            notify::notify(s, n.conditionname.as_deref().unwrap_or_default(), payload)?;
        }
        Node::ListenStmt(n) => {
            check_restricted(s, "LISTEN")?;
            notify::listen(s, n.conditionname.as_deref().unwrap_or_default());
        }
        Node::UnlistenStmt(n) => {
            check_restricted(s, "UNLISTEN")?;
            notify::unlisten(s, n.conditionname.as_deref());
        }
        Node::FetchStmt(n) => done = portal::fetch(s, n, dest)?.text(),
        Node::PrepareStmt(n) => {
            check_restricted(s, "PREPARE")?;
            prepare::prepare(s, n, text, (plan.stmt_location, plan.stmt_len))?;
        }
        Node::ExecuteStmt(n) => done = prepare::execute(s, n, text, dest)?.text(),
        Node::DeallocateStmt(n) => {
            check_restricted(s, "DEALLOCATE")?;
            prepare::deallocate(s, n)?;
        }
        Node::VariableSetStmt(n) => crate::guc::set_statement(s, n, top)?,
        Node::WaitStmt(n) => wait::wait(s, n, text, top, dest)?,
        Node::VariableShowStmt(n) => crate::guc::show(s, n.name.as_deref(), dest)?,
        Node::AlterSystemStmt(n) => {
            block::prevent_in_transaction_block(s, top, "ALTER SYSTEM")?;
            crate::guc::alter(s, n)?;
        }
        Node::CopyStmt(n) => {
            let of = (plan.stmt_location, plan.stmt_len);
            done = format!("COPY {}", crate::copy::run(s, n, text, of)?);
        }
        Node::DiscardStmt(n) => {
            check_restricted(s, "DISCARD")?;
            crate::views::discard(s, n, top)?;
        }
        Node::CheckPointStmt(n) => checkpoint::run(s, n, text)?,
        Node::LoadStmt(n) => crate::guc::load(s, n.filename.as_deref().unwrap_or_default())?,
        _ => {
            let Some(rest) = s.slot::<Rest>().0 else {
                return Err(SqlError::internal("the commands of the definitions are not set"));
            };
            s.slot::<TopLevel>().0 = top;
            done = rest(s, plan, text, params, dest)?.tag;
            s.slot::<TopLevel>().0 = false;
        }
    }
    if top && commits_at_once(command) {
        s.slot::<State>().commit_at_once = true;
    }
    if !matches!(command, Node::TransactionStmt(_)) {
        s.txn().command_counter_increment(s)?;
    }
    Ok(UtilityResult { tag: done })
}

/// The statements over the transaction. `false` for a `COMMIT` that undoes.
fn transaction(s: &mut Session, command: &TransactionStmt, top: bool) -> SqlResult<bool> {
    let gid = command.gid.as_deref().unwrap_or_default();
    let name = command.savepoint_name.as_deref().unwrap_or_default();
    match command.kind {
        TransactionStmtKind::TransStmtBegin | TransactionStmtKind::TransStmtStart => {
            block::begin_transaction_block(s)?;
            crate::guc::set_transaction_modes(s, &command.options)?;
        }
        TransactionStmtKind::TransStmtCommit => {
            return block::end_transaction_block(s, command.chain);
        }
        TransactionStmtKind::TransStmtRollback => {
            block::user_abort_transaction_block(s, command.chain)?
        }
        TransactionStmtKind::TransStmtPrepare => return block::prepare_transaction_block(s, gid),
        TransactionStmtKind::TransStmtCommitPrepared => {
            block::prevent_in_transaction_block(s, top, "COMMIT PREPARED")?;
            s.txn().finish_prepared(s, gid, true)?;
        }
        TransactionStmtKind::TransStmtRollbackPrepared => {
            block::prevent_in_transaction_block(s, top, "ROLLBACK PREPARED")?;
            s.txn().finish_prepared(s, gid, false)?;
        }
        TransactionStmtKind::TransStmtSavepoint => {
            block::require_transaction_block(s, top, "SAVEPOINT")?;
            block::define_savepoint(s, name)?;
        }
        TransactionStmtKind::TransStmtRelease => {
            block::require_transaction_block(s, top, "RELEASE SAVEPOINT")?;
            block::release_savepoint(s, name)?;
        }
        TransactionStmtKind::TransStmtRollbackTo => {
            block::require_transaction_block(s, top, "ROLLBACK TO SAVEPOINT")?;
            block::rollback_to_savepoint(s, name)?;
        }
    }
    Ok(true)
}

/// Puts the commands of the session before those of 031 in the stages of a session.
pub fn install(s: &mut Session, stages: Pipeline) {
    s.slot::<Rest>().0 = Some(stages.utility);
    let stages = super::trees::saying(s, stages);
    *s.slot::<Pipeline>() = Pipeline { utility: process, ..stages };
    *s.slot() = crate::portal::portals();
    *s.slot() = CursorRow(crate::portal::current_row);
    *s.slot() = Reserve(crate::portal::reserve);
}
