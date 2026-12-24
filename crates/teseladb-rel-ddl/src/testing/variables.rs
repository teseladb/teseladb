//! The variables a function or a script runs with, as the session sets them.

use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::pipeline::UtilityResult;
use teseladb_rel_nodes::{Node, VariableSetStmt};

/// The names a privilege can be given on. Those with a dot are of extensions.
pub(super) fn known(_: &mut Session, name: &str) -> SqlResult<()> {
    let known = ["work_mem", "sort_mem", "enable_sort"];
    if name.contains('.') || known.contains(&name.to_lowercase().as_str()) {
        return Ok(());
    }
    let text = format!("unrecognized configuration parameter \"{name}\"");
    Err(SqlError::new(states::UNDEFINED_OBJECT, text))
}

/// `SET` of a variable to names.
pub(super) fn set(s: &mut Session, stmt: &VariableSetStmt) -> SqlResult<UtilityResult> {
    let value = |node: &Node| match node {
        Node::A_Const(value) => value.val.as_string().map(str::to_owned),
        _ => None,
    };
    let values: Option<Vec<_>> = stmt.args.iter().map(value).collect();
    s.guc.set(stmt.name.as_deref().expect("a name"), &values.expect("names").join(", "));
    Ok(UtilityResult::default())
}
