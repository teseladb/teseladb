//! The body of a function: its text, or its statements when it is written without quotes. `interpret_AS_clause`.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_language::{CLANGUAGE_ID, INTERNALLANGUAGE_ID, SQLLANGUAGE_ID};
use teseladb_rel_core::result_type::is_polymorphic;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::hooks::CommandTag;
use teseladb_rel_nodes::{CmdType, Node};
use teseladb_rel_parse::analyze::state::ParseState;
use teseladb_rel_parse::analyze::statement::sub_analyze;

use super::{Parameters, invalid};
use crate::sql_fn::names::ParseInfo;

/// The body, as the row of the function has it.
#[derive(Default)]
pub(super) struct Body {
    /// `prosrc`.
    pub source: String,
    /// `probin`.
    pub library: Option<String>,
    /// `prosqlbody`.
    pub statements: Option<Node>,
}

/// What a command says of it.
pub(super) struct Written<'a> {
    /// The language and its name.
    pub language: (Oid, &'a str),
    /// The name of the function.
    pub function: &'a str,
    /// The items of `AS`.
    pub items: Option<&'a [Node]>,
    /// The body without quotes.
    pub unquoted: Option<&'a Node>,
    /// The text of the command.
    pub text: &'a str,
}

fn item(node: &Node) -> SqlResult<&str> {
    node.as_string().ok_or_else(|| SqlError::internal("an item of AS is not a text"))
}

pub(super) fn interpret(
    s: &mut Session,
    written: &Written<'_>,
    parameters: &Parameters,
) -> SqlResult<Body> {
    let (language, language_name) = written.language;
    let (items, unquoted) = match (written.items, written.unquoted) {
        (None, None) => return Err(invalid("no function body specified")),
        (Some(_), Some(_)) => return Err(invalid("duplicate function body specified")),
        (_, Some(_)) if language != SQLLANGUAGE_ID => {
            return Err(invalid("inline SQL function body only valid for language SQL"));
        }
        (items, unquoted) => (items.unwrap_or_default(), unquoted),
    };
    if let Some(unquoted) = unquoted {
        let statements = Some(analyze(s, written, unquoted, parameters)?);
        return Ok(Body { statements, ..Body::default() });
    }
    let [first, rest @ ..] = items else {
        return Err(SqlError::internal("AS has no items"));
    };
    let first = item(first)?;
    let own_name = || written.function.to_owned();
    if language == CLANGUAGE_ID {
        // Without the name of the symbol, or with a dash, it is that of the function.
        let symbol = rest.first().map(item).transpose()?.filter(|n| *n != "-");
        let source = symbol.map_or_else(own_name, str::to_owned);
        return Ok(Body { source, library: Some(first.to_owned()), statements: None });
    }
    if !rest.is_empty() {
        let message = format!("only one AS item needed for language \"{language_name}\"");
        return Err(invalid(message));
    }
    let own = language == INTERNALLANGUAGE_ID && first.is_empty();
    let source = if own { own_name() } else { first.to_owned() };
    Ok(Body { source, ..Body::default() })
}

/// The statements of a body without quotes with their names resolved, in the shape of their tree.
fn analyze(
    s: &mut Session,
    written: &Written<'_>,
    body: &Node,
    parameters: &Parameters,
) -> SqlResult<Node> {
    if parameters.input.iter().any(|of| is_polymorphic(*of)) {
        let message = "SQL function with unquoted function body cannot have polymorphic arguments";
        return Err(invalid(message));
    }
    let name = |n: &String| Some(n.clone()).filter(|n| !n.is_empty());
    let info = Rc::new(ParseInfo::of_definition(
        written.function,
        written.text,
        parameters.input.clone(),
        parameters.input_names.iter().map(name).collect(),
    ));
    let one = |s: &mut Session, statement: &Node| -> SqlResult<Node> {
        let hooks = Some(info.clone() as _);
        let mut p = ParseState { text: Some(written.text), hooks, ..ParseState::default() };
        let query = sub_analyze(s, &mut p, statement.clone(), None, false, true)?;
        if query.command_type == CmdType::CmdUtility {
            let of = s.slot::<CommandTag>().0;
            let tag = query.utility_stmt.as_ref().map_or("", of);
            let message = format!("{tag} is not yet supported in unquoted SQL function body");
            return Err(SqlError::unsupported(message));
        }
        Ok(query.into())
    };
    match body {
        Node::List(outer) => {
            let Some(Node::List(statements)) = outer.first() else {
                return Err(SqlError::internal("a body has no list of statements"));
            };
            let list = statements.iter().map(|n| one(s, n)).collect::<SqlResult<_>>()?;
            Ok(Node::List(vec![Node::List(list)]))
        }
        statement => one(s, statement),
    }
}
