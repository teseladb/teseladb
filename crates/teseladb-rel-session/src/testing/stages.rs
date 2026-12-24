//! The stages of a statement for the tests of the session, over a language with only what they need: `rows 3` gives the
//! numbers from 1 to 3, `burst` fails at the third row, `boom` fails when it is planned and `fail` when it is analyzed.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{
    Attribute, Datum, FnCall, Oid, PgFn, Row, Session, SqlError, SqlResult, TupleDesc, states,
};
use teseladb_rel_nodes::pipeline::{Dest, Execution, ParamTypes, Params, Pipeline};
use teseladb_rel_nodes::{
    A_Const, CURSOR_OPT_HOLD, CURSOR_OPT_NO_SCROLL, CURSOR_OPT_SCROLL, ClosePortalStmt, CmdType,
    Const, DeallocateStmt, DeclareCursorStmt, DefElem, DiscardMode, DiscardStmt, ExecuteStmt,
    FetchDirection, FetchStmt, Node, ParamRef, PlannedStmt, PrepareStmt, Query, RawStmt,
    SelectStmt, TargetEntry, TransactionStmt, TransactionStmtKind, TypeName, VariableSetKind,
    VariableSetStmt, VariableShowStmt,
};

const BURST: i64 = -1;
/// The row a `burst` fails at.
const BURSTS_AT: i64 = 3;

fn int4in(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let text = call.arg_str(0)?;
    text.parse().map(|n| Some(Datum::Int4(n))).map_err(|_| {
        let message = format!("invalid input syntax for type integer: \"{text}\"");
        SqlError::new(states::INVALID_TEXT_REPRESENTATION, message)
    })
}

fn int4out(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(Datum::text(call.arg_i32(0)?.to_string())))
}

fn same(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(call.args[0].clone())
}

fn nothing(_: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(None)
}

/// The functions the tests of the messages need.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("int4in", int4in),
    ("int4out", int4out),
    ("textin", same),
    ("textout", same),
    ("pg_advisory_unlock_all", nothing),
];

fn integer(n: i32) -> Node {
    A_Const { val: Node::Integer(n), ..A_Const::default() }.into()
}

fn text(text: &str) -> Node {
    A_Const { val: Node::String(text.to_owned()), ..A_Const::default() }.into()
}

fn syntax(word: &str) -> SqlError {
    let message = format!("syntax error at or near \"{word}\"");
    SqlError::new(states::SYNTAX_ERROR, message)
}

fn number(word: &str) -> SqlResult<i64> {
    word.parse().map_err(|_| syntax(word))
}

fn select(words: &[&str]) -> SqlResult<Node> {
    let what = match words {
        ["rows", "$1"] => ParamRef { number: 1, location: -1 }.into(),
        ["rows", n] => integer(number(n)? as i32),
        [word @ ("burst" | "boom" | "fail")] => text(word),
        _ => return Err(syntax(words.first().copied().unwrap_or_default())),
    };
    Ok(SelectStmt { limit_count: Some(what), ..SelectStmt::default() }.into())
}

fn transaction(kind: TransactionStmtKind, name: Option<&str>) -> Node {
    let savepoint_name = name.map(str::to_owned);
    TransactionStmt { kind, savepoint_name, ..TransactionStmt::default() }.into()
}

fn set(kind: VariableSetKind, name: &str, args: Vec<Node>, is_local: bool) -> Node {
    let name = Some(name.to_owned());
    VariableSetStmt { kind, name, args, is_local, ..VariableSetStmt::default() }.into()
}

fn fetch(words: &[&str], ismove: bool) -> SqlResult<Node> {
    let all = i64::MAX;
    let (direction, how_many) = match words {
        ["all"] => (FetchDirection::FetchForward, all),
        ["first"] => (FetchDirection::FetchAbsolute, 1),
        ["last"] => (FetchDirection::FetchAbsolute, -1),
        ["prior"] => (FetchDirection::FetchBackward, 1),
        ["backward", n] => (FetchDirection::FetchBackward, number(n)?),
        ["absolute", n] => (FetchDirection::FetchAbsolute, number(n)?),
        ["relative", n] => (FetchDirection::FetchRelative, number(n)?),
        [n] => (FetchDirection::FetchForward, number(n)?),
        _ => return Err(syntax("fetch")),
    };
    Ok(FetchStmt { direction, how_many, ismove, ..FetchStmt::default() }.into())
}

fn declare(name: &str, words: &[&str]) -> SqlResult<Node> {
    let at = words.iter().position(|w| *w == "for").ok_or_else(|| syntax("declare"))?;
    let options = match &words[..at] {
        ["cursor"] => 0,
        ["no", "scroll", "cursor"] => CURSOR_OPT_NO_SCROLL,
        ["cursor", "with", "hold"] => CURSOR_OPT_HOLD,
        ["scroll", "cursor", "with", "hold"] => CURSOR_OPT_SCROLL | CURSOR_OPT_HOLD,
        _ => return Err(syntax(words[0])),
    };
    let query = Some(select(&words[at + 1..])?);
    Ok(DeclareCursorStmt { portalname: Some(name.to_owned()), options, query }.into())
}

fn prepare(name: &str, words: &[&str]) -> SqlResult<Node> {
    let (name, argtypes) = match name.strip_suffix("(int)") {
        Some(name) => (name, vec![TypeName::default().into()]),
        None => (name, Vec::new()),
    };
    let query = Some(select(words)?);
    Ok(PrepareStmt { name: Some(name.to_owned()), argtypes, query }.into())
}

fn execute(rest: &str) -> SqlResult<Node> {
    let (name, given) = rest.split_once('(').unwrap_or((rest, ")"));
    let given = given.trim_end_matches(')').split(',').map(str::trim).filter(|g| !g.is_empty());
    let params = given.map(|g| Ok(integer(number(g)? as i32))).collect::<SqlResult<_>>()?;
    Ok(ExecuteStmt { name: Some(name.to_owned()), params }.into())
}

fn statement(given: &str) -> SqlResult<Node> {
    let words: Vec<&str> = given.split_whitespace().collect();
    Ok(match words.as_slice() {
        ["begin"] => transaction(TransactionStmtKind::TransStmtBegin, None),
        ["commit"] => transaction(TransactionStmtKind::TransStmtCommit, None),
        ["rollback"] => transaction(TransactionStmtKind::TransStmtRollback, None),
        ["savepoint", name] => transaction(TransactionStmtKind::TransStmtSavepoint, Some(name)),
        ["release", name] => transaction(TransactionStmtKind::TransStmtRelease, Some(name)),
        ["rollback", "to", name] => {
            transaction(TransactionStmtKind::TransStmtRollbackTo, Some(name))
        }
        ["show", name] => VariableShowStmt { name: Some((*name).to_owned()) }.into(),
        ["reset", name] => set(VariableSetKind::VarReset, name, Vec::new(), false),
        ["set", "local", name, "to", value] => {
            set(VariableSetKind::VarSetValue, name, vec![text(value.trim_matches('\''))], true)
        }
        ["set", "session", "characteristics", "as", "transaction", "read", "only"] => {
            let (defname, arg) = (Some("transaction_read_only".to_owned()), Some(integer(1)));
            let mode = DefElem { defname, arg, ..DefElem::default() }.into();
            set(VariableSetKind::VarSetMulti, "SESSION CHARACTERISTICS", vec![mode], false)
        }
        ["set", name, "to", value] => {
            set(VariableSetKind::VarSetValue, name, vec![text(value.trim_matches('\''))], false)
        }
        ["declare", name, rest @ ..] => declare(name, rest)?,
        [word @ ("fetch" | "move"), rest @ .., "from", name] => {
            let mut node = fetch(rest, *word == "move")?;
            if let Node::FetchStmt(n) = &mut node {
                n.portalname = Some((*name).to_owned());
            }
            node
        }
        ["discard", "all"] => DiscardStmt { target: DiscardMode::DiscardAll }.into(),
        ["discard", "plans"] => DiscardStmt { target: DiscardMode::DiscardPlans }.into(),
        ["close", "all"] => ClosePortalStmt::default().into(),
        ["close", name] => ClosePortalStmt { portalname: Some((*name).to_owned()) }.into(),
        ["prepare", name, "as", rest @ ..] => prepare(name, rest)?,
        ["execute", ..] => execute(given.trim().trim_start_matches("execute").trim())?,
        ["deallocate", "all"] => DeallocateStmt { isall: true, ..DeallocateStmt::default() }.into(),
        ["deallocate", name] => {
            DeallocateStmt { name: Some((*name).to_owned()), ..DeallocateStmt::default() }.into()
        }
        words => select(words)?,
    })
}

fn parse(s: &mut Session, text: &str) -> SqlResult<Vec<RawStmt>> {
    if text.starts_with("copy") {
        let query = |text: &str, word: &str, limit: &str| {
            text.replace(&format!("({word}"), &format!("(select limit {limit}"))
        };
        let text = query(text, "burst", "'burst'");
        return teseladb_rel_parse::parse(s, &query(&query(&text, "boom", "'boom'"), "rows", ""));
    }
    if ["listen", "unlisten", "notify"].iter().any(|word| text.contains(word)) {
        return teseladb_rel_parse::parse(s, text);
    }
    let parts = text.split(';').filter(|p| !p.trim().is_empty());
    parts.map(|p| Ok(RawStmt { stmt: Some(statement(p)?), ..RawStmt::default() })).collect()
}

fn query_of(command: &SelectStmt, types: &mut ParamTypes) -> SqlResult<Query> {
    match &command.limit_count {
        Some(Node::A_Const(n)) if n.val == Node::String("fail".to_owned()) => {
            return Err(SqlError::new(states::UNDEFINED_COLUMN, "column \"x\" does not exist"));
        }
        Some(Node::ParamRef(_)) if types.types.is_empty() => types.types.push(pg_type::INT4OID),
        _ => {}
    }
    let number = Const { consttype: pg_type::INT4OID, consttypmod: -1, ..Const::default() };
    let target = TargetEntry {
        expr: Some(number.into()),
        resno: 1,
        resname: Some("n".to_owned()),
        ..TargetEntry::default()
    };
    Ok(Query {
        command_type: CmdType::CmdSelect,
        can_set_tag: true,
        target_list: vec![target.into()],
        limit_count: command.limit_count.clone(),
        ..Query::default()
    })
}

fn analyze(_: &mut Session, raw: &RawStmt, _: &str, types: &mut ParamTypes) -> SqlResult<Query> {
    let command = match &raw.stmt {
        Some(Node::SelectStmt(n)) => return query_of(n, types),
        Some(Node::DeclareCursorStmt(n)) => {
            let Some(Node::SelectStmt(query)) = &n.query else { return Err(syntax("declare")) };
            let query = Some(query_of(query, types)?.into());
            Some(DeclareCursorStmt { query, ..(**n).clone() }.into())
        }
        other => other.clone(),
    };
    Ok(Query {
        command_type: CmdType::CmdUtility,
        can_set_tag: true,
        utility_stmt: command,
        ..Query::default()
    })
}

fn plan(_: &mut Session, query: Query, _: i32, _: Option<Params>) -> SqlResult<PlannedStmt> {
    let query_id = match &query.limit_count {
        Some(Node::A_Const(n)) => match &n.val {
            Node::Integer(n) => i64::from(*n),
            Node::String(word) if word == "burst" => BURST,
            _ => return Err(division_by_zero()),
        },
        _ => 0,
    };
    Ok(PlannedStmt {
        command_type: query.command_type,
        can_set_tag: true,
        query_id,
        plan_tree: Some(teseladb_rel_nodes::ResultPlan::default().into()),
        ..PlannedStmt::default()
    })
}

fn division_by_zero() -> SqlError {
    SqlError::new(states::DIVISION_BY_ZERO, "division by zero")
}

fn numbers_desc() -> TupleDesc {
    TupleDesc::new(vec![Attribute::new("n", pg_type::INT4OID, -1, Oid::INVALID)])
}

/// The numbers from 1 to `last`. `at` is the one given last, which is 0 before the first and over `last` at the end.
struct Numbers {
    last: i64,
    bursts: bool,
    at: i64,
}

impl Execution for Numbers {
    fn desc(&self) -> Rc<TupleDesc> {
        Rc::new(numbers_desc())
    }

    fn run(
        &mut self,
        s: &mut Session,
        forward: bool,
        count: u64,
        dest: &mut dyn Dest,
    ) -> SqlResult<u64> {
        let mut given = 0;
        while count == 0 || given < count {
            self.at = if forward { (self.at + 1).min(self.last + 1) } else { (self.at - 1).max(0) };
            if self.at == 0 || self.at > self.last {
                break;
            }
            if self.bursts && self.at == BURSTS_AT {
                return Err(division_by_zero());
            }
            given += 1;
            if !dest.row(s, &Row(vec![Some(Datum::Int4(self.at as i32))]))? {
                break;
            }
        }
        Ok(given)
    }

    fn finish(&mut self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }
}

fn start(_: &mut Session, plan: Rc<PlannedStmt>, params: Params) -> SqlResult<Box<dyn Execution>> {
    let last = match (plan.query_id, params.first()) {
        (0, Some((_, Some(n)))) => i64::from(n.as_i32()?),
        (BURST, _) => i64::from(i32::MAX),
        (n, _) => n,
    };
    Ok(Box::new(Numbers { last, bursts: plan.query_id == BURST, at: 0 }))
}

fn evaluate(_: &mut Session, node: &Node, _: &Row) -> SqlResult<Option<Datum>> {
    match node {
        Node::Const(n) => Ok(n.constvalue.clone()),
        _ => Err(SqlError::internal("the tests only evaluate constants")),
    }
}

/// The stages.
pub fn stages() -> Pipeline {
    let rewrite = |_: &mut Session, query| Ok(vec![query]);
    let find_type = |_: &mut Session, _: &TypeName| Ok(Some((pg_type::INT4OID, -1)));
    Pipeline {
        parse,
        find_type,
        analyze,
        rewrite,
        plan,
        execute: start,
        evaluate,
        ..Pipeline::default()
    }
}

/// An argument of `execute`.
pub fn argument(_: &mut Session, _: usize, node: &Node, to: Oid, _: &str) -> SqlResult<Node> {
    let Node::A_Const(given) = node else { return Err(syntax("execute")) };
    let Node::Integer(n) = given.val else { return Err(syntax("execute")) };
    Ok(Const { consttype: to, constvalue: Some(Datum::Int4(n)), ..Const::default() }.into())
}
