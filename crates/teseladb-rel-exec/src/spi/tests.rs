//! The session is a double: a statement is a word of a book that says its plan, and a cursor is a list of rows.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::services::{CheckRun, FetchDirection, Isolation};
use teseladb_rel_core::{
    Datum, HashMap, Oid, Row, Session, SqlError, SqlResult, TupleDesc, states,
};
use teseladb_rel_nodes::hooks::StatementContext;
use teseladb_rel_nodes::kept::{CursorDefinition, KeptStatement, Portals, Reserve};
use teseladb_rel_nodes::pipeline::{Collect, Dest, Execution, Params, Pipeline, UtilityResult};
use teseladb_rel_nodes::{
    CURSOR_OPT_NO_SCROLL, CURSOR_OPT_SCROLL, CmdType, CopyStmt, CreateTableAsStmt, Node,
    NotifyStmt, Param, ParamKind, PlanRowMark, PlannedStmt, RTEKind, RangeTblEntry, RawStmt, Scan,
    TransactionStmt, ValuesScan,
};
use teseladb_rel_testkit::Kit;

use super::spi;
use crate::node::tests::{FUNCTIONS, PLUS, int, op, plan, result, select, var};

/// What the double knows.
#[derive(Default)]
struct Book {
    /// The plans of each statement and the tag of its command.
    statements: HashMap<String, (&'static str, Vec<Rc<PlannedStmt>>)>,
    /// The tag a command gives.
    done: String,
    cursors: HashMap<String, (i32, Vec<Row>)>,
    pinned: Vec<String>,
    held: usize,
    /// Whether the last command could end the transaction.
    nonatomic: bool,
    /// How many plans went through the stage of the session.
    executed: usize,
}

struct Kept(&'static str, Vec<Rc<PlannedStmt>>);

impl KeptStatement for Kept {
    fn tag(&self) -> &'static str {
        self.0
    }
    fn desc(&self) -> Option<Rc<TupleDesc>> {
        (self.0 == "SELECT").then(Rc::default)
    }
    fn plans(&self, _: &mut Session, _: &Params) -> SqlResult<Vec<Rc<PlannedStmt>>> {
        Ok(self.1.clone())
    }
}

/// The statements are words, and each one has its place in the text.
fn parse(_: &mut Session, text: &str) -> SqlResult<Vec<RawStmt>> {
    let mut at = 0;
    let mut all = Vec::new();
    for word in text.split(';') {
        let (stmt_location, stmt_len) = (at, word.len() as i32);
        all.push(RawStmt { stmt_location, stmt_len, ..RawStmt::default() });
        at += stmt_len + 1;
    }
    Ok(all)
}

fn keep(s: &mut Session, raw: RawStmt, text: &str, _: &[Oid]) -> SqlResult<Rc<dyn KeptStatement>> {
    let word = &text[raw.stmt_location as usize..][..raw.stmt_len as usize];
    match s.slot::<Book>().statements.get(word) {
        Some((tag, plans)) => Ok(Rc::new(Kept(tag, plans.clone()))),
        None => Err(SqlError::new(states::SYNTAX_ERROR, format!("syntax error at \"{word}\""))),
    }
}

fn open(s: &mut Session, cursor: CursorDefinition) -> SqlResult<String> {
    let mut rows = Collect::default();
    for plan in &cursor.statements {
        let mut running = crate::execute(s, plan.clone(), cursor.params.clone())?;
        running.run(s, true, 0, &mut rows)?;
    }
    let name = cursor.name.unwrap_or_else(|| "<unnamed portal 1>".to_owned());
    s.slot::<Book>().cursors.insert(name.clone(), (cursor.options, rows.rows));
    Ok(name)
}

fn fetch(
    s: &mut Session,
    name: &str,
    direction: FetchDirection,
    count: i64,
    dest: Option<&mut dyn Dest>,
) -> SqlResult<u64> {
    assert_eq!(direction, FetchDirection::Forward);
    let rows = &mut s.slot::<Book>().cursors.get_mut(name).expect("an open cursor").1;
    let count = rows.len().min(count as usize);
    let given: Vec<Row> = rows.drain(..count).collect();
    if let Some(dest) = dest {
        for row in &given {
            dest.row(s, row)?;
        }
    }
    Ok(count as u64)
}

fn utility(
    s: &mut Session,
    _: &PlannedStmt,
    _: &str,
    _: Params,
    _: &mut dyn Dest,
) -> SqlResult<UtilityResult> {
    let nonatomic = s.slot::<StatementContext>().nonatomic;
    let book = s.slot::<Book>();
    book.nonatomic = nonatomic;
    Ok(UtilityResult { tag: book.done.clone() })
}

/// The stage of a session where another part follows the statements.
fn execute(
    s: &mut Session,
    plan: Rc<PlannedStmt>,
    params: Params,
) -> SqlResult<Box<dyn Execution>> {
    s.slot::<Book>().executed += 1;
    crate::execute(s, plan, params)
}

fn query(value: Node) -> Rc<PlannedStmt> {
    Rc::new(PlannedStmt { can_set_tag: true, ..select(result(vec![value], None), vec![], 0) })
}

fn command(node: impl Into<Node>) -> Rc<PlannedStmt> {
    Rc::new(PlannedStmt {
        command_type: CmdType::CmdUtility,
        can_set_tag: true,
        utility_stmt: Some(node.into()),
        ..PlannedStmt::default()
    })
}

fn kit() -> Kit {
    let mut kit = Kit::new(FUNCTIONS);
    let s = &mut kit.session;
    *s.slot::<Pipeline>() = Pipeline { parse, execute, utility, ..Pipeline::default() };
    *s.slot::<Portals>() = Portals {
        keep,
        open,
        fetch,
        desc: |_, _| Ok(Rc::default()),
        close: |s, name| {
            s.slot::<Book>().cursors.remove(name).map(|_| ()).ok_or_else(|| {
                SqlError::new(states::UNDEFINED_CURSOR, format!("cursor \"{name}\" does not exist"))
            })
        },
        is_open: |s, name| s.slot::<Book>().cursors.contains_key(name),
        pin: |s, name, pinned| {
            let all = &mut s.slot::<Book>().pinned;
            all.retain(|n| n != name);
            if pinned {
                all.push(name.to_owned());
            }
            Ok(())
        },
        hold_pinned: |s| {
            s.slot::<Book>().held += 1;
            Ok(())
        },
    };
    let (paramkind, paramid, paramtype) = (ParamKind::ParamExtern, 1, t::INT4OID);
    let given = Param { paramkind, paramid, paramtype, ..Param::default() }.into();
    let changed = |plan: &Rc<PlannedStmt>| {
        let command_type = CmdType::CmdUpdate;
        Rc::new(PlannedStmt { command_type, can_set_tag: false, ..(**plan).clone() })
    };
    let values = ValuesScan {
        scan: Scan { plan: plan(vec![var(1, 1)]), scanrelid: 1 },
        values_lists: vec![Node::List(vec![int(4)]), Node::List(vec![int(5)])],
    };
    let rtable = vec![RangeTblEntry { rtekind: RTEKind::RteValues, ..Default::default() }.into()];
    let listed = PlannedStmt { can_set_tag: true, rtable, ..select(values, vec![], 0) };
    let marks = vec![PlanRowMark::default().into()];
    let locked = PlannedStmt { row_marks: marks, ..listed.clone() };
    let book = [
        ("one", "SELECT", vec![query(int(1))]),
        ("two", "SELECT", vec![query(int(2))]),
        ("next", "SELECT", vec![query(op(PLUS, given, int(1)))]),
        ("ruled", "SELECT", vec![query(int(7)), changed(&query(int(8)))]),
        ("listed", "SELECT", vec![Rc::new(listed)]),
        ("locked", "SELECT", vec![Rc::new(locked)]),
        ("notify", "NOTIFY", vec![command(NotifyStmt::default())]),
        ("make", "CREATE TABLE AS", vec![command(CreateTableAsStmt::default())]),
        ("commit", "COMMIT", vec![command(TransactionStmt::default())]),
        ("copy", "COPY", vec![command(CopyStmt::default())]),
    ];
    s.slot::<Book>().statements =
        book.into_iter().map(|(word, tag, plans)| (word.to_owned(), (tag, plans))).collect();
    kit
}

fn run(
    kit: &mut Kit,
    text: &str,
    read_only: bool,
    limit: u64,
) -> SqlResult<(Vec<i32>, u64, String)> {
    let s = &mut kit.session;
    let plan = spi().prepare(s, text, &[])?;
    let done = spi().execute(s, &plan, &[], read_only, limit)?;
    let rows = done.rows.iter().map(|r| r.0[0].as_ref().unwrap().as_i32().unwrap()).collect();
    Ok((rows, done.processed, done.tag))
}

#[test]
fn the_last_statement_of_a_text_gives_the_result() {
    let mut kit = kit();
    assert_eq!(run(&mut kit, "one;two", false, 0), Ok((vec![2], 1, "SELECT".to_owned())));
    assert_eq!(run(&mut kit, "listed", false, 1), Ok((vec![4], 1, "SELECT".to_owned())));
    // What a rule adds gives nothing.
    assert_eq!(run(&mut kit, "ruled", false, 0), Ok((vec![7], 1, "SELECT".to_owned())));
    let s = &mut kit.session;
    let plan = spi().prepare(s, "next", &[t::INT4OID]).unwrap();
    let done = spi().execute(s, &plan, &[Some(4.into())], false, 0).unwrap();
    assert_eq!(done.rows, [Row(vec![Some(5.into())])]);
    let error = spi().execute(s, &plan, &[], false, 0).unwrap_err();
    assert_eq!(error.code, states::INTERNAL_ERROR);
}

#[test]
fn an_error_says_which_statement_it_is_of() {
    let mut kit = kit();
    let error = run(&mut kit, "one;what", false, 0).unwrap_err();
    assert_eq!(error.message, "syntax error at \"what\"");
    assert_eq!(error.fields.context, ["SQL statement \"one;what\""]);
}

#[test]
fn a_command_gives_its_tag_and_its_count() {
    let mut kit = kit();
    let mut tagged = |text: &str, tag: &str| {
        kit.session.slot::<Book>().done = tag.to_owned();
        run(&mut kit, text, false, 0).map(|(_, count, tag)| (count, tag))
    };
    assert_eq!(tagged("notify", "NOTIFY"), Ok((0, "NOTIFY".to_owned())));
    assert_eq!(tagged("make", "SELECT 3"), Ok((3, "SELECT".to_owned())));
    assert_eq!(tagged("make", "CREATE TABLE AS"), Ok((0, "CREATE TABLE AS".to_owned())));
    assert_eq!(tagged("commit", "").unwrap_err().message, "SPI_ERROR_TRANSACTION");
    assert_eq!(tagged("copy", "").unwrap_err().message, "SPI_ERROR_COPY");
}

#[test]
fn a_function_that_is_not_volatile_only_reads() {
    let mut kit = kit();
    assert_eq!(run(&mut kit, "one", true, 0).map(|d| d.0), Ok(vec![1]));
    let error = run(&mut kit, "notify", true, 0).unwrap_err();
    assert_eq!(error.code, states::FEATURE_NOT_SUPPORTED);
    assert!(error.message.ends_with(" is not allowed in a non-volatile function"));
}

#[test]
fn a_cursor_gives_its_rows_little_by_little() {
    let mut kit = kit();
    let s = &mut kit.session;
    let spi = spi();
    let plan = spi.prepare(s, "listed", &[]).unwrap();
    assert_eq!(spi.open(s, Some("c"), &plan, &[], false), Ok("c".to_owned()));
    assert_eq!(spi.is_open(s, "c"), Ok(true));
    // A list can be read backward, so the cursor can too.
    assert_eq!(s.slot::<Book>().cursors["c"].0, CURSOR_OPT_SCROLL);
    let four = Row(vec![Some(Datum::Int4(4))]);
    assert_eq!(spi.fetch(s, "c", 1).map(|r| (r.rows, r.processed)), Ok((vec![four], 1)));
    let moved = spi.scroll(s, "c", FetchDirection::Forward, 5, true).unwrap();
    assert_eq!((moved.rows.len(), moved.processed), (0, 1));
    let error = spi.open(s, Some("c"), &plan, &[], false).unwrap_err();
    assert_eq!(
        (error.code, &*error.message),
        (states::DUPLICATE_CURSOR, "cursor \"c\" already exists")
    );
    spi.pin(s, "c", true).unwrap();
    assert_eq!(s.slot::<Book>().pinned, ["c"]);
    spi.close(s, "c").unwrap();
    assert_eq!(spi.is_open(s, "c"), Ok(false));
    let name = spi.open(s, None, &plan, &[], true).unwrap();
    assert_eq!(name, "<unnamed portal 1>");
}

/// The plans of a statement that asks for the name of its cursor.
struct Asks(Kept);

impl KeptStatement for Asks {
    fn tag(&self) -> &'static str {
        self.0.tag()
    }
    fn desc(&self) -> Option<Rc<TupleDesc>> {
        self.0.desc()
    }
    fn plans(&self, s: &mut Session, params: &Params) -> SqlResult<Vec<Rc<PlannedStmt>>> {
        assert_eq!(s.slot::<Book>().done, "reserved");
        self.0.plans(s, params)
    }
}

#[test]
fn a_cursor_has_its_name_before_its_plan() {
    let mut kit = kit();
    let s = &mut kit.session;
    s.slot::<Portals>().keep = |_, _, _, _| Ok(Rc::new(Asks(Kept("SELECT", vec![query(int(1))]))));
    *s.slot() = Reserve(|s, name| {
        assert_eq!(name, None);
        s.slot::<Book>().done = "reserved".to_owned();
        Ok(Some("mine".to_owned()))
    });
    let plan = spi().prepare(s, "one", &[]).unwrap();
    assert_eq!(spi().open(s, None, &plan, &[], false), Ok("mine".to_owned()));
}

#[test]
fn a_cursor_is_of_one_query() {
    let mut kit = kit();
    let s = &mut kit.session;
    let mut fails = |text: &str, scroll| {
        let plan = spi().prepare(s, text, &[]).unwrap();
        let error = spi().open_scroll(s, None, &plan, &[], false, scroll).unwrap_err();
        (error.code, error.message)
    };
    let wrong = states::INVALID_CURSOR_DEFINITION;
    let several = "cannot open multi-query plan as cursor".to_owned();
    assert_eq!(fails("one;two", None), (wrong, several));
    assert_eq!(fails("notify", None), (wrong, "cannot open NOTIFY query as cursor".to_owned()));
    let locks = "DECLARE SCROLL CURSOR ... FOR UPDATE/SHARE is not supported".to_owned();
    assert_eq!(fails("locked", Some(true)), (states::FEATURE_NOT_SUPPORTED, locks));
    let plan = spi().prepare(s, "listed", &[]).unwrap();
    spi().open_scroll(s, Some("d"), &plan, &[], false, Some(false)).unwrap();
    assert_eq!(s.slot::<Book>().cursors["d"].0, CURSOR_OPT_NO_SCROLL);
}

#[test]
fn only_a_procedure_ends_its_transaction() {
    let mut kit = kit();
    let s = &mut kit.session;
    let error = spi().end_transaction(s, true, false).unwrap_err();
    let text = "invalid transaction termination";
    assert_eq!((error.code, &*error.message), (states::INVALID_TRANSACTION_TERMINATION, text));

    s.slot::<StatementContext>().nonatomic = true;
    let txn = s.txn();
    txn.begin(s, Isolation::RepeatableRead, true, false).unwrap();
    // A chain keeps how the transaction was, and without one it is as the session says.
    spi().end_transaction(s, true, true).unwrap();
    assert_eq!((txn.isolation(s), txn.read_only(s)), (Isolation::RepeatableRead, true));
    spi().end_transaction(s, false, false).unwrap();
    assert_eq!((txn.isolation(s), txn.read_only(s)), (Isolation::ReadCommitted, false));
    assert_eq!(s.slot::<Book>().held, 2);
    txn.sub_begin(s).unwrap();
    let error = spi().end_transaction(s, true, false).unwrap_err();
    assert_eq!(error.message, "cannot commit while a subtransaction is active");
}

/// Whoever follows the statements of a session sees those of its functions and those of its foreign keys.
#[test]
fn every_query_goes_through_the_stage_of_the_session() {
    let mut kit = kit();
    let s = &mut kit.session;
    let plan = spi().prepare(s, "one;two", &[]).unwrap();
    spi().execute(s, &plan, &[], false, 0).unwrap();
    assert_eq!(s.slot::<Book>().executed, 2);
    let plan = spi().prepare(s, "one", &[]).unwrap();
    spi().execute_check(s, &plan, &[], CheckRun::default()).unwrap();
    assert_eq!(s.slot::<Book>().executed, 3);
}
