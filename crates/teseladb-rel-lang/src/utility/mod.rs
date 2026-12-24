//! The commands this crate runs, for the dispatch of the session: the ones it does not know are of other crates.

#[cfg(test)]
mod tests;

use teseladb_rel_catalog::acl::rolespec_oid;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_nodes::hooks::CommandTag;
use teseladb_rel_nodes::pipeline::{Dest, Params, UtilityResult};
use teseladb_rel_nodes::{Node, ObjectType, PlannedStmt};

use crate::language::at_level;
use crate::trigger_ddl::{self, Firing};
use crate::{call, do_block, event_trigger, function_ddl, matview, policy};

/// What a command runs with.
pub struct Command<'a> {
    /// Its plan, which has the statement.
    pub plan: &'a PlannedStmt,
    /// The text it is in.
    pub text: &'a str,
    /// The values of its parameters.
    pub params: &'a Params,
    /// Whether it cannot end the transaction: it is in a transaction block, or a function that cannot runs it.
    pub atomic: bool,
}

/// Runs a command. `None` when it is of another crate. Only what `CALL` and `DO` run can end the transaction: the statements
/// and the functions of the others are part of the command, and each statement sees what the one before did.
pub fn process(
    s: &mut Session,
    command: &Command<'_>,
    dest: &mut dyn Dest,
) -> SqlResult<Option<UtilityResult>> {
    match command.plan.utility_stmt {
        Some(Node::DoStmt(_) | Node::CallStmt(_)) => run(s, command, dest),
        _ => at_level(s, true, |s| run(s, command, dest)),
    }
}

fn run(
    s: &mut Session,
    command: &Command<'_>,
    dest: &mut dyn Dest,
) -> SqlResult<Option<UtilityResult>> {
    let mut rows = None;
    let Command { text, params, atomic, .. } = *command;
    let node = command.plan.utility_stmt.as_ref();
    // The event triggers hear of these.
    let told = |s: &mut Session, object: ObjectAddress| match node {
        Some(node) => event_trigger::collect(s, object, ObjectAddress::default(), node),
        None => Ok(()),
    };
    match node {
        Some(Node::CreateTableAsStmt(n)) => {
            let made = matview::create_table_as(s, n, params, text)?;
            rows = made.rows;
            told(s, made.address)?;
        }
        Some(Node::RefreshMatViewStmt(n)) => {
            let view = event_trigger::inhibited(s, |s| matview::refresh(s, n))?;
            told(s, view)?;
        }
        Some(Node::DoStmt(n)) => do_block::execute(s, n, text, atomic)?,
        Some(Node::CallStmt(n)) => call::execute(s, n, params, atomic, dest)?,
        Some(Node::CreateFunctionStmt(n)) => {
            let function = function_ddl::create(s, n, text)?;
            told(s, function)?;
        }
        Some(Node::AlterFunctionStmt(n)) => {
            let function = function_ddl::alter(s, n, text)?;
            told(s, function)?;
        }
        Some(Node::CreateCastStmt(n)) => {
            let made = function_ddl::create_cast(s, n)?;
            told(s, made)?;
        }
        Some(Node::CreateTransformStmt(n)) => {
            let made = function_ddl::create_transform(s, n)?;
            told(s, made)?;
        }
        Some(Node::CreatePLangStmt(n)) => {
            let language = function_ddl::create_language(s, n)?;
            told(s, language)?;
        }
        Some(Node::CreateTrigStmt(n)) => {
            let trigger = trigger_ddl::create(s, n, text, &Firing::default())?;
            told(s, trigger)?;
        }
        Some(Node::RenameStmt(n)) if n.rename_type == ObjectType::ObjectTrigger => {
            let trigger = trigger_ddl::rename(s, n)?;
            told(s, trigger)?;
        }
        Some(Node::CreatePolicyStmt(n)) => {
            let policy = policy::create(s, n)?;
            told(s, policy)?;
        }
        Some(Node::AlterPolicyStmt(n)) => {
            let policy = policy::alter(s, n)?;
            told(s, policy)?;
        }
        Some(Node::RenameStmt(n)) if n.rename_type == ObjectType::ObjectPolicy => {
            let policy = policy::rename(s, n)?;
            told(s, policy)?;
        }
        Some(Node::CreateEventTrigStmt(n)) => {
            event_trigger::create(s, n)?;
        }
        Some(Node::AlterEventTrigStmt(n)) => {
            event_trigger::alter(s, n)?;
        }
        Some(Node::AlterOwnerStmt(n)) if n.object_type == ObjectType::ObjectEventTrigger => {
            let malformed = || SqlError::internal("a change of owner is malformed");
            let owner = n.newowner.as_deref().ok_or_else(malformed)?;
            let owner = rolespec_oid(s, owner, false)?;
            let name = n.object.as_ref().and_then(Node::as_string).ok_or_else(malformed)?;
            event_trigger::owner_by_name(s, name, owner)?;
        }
        _ => return Ok(None),
    }
    let tag = match rows {
        Some(rows) => format!("SELECT {rows}"),
        None => node.map_or("", s.slot::<CommandTag>().0).to_owned(),
    };
    Ok(Some(UtilityResult { tag }))
}
