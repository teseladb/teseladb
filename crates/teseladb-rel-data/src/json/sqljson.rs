//! What `JSON_EXISTS`, `JSON_QUERY` and `JSON_VALUE` ask of a path. The evaluator of expressions finds these functions by
//! their names. Their arguments are the document, the path, how the items are put in an array (`JsonWrapper`), the name
//! of the column or a null, whether `JsonPathValue` gives a `jsonb` (1) or a text (0), and the name, the modifier and the
//! value of each variable.

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::JsonWrapper;

use super::path::{Outcome, Value, Variable, Vars, run, wrap};
use super::text::arg_type;
use crate::support::{Fail, Read, finish, soft};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("JsonPathExists", |s, call| {
            let answer = exists(s, call);
            finish(call, answer)
        }),
        ("JsonPathQuery", |s, call| {
            let answer = query(s, call);
            finish(call, answer)
        }),
        ("JsonPathValue", |s, call| {
            let answer = value(s, call);
            finish(call, answer)
        }),
    ]);
}

const FIXED: usize = 5;

fn variables(call: &FnCall<'_>) -> SqlResult<Vars> {
    let mut list = Vec::new();
    for (n, group) in call.args.get(FIXED..).unwrap_or_default().chunks(3).enumerate() {
        let [Some(name), _, value] = group else {
            return Err(SqlError::internal("a variable of a path without its name or its value"));
        };
        list.push(Variable {
            name: name.as_bytes()?.to_vec(),
            type_oid: arg_type(call, FIXED + n * 3 + 2),
            value: value.clone(),
        });
    }
    Ok(Vars::List(list))
}

/// Runs the path. An error of the data goes to `ON ERROR` when the caller asked for it.
fn items(s: &mut Session, call: &mut FnCall<'_>, all: bool) -> Read<(Outcome, Vec<Value>)> {
    call.state.set.done = false;
    let throws = call.state.soft_error.is_none();
    let vars = variables(call)?;
    let mut found = Vec::new();
    let sink = all.then_some(&mut found);
    match run(s, call.arg(1)?, &vars, call.arg(0)?, throws, sink, true)? {
        Outcome::Failed => soft(SqlError::new(
            states::SQL_JSON_ITEM_CANNOT_BE_CAST_TO_TARGET_TYPE,
            "the path failed",
        )),
        done => Ok((done, found)),
    }
}

fn exists(s: &mut Session, call: &mut FnCall<'_>) -> Read<Option<Datum>> {
    Ok(Some((items(s, call, false)?.0 == Outcome::Found).into()))
}

/// The start of the messages about a column, or about a function.
fn subject(call: &FnCall<'_>, function: &str) -> Result<String, Fail> {
    Ok(match call.arg_opt(3) {
        Some(name) => format!("JSON path expression for column \"{}\"", name.as_str()?),
        None => format!("JSON path expression in {function}"),
    })
}

fn query(s: &mut Session, call: &mut FnCall<'_>) -> Read<Option<Datum>> {
    let found = items(s, call, true)?.1;
    let Some(first) = found.first() else {
        call.state.set.done = true;
        return Ok(None);
    };
    let wrapper = call.arg_i32(2)?;
    let conditional = wrapper == JsonWrapper::JswConditional as i32;
    if wrapper == JsonWrapper::JswUnconditional as i32 || (conditional && found.len() > 1) {
        return Ok(Some(wrap(s, &found)?));
    }
    if found.len() > 1 {
        let subject = subject(call, "JSON_QUERY")?;
        return soft(
            SqlError::new(
                states::MORE_THAN_ONE_SQL_JSON_ITEM,
                format!("{subject} must return single item when no wrapper is requested"),
            )
            .hint("Use the WITH WRAPPER clause to wrap SQL/JSON items into an array."),
        );
    }
    Ok(Some(first.to_datum(s)?))
}

fn value(s: &mut Session, call: &mut FnCall<'_>) -> Read<Option<Datum>> {
    let found = items(s, call, true)?.1;
    let code = match &found[..] {
        [] => {
            call.state.set.done = true;
            return Ok(None);
        }
        [Value::Null] => return Ok(None),
        [Value::Container(_)] => states::SQL_JSON_SCALAR_REQUIRED,
        [value] => {
            return Ok(Some(match value {
                _ if call.arg_i32(4)? != 0 => value.to_datum(s)?,
                value => value.to_text(s)?.into(),
            }));
        }
        _ => states::MORE_THAN_ONE_SQL_JSON_ITEM,
    };
    let subject = subject(call, "JSON_VALUE")?;
    soft(SqlError::new(code, format!("{subject} must return single scalar item")))
}
