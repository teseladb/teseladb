//! A small `Spi` for the tests: it runs the `SELECT` and the `VALUES` of `super::sql`, and gives to any other statement the
//! answer the test has set for its text.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_rel_core::services::{FetchDirection, Spi, SpiPlan, SpiResult};
use teseladb_rel_core::sites::{ResultSites, RowSite};
use teseladb_rel_core::{
    Attribute, Datum, FnCall, Oid, Row, Session, SqlError, SqlResult, TupleDesc, states,
};
use teseladb_rel_nodes::hooks::{
    Languages, ParseContext, RawParseMode, StatementContext, in_statement,
};
use teseladb_rel_nodes::pipeline::Collect;
use teseladb_rel_nodes::{CallStmt, DefElem, DoStmt, Node, PlannedStmt};

use super::sql::{self, Reader, Rows, Token};
use crate::utility::{Command, process};

/// What a statement answers, from the values of the variables it names, in their order.
type Answer = Rc<dyn Fn(&mut Session, &[Option<Datum>]) -> SqlResult<SpiResult>>;

enum What {
    Rows(Rows),
    Call(Node),
    Block(String),
    Answer(Answer, Vec<usize>),
    /// Statements without an answer: it fails when it runs.
    Nothing,
}

struct Plan {
    text: String,
    mode: RawParseMode,
    what: What,
}

struct Cursor {
    result: SpiResult,
    /// Where its rows are.
    sites: Vec<RowSite>,
    /// How many rows are before the current one, which is included; one more than there are after the last one.
    place: i64,
    scroll: Option<bool>,
    /// Whether a loop reads it.
    pinned: bool,
}

/// The double.
#[derive(Default)]
pub struct TestSpi {
    answers: RefCell<BTreeMap<String, Answer>>,
    cursors: RefCell<BTreeMap<String, Cursor>>,
    unnamed: Cell<u32>,
    /// What it was asked to do, apart from the queries it runs by itself.
    pub log: RefCell<Vec<String>>,
}

/// The rows of a query, with these columns.
pub fn rows(columns: &[(&str, Oid)], rows: Vec<Vec<Option<Datum>>>) -> SpiResult {
    let column = |(name, oid): &(&str, Oid)| Attribute::new(*name, *oid, -1, Oid::INVALID);
    SpiResult {
        desc: Rc::new(TupleDesc::new(columns.iter().map(column).collect())),
        processed: rows.len() as u64,
        rows: rows.into_iter().map(Row).collect(),
        tag: "SELECT".to_owned(),
    }
}

/// Runs a command of this crate.
fn command(s: &mut Session, stmt: Node, args: &[Option<Datum>]) -> SqlResult<Collect> {
    let plan = PlannedStmt { utility_stmt: Some(stmt), ..PlannedStmt::default() };
    let params = args.iter().map(|a| (Oid::INVALID, a.clone())).collect();
    let atomic = !s.slot::<StatementContext>().nonatomic;
    let mut found = Collect::default();
    let command = Command { plan: &plan, text: "", params: &params, atomic };
    assert!(process(s, &command, &mut found)?.is_some());
    Ok(found)
}

/// What a statement without rows answers.
pub fn done(tag: &str, processed: u64) -> SpiResult {
    SpiResult { tag: tag.to_owned(), processed, ..SpiResult::default() }
}

fn unknown_cursor(name: &str) -> SqlError {
    let message = format!("cursor \"{name}\" does not exist");
    SqlError::new(states::UNDEFINED_CURSOR, message)
}

impl TestSpi {
    /// Sets the answer of a statement.
    pub fn answer(
        &self,
        text: &str,
        answer: impl Fn(&mut Session, &[Option<Datum>]) -> SqlResult<SpiResult> + 'static,
    ) {
        self.answers.borrow_mut().insert(text.to_owned(), Rc::new(answer));
    }

    fn run(&self, s: &mut Session, plan: &Plan, args: &[Option<Datum>]) -> SqlResult<SpiResult> {
        let given = Row(args.to_vec());
        match &plan.what {
            What::Rows(query) => {
                let first = &query.rows[0];
                let columns = query.names.iter().zip(first);
                let columns =
                    columns.map(|(n, v)| Attribute::new(&**n, v.oid, v.type_mod, Oid::INVALID));
                let desc = Rc::new(TupleDesc::new(columns.collect()));
                let mut found = Vec::new();
                for row in &query.rows {
                    if let Some(condition) = &query.condition {
                        let holds = sql::evaluate(s, condition, &given)?;
                        if !holds.map_or(Ok(false), |v| v.as_bool())? {
                            continue;
                        }
                    }
                    let values = row.iter().map(|v| sql::evaluate(s, &v.node, &given));
                    found.push(Row(values.collect::<SqlResult<_>>()?));
                }
                let processed = found.len() as u64;
                Ok(SpiResult { desc, rows: found, processed, tag: "SELECT".to_owned() })
            }
            What::Call(function) => {
                let Node::FuncExpr(function) = function.clone() else { panic!("{function:?}") };
                let call = CallStmt { funcexpr: Some(function), ..CallStmt::default() };
                let found = command(s, Node::CallStmt(Box::new(call)), args)?;
                let (desc, rows) = (found.desc, found.rows);
                let processed = rows.len() as u64;
                Ok(SpiResult { desc, rows, processed, tag: "CALL".to_owned() })
            }
            What::Block(text) => {
                let (defname, arg) = (Some("as".to_owned()), Some(Node::string(text)));
                let body = DefElem { defname, arg, ..DefElem::default() };
                let block = DoStmt { args: vec![Node::DefElem(Box::new(body))] };
                command(s, Node::DoStmt(Box::new(block)), args).map(|_| done("DO", 0))
            }
            What::Answer(answer, used) => {
                self.log.borrow_mut().push(plan.text.clone());
                let used: Vec<_> = used.iter().map(|u| args[*u].clone()).collect();
                answer(s, &used)
            }
            What::Nothing => {
                Err(SqlError::internal(format!("the test has no answer for {}", plan.text)))
            }
        }
    }

    /// The variables that the names of a text are.
    fn names(s: &mut Session, text: &str) -> SqlResult<Vec<usize>> {
        let list = sql::tokens(text)?;
        let mut used = Vec::new();
        for (i, (token, _)) in list.iter().enumerate() {
            let is_part = i > 0 && list[i - 1].0 == Token::Symbol(".");
            if is_part || !matches!(token, Token::Word(_) | Token::Param(_)) {
                continue;
            }
            let end = match (list.get(i + 1), list.get(i + 2)) {
                (Some((Token::Symbol("."), _)), Some((Token::Word(w), at))) => at + w.len(),
                (Some((_, at)), _) => *at,
                _ => text.len(),
            };
            let part = text[list[i].1..end].trim_end();
            // A name that is not of a variable is of a table or a word of SQL.
            if let Ok(value) = Reader::new(s, part, &[]).and_then(|mut r| r.expression())
                && let Node::Param(p) = value.node
            {
                let place = p.paramid as usize - 1;
                if !used.contains(&place) {
                    used.push(place);
                }
            }
        }
        used.sort_unstable();
        Ok(used)
    }
}

fn plan_of(plan: &SpiPlan) -> SqlResult<Rc<Plan>> {
    plan.clone().downcast().map_err(|_| SqlError::internal("a plan of another service"))
}

impl Spi for TestSpi {
    fn prepare(&self, s: &mut Session, text: &str, types: &[Oid]) -> SqlResult<SpiPlan> {
        let mode = s.slot::<ParseContext>().mode;
        let answer = self.answers.borrow().get(text).cloned();
        let first = sql::tokens(text)?.into_iter().next().map(|t| t.0);
        let first = if let Some(Token::Word(word)) = first { word } else { String::new() };
        let what = match (&*first, answer) {
            (_, Some(answer)) => What::Answer(answer, TestSpi::names(s, text)?),
            // It would make a table.
            ("select", _) if text.contains(" into ") => What::Nothing,
            _ if mode != RawParseMode::Default || matches!(&*first, "select" | "values") => {
                let mut reader = Reader::new(s, text, types)?;
                let read = match mode {
                    RawParseMode::Default => reader.rows(),
                    RawParseMode::PlpgsqlExpr => reader.targets(),
                    _ => reader.assignment(),
                };
                let read = read.and_then(|rows| reader.end().map(|()| rows));
                What::Rows(read.map_err(|e| in_statement(e, text, mode))?)
            }
            ("call", _) => {
                let call = sql::call(s, text, types)?;
                What::Call(Node::FuncExpr(call.funcexpr.expect("a function")))
            }
            ("do", _) => match &sql::tokens(text)?[..] {
                [_, (Token::Text(body), _)] => What::Block(body.clone()),
                _ => What::Nothing,
            },
            _ => What::Nothing,
        };
        Ok(Rc::new(Plan { text: text.to_owned(), mode, what }))
    }

    fn execute(
        &self,
        s: &mut Session,
        plan: &SpiPlan,
        args: &[Option<Datum>],
        _: bool,
        limit: u64,
    ) -> SqlResult<SpiResult> {
        let plan = plan_of(plan)?;
        *s.slot::<ResultSites>() = ResultSites::default();
        let result = self.run(s, &plan, args);
        let mut result = result.map_err(|e| in_statement(e, &plan.text, plan.mode))?;
        if limit > 0 && result.tag == "SELECT" {
            result.rows.truncate(limit as usize);
            result.processed = result.rows.len() as u64;
        }
        // The rows of a table are those whose answer says where they are.
        s.slot::<ResultSites>().0.resize(result.rows.len(), RowSite::Formed);
        Ok(result)
    }

    fn open(
        &self,
        s: &mut Session,
        name: Option<&str>,
        plan: &SpiPlan,
        args: &[Option<Datum>],
        read_only: bool,
    ) -> SqlResult<String> {
        self.open_scroll(s, name, plan, args, read_only, None)
    }

    fn open_scroll(
        &self,
        s: &mut Session,
        name: Option<&str>,
        plan: &SpiPlan,
        args: &[Option<Datum>],
        read_only: bool,
        scroll: Option<bool>,
    ) -> SqlResult<String> {
        let result = self.execute(s, plan, args, read_only, 0)?;
        let sites = std::mem::take(s.slot::<ResultSites>()).0;
        let name = name.map(str::to_owned).unwrap_or_else(|| {
            self.unnamed.set(self.unnamed.get() + 1);
            format!("<unnamed portal {}>", self.unnamed.get())
        });
        self.cursors
            .borrow_mut()
            .insert(name.clone(), Cursor { result, sites, place: 0, scroll, pinned: false });
        Ok(name)
    }

    fn fetch(&self, s: &mut Session, cursor: &str, count: i64) -> SqlResult<SpiResult> {
        self.scroll(s, cursor, FetchDirection::Forward, count, false)
    }

    fn scroll(
        &self,
        s: &mut Session,
        cursor: &str,
        direction: FetchDirection,
        count: i64,
        only_move: bool,
    ) -> SqlResult<SpiResult> {
        let mut cursors = self.cursors.borrow_mut();
        let cursor = cursors.get_mut(cursor).ok_or_else(|| unknown_cursor(cursor))?;
        let (total, now) = (cursor.result.rows.len() as i64, cursor.place);
        let to_end = count == i64::MAX;
        // The places of the rows it goes over, and where it stays.
        let (places, place): (Vec<i64>, i64) = match direction {
            FetchDirection::Forward if to_end => ((now + 1..=total).collect(), total + 1),
            FetchDirection::Forward => {
                let last = (now + count).min(total + 1);
                ((now + 1..=last.min(total)).collect(), last)
            }
            FetchDirection::Backward => {
                let last = if to_end { 0 } else { (now - count).max(0) };
                ((last.max(1)..now).rev().collect(), last)
            }
            FetchDirection::Absolute | FetchDirection::Relative => {
                let place = match direction {
                    FetchDirection::Relative => now + count,
                    _ if count < 0 => total + 1 + count,
                    _ => count,
                };
                let place = place.clamp(0, total + 1);
                ((1..=total).filter(|p| *p == place).collect(), place)
            }
        };
        if place < now && cursor.scroll == Some(false) {
            let message = "cursor can only scan forward";
            let error = SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message);
            return Err(error.hint("Declare it with SCROLL option to enable backward scan."));
        }
        cursor.place = place;
        let row = |p: &i64| cursor.result.rows[*p as usize - 1].clone();
        let processed = places.len() as u64;
        let rows = if only_move { Vec::new() } else { places.iter().map(row).collect() };
        let site = |p: &i64| cursor.sites[*p as usize - 1];
        s.slot::<ResultSites>().0 = places.iter().map(site).collect();
        Ok(SpiResult { rows, processed, ..cursor.result.clone() })
    }

    fn close(&self, _: &mut Session, cursor: &str) -> SqlResult<()> {
        if self.cursors.borrow().get(cursor).is_some_and(|c| c.pinned) {
            let message = format!("cannot drop pinned portal \"{cursor}\"");
            return Err(SqlError::new(states::INVALID_CURSOR_STATE, message));
        }
        let closed = self.cursors.borrow_mut().remove(cursor);
        closed.map(|_| ()).ok_or_else(|| unknown_cursor(cursor))
    }

    fn is_open(&self, _: &mut Session, cursor: &str) -> SqlResult<bool> {
        Ok(self.cursors.borrow().contains_key(cursor))
    }

    fn pin(&self, _: &mut Session, cursor: &str, pinned: bool) -> SqlResult<()> {
        let mut cursors = self.cursors.borrow_mut();
        cursors.get_mut(cursor).ok_or_else(|| unknown_cursor(cursor))?.pinned = pinned;
        Ok(())
    }

    fn end_transaction(&self, _: &mut Session, commit: bool, chain: bool) -> SqlResult<()> {
        let what = if commit { "COMMIT" } else { "ROLLBACK" };
        let what = format!("{what}{}", if chain { " AND CHAIN" } else { "" });
        self.log.borrow_mut().push(what);
        self.cursors.borrow_mut().retain(|_, c| c.pinned);
        Ok(())
    }

    fn call(&self, s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
        (s.slot::<Languages>().0)(s, call)
    }
}
