//! The functions of the event triggers of the shell: they say what the ones with the same name of the scripts for the
//! reference say, which are written in its procedural language.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::fmgr::FnState;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::trigger::EventTriggerData;
use teseladb_rel_core::{
    Datum, FnCall, Oid, PgFn, Row, Session, Severity, SqlError, SqlResult, states,
};
use teseladb_rel_nodes::{CreateFunctionStmt, Node};

type Value = SqlResult<Option<Datum>>;

pub const FUNCTIONS: [(&str, PgFn); 4] = [
    ("tell", tell),
    ("tell_commands", tell_commands),
    ("tell_dropped", tell_dropped),
    ("refuse", refuse),
];

/// Whether a command defines one of them.
pub fn is_one(n: &CreateFunctionStmt) -> bool {
    let name = n.funcname.last().and_then(Node::as_string);
    FUNCTIONS.iter().any(|f| Some(f.0) == name)
}

fn say(s: &mut Session, text: String) {
    s.notice(SqlError::message(Severity::Notice, states::SUCCESSFUL_COMPLETION, text));
}

fn event(call: &FnCall<'_>) -> EventTriggerData {
    let context = call.state.context.as_ref().expect("the event");
    context.downcast_ref::<EventTriggerData>().expect("the event").clone()
}

fn tell(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let of = event(call);
    say(s, format!("{} {}", of.event, of.tag));
    Ok(None)
}

fn refuse(_: &mut Session, call: &mut FnCall<'_>) -> Value {
    let message = format!("{} is not allowed", event(call).tag);
    Err(SqlError::new(states::RAISE_EXCEPTION, message))
}

fn rows_of(s: &mut Session, name: &str) -> SqlResult<Vec<Row>> {
    let oid = super::sql::function_named(s, name)?;
    let info = s.function(oid)?;
    let state = &mut FnState::default();
    s.invoke(&mut FnCall { args: &[], collation: Oid::INVALID, info: &info, state })?;
    Ok(state.set.rows.take().expect("the rows"))
}

fn shown(value: &Option<Datum>) -> SqlResult<String> {
    Ok(match value {
        None => "<NULL>".to_owned(),
        Some(Datum::Bool(b)) => if *b { "t" } else { "f" }.to_owned(),
        Some(value) => value.as_str()?.to_owned(),
    })
}

fn tell_commands(s: &mut Session, _: &mut FnCall<'_>) -> Value {
    for row in rows_of(s, "pg_event_trigger_ddl_commands")? {
        let shown: Vec<String> = row.0[3..8].iter().map(shown).collect::<SqlResult<_>>()?;
        say(s, format!("did {}", shown.join("|")));
    }
    Ok(None)
}

fn tell_dropped(s: &mut Session, _: &mut FnCall<'_>) -> Value {
    let layout = ElementLayout::builtin(pg_type::TEXTOID).expect("a layout");
    for row in rows_of(s, "pg_event_trigger_dropped_objects")? {
        let kind = shown(&row.0[6])?;
        if !matches!(&*kind, "table" | "trigger" | "function" | "policy") {
            continue;
        }
        let mut parts: Vec<String> = row.0[3..10].iter().map(shown).collect::<SqlResult<_>>()?;
        for array in &row.0[10..12] {
            let array = Array::from_datum(array.as_ref().expect("the parts"), layout)?;
            let items: Vec<String> = array.values.iter().map(shown).collect::<SqlResult<_>>()?;
            parts.push(format!("{{{}}}", items.join(",")));
        }
        say(s, format!("gone {}", parts.join("|")));
    }
    Ok(None)
}
