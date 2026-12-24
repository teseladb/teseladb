//! Translated from commands/prepare.c of the reference (see NOTICE): the prepared statements of a session, by the protocol
//! or by `PREPARE`.

pub(crate) mod argument;
mod plan;

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::plans::PlanResets;
use teseladb_rel_core::{CacheId, HashMap, Oid, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::pipeline::{Dest, ParamTypes, Params, Pipeline};
use teseladb_rel_nodes::{
    CURSOR_OPT_PARALLEL_OK, CmdType, DeallocateStmt, ExecuteStmt, Node, PlannedStmt, PrepareStmt,
    RawStmt, TypeName,
};

pub use plan::{Plans, Source};
pub(crate) use plan::{failed_block, plan, targets};

use crate::links;
use crate::node::activity;
use crate::portal::{self, Completion, Definition};

/// A prepared statement.
pub struct Prepared {
    /// Its name.
    pub name: String,
    /// What it runs.
    pub source: Rc<Source>,
    /// Whether `PREPARE` made it.
    pub from_sql: bool,
    /// When.
    pub time: i64,
}

#[derive(Default)]
struct Statements {
    named: HashMap<String, Rc<Prepared>>,
    /// The one the protocol makes without a name.
    unnamed: Option<Rc<Source>>,
}

/// The unnamed statement, which another or a simple query replaces.
pub fn unnamed(s: &mut Session) -> Option<Rc<Source>> {
    s.slot::<Statements>().unnamed.clone()
}

/// Sets the unnamed statement, or forgets it.
pub fn set_unnamed(s: &mut Session, source: Option<Rc<Source>>) {
    s.slot::<Statements>().unnamed = source;
}

/// The statement of a name.
pub fn find(s: &mut Session, name: &str) -> Option<Rc<Prepared>> {
    s.slot::<Statements>().named.get(name).cloned()
}

/// The same, when it has to be there.
pub fn need(s: &mut Session, name: &str) -> SqlResult<Rc<Prepared>> {
    find(s, name).ok_or_else(|| {
        let message = format!("prepared statement \"{name}\" does not exist");
        SqlError::new(states::UNDEFINED_PSTATEMENT, message)
    })
}

/// The statements, by name.
pub fn all(s: &mut Session) -> Vec<Rc<Prepared>> {
    let mut all: Vec<_> = s.slot::<Statements>().named.values().cloned().collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

/// Keeps a statement under a name nobody has.
pub fn store(s: &mut Session, name: &str, source: Rc<Source>, from_sql: bool) -> SqlResult<()> {
    if find(s, name).is_some() {
        let message = format!("prepared statement \"{name}\" already exists");
        return Err(SqlError::new(states::DUPLICATE_PSTATEMENT, message));
    }
    let time = s.env().statement_start();
    let prepared = Prepared { name: name.to_owned(), source, from_sql, time };
    s.slot::<Statements>().named.insert(name.to_owned(), Rc::new(prepared));
    Ok(())
}

/// Forgets a statement. The portals that run it go on.
pub fn forget(s: &mut Session, name: &str) {
    s.slot::<Statements>().named.remove(name);
}

/// Forgets every named statement.
pub fn forget_all(s: &mut Session) {
    s.slot::<Statements>().named.clear();
}

/// Makes the plans of every statement again at their next use.
pub fn reset_plans(s: &mut Session) {
    s.slot::<PlanResets>().0 += 1;
}

/// The type of a name and its modifier.
pub(crate) fn type_named(s: &mut Session, name: &TypeName, text: &str) -> SqlResult<(Oid, i32)> {
    let stages = *s.slot::<Pipeline>();
    let refused = |what: &str| {
        let message = format!("type \"{}\" {what}", (stages.type_text)(name));
        Err(SqlError::new(states::UNDEFINED_OBJECT, message).at(text, name.location))
    };
    let Some((oid, modifier)) = (stages.find_type)(s, name)? else {
        return refused("does not exist");
    };
    if !s.need(CacheId::Typeoid, &[oid.into()])?.bool(pg_type::TYPISDEFINED)? {
        return refused("is only a shell");
    }
    Ok((oid, modifier))
}

/// `PREPARE`.
pub fn prepare(
    s: &mut Session,
    command: &PrepareStmt,
    text: &str,
    (stmt_location, stmt_len): (i32, i32),
) -> SqlResult<()> {
    let Some(name) = command.name.as_deref().filter(|n| !n.is_empty()) else {
        return Err(SqlError::new(
            states::INVALID_PSTATEMENT_DEFINITION,
            "invalid statement name: must not be empty",
        ));
    };
    let mut types = Vec::with_capacity(command.argtypes.len());
    for node in &command.argtypes {
        let Node::TypeName(name) = node else {
            return Err(SqlError::internal("PREPARE has a parameter without a type"));
        };
        types.push(type_named(s, name, text)?.0);
    }
    let raw = RawStmt { stmt: command.query.clone(), stmt_location, stmt_len };
    let source = Source::new(
        s,
        Some(raw),
        text,
        ParamTypes { types, fixed: false },
        CURSOR_OPT_PARALLEL_OK,
    )?;
    store(s, name, Rc::new(source), true)
}

/// The values of the arguments of `EXECUTE`.
pub fn arguments(
    s: &mut Session,
    prepared: &Prepared,
    given: &[Node],
    text: &str,
) -> SqlResult<Params> {
    let types = &prepared.source.param_types;
    if given.len() != types.len() {
        let message =
            format!("wrong number of parameters for prepared statement \"{}\"", prepared.name);
        let detail = format!("Expected {} parameters but got {}.", types.len(), given.len());
        return Err(SqlError::new(states::SYNTAX_ERROR, message).detail(detail));
    }
    let argument = links::of(s).argument;
    let mut nodes = Vec::with_capacity(given.len());
    for (i, (node, to)) in given.iter().zip(types).enumerate() {
        nodes.push((*to, argument(s, i + 1, node, *to, text)?));
    }
    let evaluate = s.slot::<Pipeline>().evaluate;
    let none = Row::default();
    nodes.iter().map(|(to, node)| Ok((*to, evaluate(s, node, &none)?))).collect()
}

/// The plans `EXECUTE` would run, and the values of its parameters (the part of `ExplainExecuteQuery` that finds them).
pub fn plans(
    s: &mut Session,
    command: &ExecuteStmt,
    text: &str,
) -> SqlResult<(Rc<Prepared>, Plans, Params)> {
    let prepared = need(s, command.name.as_deref().unwrap_or_default())?;
    let source = &prepared.source;
    // The arguments of one without parameters are not even looked at.
    let params = if source.param_types.is_empty() {
        Params::default()
    } else {
        arguments(s, &prepared, &command.params, text)?
    };
    let plans = source.plans(s, &params)?;
    Ok((prepared, plans, params))
}

/// The plan of `CREATE TABLE AS EXECUTE`, which has to be one `SELECT`, and the values of its parameters. Those of the
/// command itself cannot be named in it.
pub fn selected(
    s: &mut Session,
    command: &ExecuteStmt,
    _: &Params,
    text: &str,
) -> SqlResult<(Rc<PlannedStmt>, Params)> {
    let (_, plans, params) = plans(s, command, text)?;
    match &plans[..] {
        [plan] if plan.command_type == CmdType::CmdSelect => Ok((plan.clone(), params)),
        _ => {
            let message = "prepared statement is not a SELECT";
            Err(SqlError::new(states::WRONG_OBJECT_TYPE, message))
        }
    }
}

/// `EXECUTE`.
pub fn execute(
    s: &mut Session,
    command: &ExecuteStmt,
    text: &str,
    dest: &mut dyn Dest,
) -> SqlResult<Completion> {
    let (prepared, statements, params) = plans(s, command, text)?;
    let source = &prepared.source;
    let definition = Definition {
        text: source.text.clone(),
        tag: source.tag,
        statements,
        params,
        ..Definition::default()
    };
    let portal = portal::create_unnamed(s, definition)?;
    portal::start(s, &portal)?;
    let (_, done) = portal::run(s, &portal, portal::ALL, false, dest)?;
    portal::drop_portal(s, &portal)?;
    Ok(done.unwrap_or_else(|| Completion::new(source.tag, 0)))
}

/// `DEALLOCATE`.
pub fn deallocate(s: &mut Session, command: &DeallocateStmt) -> SqlResult<()> {
    let Some(name) = &command.name else {
        forget_all(s);
        return Ok(());
    };
    need(s, name)?;
    forget(s, name);
    Ok(())
}

/// The statement of a text with its queries, whose parameters may have no type yet.
pub(crate) fn analyze(
    s: &mut Session,
    raw: &RawStmt,
    text: &str,
    mut types: ParamTypes,
) -> SqlResult<(Vec<teseladb_rel_nodes::Query>, Vec<Oid>)> {
    let stages = *s.slot::<Pipeline>();
    let query = (stages.analyze)(s, raw, text, &mut types)?;
    activity::query_id(s, query.query_id, false);
    if !types.fixed
        && let Some(n) = types.types.iter().position(|t| !t.is_valid() || t.0 == UNKNOWN)
    {
        let message = format!("could not determine data type of parameter ${}", n + 1);
        return Err(SqlError::new(states::INDETERMINATE_DATATYPE, message));
    }
    let queries = match query.command_type {
        CmdType::CmdUtility => vec![query],
        _ => (stages.rewrite)(s, query)?,
    };
    Ok((queries, types.types))
}

/// The type of a text that nobody has given one.
const UNKNOWN: u32 = pg_type::UNKNOWNOID.0;
