use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgAuthid};
use teseladb_rel_catalog::namespace;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::fmgr::{FnCall, FnState};
use teseladb_rel_core::ids::{pg_attribute, pg_class, pg_language, pg_proc, pg_type};
use teseladb_rel_core::plans::PlanResets;
use teseladb_rel_core::services::WriteOutcome;
use teseladb_rel_core::sites::{ResultSites, RowSite, TriggerSites};
use teseladb_rel_core::trigger::{
    EventTriggerData, Trigger, TriggerData, TriggerOp, TriggerPlaces, TriggerWhen,
};
use teseladb_rel_core::{CacheId, Datum, Oid, Row, Session, Severity, SqlError, SqlResult};
use teseladb_rel_nodes::hooks::NameHooks;
use teseladb_rel_nodes::{ColumnRef, Node};
use teseladb_rel_testkit::ActiveSnapshots;

use crate::double::cases::{columns, define, line, select};
use crate::double::spi::{done, rows};
use crate::double::sql;
use crate::double::{Definition, PLPGSQL, running, table_with_type};
use crate::language::Language;
use crate::plpgsql::compile::{CallShape, function};
use crate::plpgsql::expr::hooks::Variables;
use crate::plpgsql::handler::Plpgsql;

/// Each block does what the reference answered to it.
#[test]
fn the_blocks_answer_as_the_reference() {
    let text = include_str!("blocks.txt");
    let (mut cases, mut wrong) = (0, Vec::new());
    let mut lines = text.lines().peekable();
    while let Some(settings) = lines.next() {
        let settings = settings.strip_prefix("-- ").expect("the settings of a case");
        let mut body = String::new();
        while let Some(l) = lines.next_if(|l| !l.starts_with("=> ") && !l.starts_with("-- ")) {
            body.push('\n');
            body.push_str(l);
        }
        body.push('\n');
        let mut expected = Vec::new();
        while let Some(l) = lines.next_if(|l| l.starts_with("=> ")) {
            expected.push(l.to_owned());
        }
        let (mut kit, _) = running();
        let s = &mut kit.session;
        for (name, value) in settings.split(';').filter_map(|p| p.split_once('=')) {
            s.guc.set(name, value);
        }
        let result = Plpgsql.inline(s, &body);
        // The client does not get what is only for the log.
        let sent = |e: &&SqlError| e.severity > Severity::Log;
        let mut given: Vec<_> = kit.notices.borrow().iter().filter(sent).map(line).collect();
        given.extend(result.err().as_ref().map(line));
        cases += 1;
        if given != expected {
            wrong.push(format!(
                "{settings}{body}  expected\n{}\n  given\n{}\n",
                expected.join("\n"),
                given.join("\n")
            ));
        }
    }
    assert!(wrong.is_empty(), "{} of {cases}\n{}", wrong.len(), wrong.join("\n"));
    assert_eq!(cases, text.lines().filter(|l| l.starts_with("-- ")).count());
}

const HEADS: [&str; 6] = ["function ", "procedure ", "table ", "call ", "block", "-- case"];

/// Each function answers what the reference answered to its calls.
#[test]
fn the_functions_answer_as_the_reference() {
    let text = include_str!("functions.txt");
    let mut lines = text.lines().peekable();
    let mut wrong = Vec::new();
    let (mut kit, _) = running();
    let mut case = 0;
    while let Some(head) = lines.next() {
        let mut body = String::from("\n");
        let is_body = |l: &&str| !l.starts_with("=> ") && !HEADS.iter().any(|h| l.starts_with(h));
        while let Some(l) = lines.next_if(is_body) {
            body.push_str(l);
            body.push('\n');
        }
        let mut expected = Vec::new();
        while let Some(l) = lines.next_if(|l| l.starts_with("=> ")) {
            expected.push(l.to_owned());
        }
        let (kind, rest) = head.split_once(' ').unwrap_or((head, ""));
        kit.notices.borrow_mut().clear();
        // Each statement is a transaction.
        kit.clock.set(kit.clock.get() + 1);
        let result = match kind {
            "--" => {
                case += 1;
                kit = running().0;
                continue;
            }
            "table" => {
                let (name, list) = rest.split_once('(').expect("columns");
                let list = columns(&mut kit.session, list.trim_end_matches(')'));
                let list: Vec<_> = list.iter().map(|(n, t, _)| (&**n, *t)).collect();
                table_with_type(&mut kit, name, &list);
                continue;
            }
            "function" | "procedure" => {
                let is_function = kind == "function";
                let kind = if is_function {
                    pg_proc::PROKIND_FUNCTION
                } else {
                    pg_proc::PROKIND_PROCEDURE
                };
                define(&mut kit.session, PLPGSQL, kind, rest, &body);
                continue;
            }
            "call" => select(&mut kit.session, rest),
            _ => Plpgsql.inline(&mut kit.session, &body).map(|()| Vec::new()),
        };
        let mut given: Vec<_> = kit.notices.borrow().iter().map(line).collect();
        match result {
            Ok(rows) => given.extend(rows.iter().map(|r| format!("=> ROW\t{}", r.join("\t")))),
            Err(e) => given.push(line(&e)),
        }
        if given != expected {
            let (expected, given) = (expected.join("\n"), given.join("\n"));
            wrong.push(format!("case {case}: {head}\n  expected\n{expected}\n  given\n{given}\n"));
        }
    }
    assert!(wrong.is_empty(), "{} wrong in {case} cases\n{}", wrong.len(), wrong.join("\n"));
}

/// What a trigger of a table `tr(id int, v text)` gives.
pub(super) struct Fired {
    pub result: SqlResult<Option<Row>>,
    pub notices: Vec<String>,
    /// The `ctid` of the new row, once it is stored.
    pub ctid: String,
}

pub(super) fn one(id: i32, v: &str) -> Row {
    Row(vec![Some(id.into()), Some(Datum::text(v))])
}

fn fire(body: &str, op: TriggerOp, old: Option<Row>, new: Option<Row>) -> Fired {
    fire_at(body, (op, TriggerWhen::Before), (old, new), TriggerSites::default())
}

/// The same, at a moment and with the places of the rows.
pub(super) fn fire_at(
    body: &str,
    (op, when): (TriggerOp, TriggerWhen),
    (old, new): (Option<Row>, Option<Row>),
    sites: TriggerSites,
) -> Fired {
    let (mut kit, spi) = running();
    let columns = [("id", pg_type::INT4OID), ("v", pg_type::TEXTOID)];
    let table = table_with_type(&mut kit, "tr", &columns);
    // The rows of another table, that nobody says where they are.
    spi.answer("select * from quiet", move |s, _| {
        s.slot::<ResultSites>().0 = vec![RowSite::Unknown];
        Ok(rows(&columns, vec![vec![None, None]]))
    });
    let s = &mut kit.session;
    define(s, PLPGSQL, pg_proc::PROKIND_FUNCTION, "tf() returns trigger", body);
    let oid = sql::function_named(s, "tf").unwrap();
    let relation = s.relation(table).unwrap();
    let mut ctid = String::new();
    if let (Some(new), TriggerWhen::After) = (&new, when) {
        let stored = s.store().insert(s, &relation, new, None).unwrap();
        let WriteOutcome::Done(place) = stored else { panic!("the row is not stored") };
        let row = s.store().fetch(s, &relation, &place).unwrap().unwrap();
        ctid = format!("({},{})", row.ctid.0, row.ctid.1);
        *s.slot::<TriggerPlaces>() = TriggerPlaces { old: None, new: Some(place) };
    }
    let (row, new_row) = if op == TriggerOp::Insert { (new, None) } else { (old, new) };
    let data = Rc::new(TriggerData {
        op,
        when,
        for_each_row: true,
        relation,
        row,
        new_row,
        trigger: Rc::new(Trigger {
            name: "t1".into(),
            arguments: vec!["a".into(), "b c".into()],
            ..Trigger::default()
        }),
        old_rows: None,
        new_rows: None,
        result: RefCell::default(),
    });
    *s.slot::<TriggerSites>() = sites;
    let result = call_with(s, oid, data.clone()).map(|()| data.result.take());
    let notices = kit.notices.borrow().iter().map(|n| n.message.clone()).collect();
    Fired { result, notices, ctid }
}

fn call_with(s: &mut Session, function: Oid, context: Rc<dyn Any>) -> SqlResult<()> {
    let info = s.function(function)?;
    let state = &mut FnState { context: Some(context), ..FnState::default() };
    s.invoke(&mut FnCall { args: &[], collation: Oid::INVALID, info: &info, state }).map(|_| ())
}

#[test]
fn a_trigger_reads_and_changes_its_row() {
    let body = "\nbegin
  raise notice '% % % % % % % %', tg_name, tg_when, tg_level, tg_op, tg_table_name, tg_table_schema, tg_nargs, tg_argv;
  raise notice 'old % new %', old, new;
  if tg_op = 'DELETE' then return old; end if;
  new.v := new.v || '!';
  return new;
end";
    let fired = fire(body, TriggerOp::Insert, None, Some(one(1, "x")));
    let first = |op: &str| format!("t1 BEFORE ROW {op} tr public 2 [0:1]={{a,\"b c\"}}");
    assert_eq!(fired.notices, [first("INSERT"), "old <NULL> new (1,x)".into()]);
    assert_eq!(fired.result, Ok(Some(one(1, "x!"))));
    let fired = fire(body, TriggerOp::Update, Some(one(1, "x!")), Some(one(1, "y")));
    assert_eq!(fired.notices, [first("UPDATE"), "old (1,x!) new (1,y)".into()]);
    assert_eq!(fired.result, Ok(Some(one(1, "y!"))));
    let fired = fire(body, TriggerOp::Delete, Some(one(1, "y!")), None);
    assert_eq!(fired.notices, [first("DELETE"), "old (1,y!) new <NULL>".into()]);
    assert_eq!(fired.result, Ok(Some(one(1, "y!"))));
}

#[test]
fn the_row_of_a_trigger_is_of_its_table() {
    let insert = |body: &str| fire(body, TriggerOp::Insert, None, Some(one(1, "x")));
    assert_eq!(insert("begin return null; end").result, Ok(None));
    let message = "returned row structure does not match the structure of the triggering table";
    let details = [
        ("row(1)", "Number of returned columns (1) does not match expected column count (2)."),
        (
            "row(1, 2)",
            "Returned type integer does not match expected type text in column \"v\" (position 2).",
        ),
    ];
    for (row, detail) in details {
        let e = insert(&format!("begin return {row}; end")).result.unwrap_err();
        assert_eq!((&*e.message, e.fields.detail.as_deref()), (message, Some(detail)));
        assert_eq!(e.fields.context, ["PL/pgSQL function tf() during function exit"]);
    }
    let e = insert("\nbegin\n  return 1;\nend").result.unwrap_err();
    let message = "cannot return non-composite value from function returning composite type";
    assert_eq!(e.message, message);
    assert_eq!(e.fields.context, ["PL/pgSQL function tf() line 3 at RETURN"]);
    let e = insert("begin null; end").result.unwrap_err();
    assert_eq!(e.message, "control reached end of trigger procedure without RETURN");
    let mine = insert("begin tg_op := 'mine'; raise notice '%', tg_op; return null; end");
    assert_eq!(mine.notices, ["mine"]);
}

#[test]
fn an_event_trigger_has_its_event() {
    let (mut kit, _) = running();
    let s = &mut kit.session;
    let body = "begin raise notice '% %', tg_event, tg_tag; end";
    define(s, PLPGSQL, pg_proc::PROKIND_FUNCTION, "ef() returns event_trigger", body);
    let oid = sql::function_named(s, "ef").unwrap();
    let data = EventTriggerData { event: "ddl_command_start".into(), tag: "CREATE TABLE".into() };
    call_with(s, oid, Rc::new(data)).unwrap();
    assert_eq!(kit.notices.borrow()[0].message, "ddl_command_start CREATE TABLE");
}

#[test]
fn a_statement_that_changes_rows_says_how_many() {
    let (mut kit, spi) = running();
    let s = &mut kit.session;
    spi.answer("insert into t values (a, 2)", |_, args| {
        assert_eq!(args, [Some(7.into())]);
        Ok(done("INSERT", 3))
    });
    let returned =
        |n: i32| rows(&[("x", pg_type::INT4OID)], (0..n).map(|i| vec![Some(i.into())]).collect());
    spi.answer("update t set x = 1 returning x", move |_, _| Ok(returned(2)));
    spi.answer("delete from t", |_, _| Ok(done("DELETE", 0)));
    let body = "declare a int := 7; n int; begin
        insert into t values (a, 2);
        get diagnostics n = row_count;
        raise notice '% %', n, found;
        delete from t;
        raise notice '%', found;
        update t set x = 1 returning x into n;
      end";
    // Without `STRICT`, only what changes rows cannot give more than one.
    let e = Plpgsql.inline(s, body).unwrap_err();
    assert_eq!(e.message, "query returned more than one row");
    let hint = "Make sure the query returns a single row, or use LIMIT 1.";
    assert_eq!(e.fields.hint.as_deref(), Some(hint));
    let notices: Vec<_> = kit.notices.borrow().iter().map(|n| n.message.clone()).collect();
    assert_eq!(notices, ["3 t", "f"]);
    let log = spi.log.borrow();
    assert_eq!(
        *log,
        ["insert into t values (a, 2)", "delete from t", "update t set x = 1 returning x"]
    );
}

#[test]
fn a_procedure_ends_the_transaction() {
    let (mut kit, spi) = running();
    Plpgsql.inline(&mut kit.session, "begin commit; rollback and chain; end").unwrap();
    assert_eq!(*spi.log.borrow(), ["COMMIT", "ROLLBACK AND CHAIN"]);
}

#[test]
fn a_loop_keeps_its_cursor_while_it_reads_it() {
    let (mut kit, _) = running();
    let s = &mut kit.session;
    let body = "declare q record; c cursor for values (1), (2), (3); begin
        for q in values (1), (2), (3) loop commit; raise notice '%', q.column1; end loop;
        for r in c loop commit; raise notice '%', r.column1; end loop;
      end";
    Plpgsql.inline(s, body).unwrap();
    let notices: Vec<_> = kit.notices.borrow().iter().map(|n| n.message.clone()).collect();
    assert_eq!(notices, ["1", "2", "3", "1", "2", "3"]);
    let s = &mut kit.session;
    let body = "declare c cursor for values (1); begin for r in c loop close c; end loop; end";
    let e = Plpgsql.inline(s, body).unwrap_err();
    assert_eq!(e.code.as_str(), "24000");
    assert!(e.message.starts_with("cannot drop pinned portal \"<unnamed portal"), "{}", e.message);
    let body = "declare c refcursor; n int; begin
        open c for values (1), (2); commit; fetch c into n; end";
    let e = Plpgsql.inline(s, body).unwrap_err();
    assert_eq!(e.code.as_str(), "34000");
}

/// A name that is of a variable and of a column.
#[test]
fn a_name_of_both_is_of_neither_unless_it_is_said() {
    let (mut kit, _) = running();
    let s = &mut kit.session;
    let mut resolve = |option: &str, name: &str, column: Option<&Node>| {
        let body = format!("{option}\ndeclare id int := 3; begin select id from tr; end");
        define(s, PLPGSQL, pg_proc::PROKIND_FUNCTION, "f() returns void", &body);
        let shape = CallShape { function: sql::last_function(s), ..CallShape::default() };
        let function = function(s, shape).unwrap();
        let types = function.slots.iter().map(|_| Ok((pg_type::INT4OID, -1, Oid::INVALID)));
        let crate::plpgsql::ast::StmtKind::Sql { query, .. } = &function.action.body[0].kind else {
            panic!("not a query")
        };
        let hooks = Variables {
            types: types.collect(),
            names: query.names.clone(),
            text: "select id from tr".into(),
            function: function.clone(),
            used: RefCell::default(),
        };
        let name = ColumnRef { fields: vec![Node::String(name.into())], location: 7 };
        match hooks.pre_column_ref(s, &name).unwrap() {
            Some(_) => Ok("before"),
            None => hooks
                .post_column_ref(s, &name, column)
                .map(|found| if found.is_some() { "after" } else { "no" }),
        }
    };
    let column = Node::Var(Box::default());
    let e = resolve("", "id", Some(&column)).unwrap_err();
    assert_eq!(e.message, "column reference \"id\" is ambiguous");
    let detail = "It could refer to either a PL/pgSQL variable or a table column.";
    assert_eq!((e.fields.detail.as_deref(), e.fields.position), (Some(detail), Some(8)));
    assert_eq!(resolve("", "id", None), Ok("after"));
    assert_eq!(resolve("", "other", Some(&column)), Ok("no"));
    assert_eq!(resolve("#variable_conflict use_variable", "id", Some(&column)), Ok("before"));
    assert_eq!(resolve("#variable_conflict use_column", "id", Some(&column)), Ok("no"));
    assert_eq!(resolve("#variable_conflict use_column", "id", None), Ok("after"));
}

/// `DISCARD PLANS` has the expressions prepared again, with the types their variables have then.
#[test]
fn the_plans_are_made_again_when_the_session_is_asked_to() {
    let (mut kit, _) = running();
    let s = &mut kit.session;
    let body = "declare r record; begin execute q into r; return r.a; end";
    define(s, PLPGSQL, pg_proc::PROKIND_FUNCTION, "f(q text) returns int", body);
    assert_eq!(select(s, "select * from f('select 1 as a')").unwrap().len(), 1);
    let other = "select * from f('select 2::bigint as a')";
    let e = select(s, other).unwrap_err();
    assert_eq!(
        e.message,
        "type of parameter 4 (bigint) does not match that when preparing the plan (integer)"
    );
    s.slot::<PlanResets>().0 += 1;
    assert_eq!(select(s, other).unwrap().len(), 1);
}

/// With `"$user"` in the path, the names are looked for in other schemas when the role is another.
#[test]
fn the_plans_are_made_again_for_a_role_with_a_schema_of_its_own() {
    const ANA: Oid = Oid(20_100);
    let (mut kit, _) = running();
    let s = &mut kit.session;
    let role = PgAuthid { oid: ANA, rolname: "ana".into(), rolsuper: true, ..PgAuthid::default() };
    s.catalog().insert(s, PgAuthid::CATALOG, role.row()).unwrap();
    namespace::create(s, "ana", ANA).unwrap();
    let body = "declare r record; begin execute q into r; return r.a; end";
    define(s, PLPGSQL, pg_proc::PROKIND_FUNCTION, "f(q text) returns int", body);
    s.guc.set("search_path", "\"$user\", public");
    assert_eq!(select(s, "select * from f('select 1 as a')").unwrap().len(), 1);
    let other = "select * from f('select 2::bigint as a')";
    let kept = "type of parameter 4 (bigint) does not match that when preparing the plan (integer)";
    assert_eq!(select(s, other).unwrap_err().message, kept);
    s.user = ANA;
    assert_eq!(select(s, other).unwrap().len(), 1);
}

/// After a `COMMIT` there is no snapshot, and a function that an expression calls can read.
#[test]
fn an_expression_has_a_snapshot_after_a_commit() {
    let (mut kit, _) = running();
    let s = &mut kit.session;
    let language = pg_language::INTERNALLANGUAGE_ID;
    let g = Definition { name: "g", result: pg_type::INT4OID, language, ..Definition::default() };
    let oid = Definition { body: "reads", ..g }.create(s);
    let row = s.need(CacheId::Procoid, &[oid.into()]).unwrap();
    let row = row.with(pg_proc::PROVOLATILE, Some(pg_proc::PROVOLATILE_IMMUTABLE.into()));
    s.catalog().update(s, pg_proc::PROCEDURE_RELATION_ID, row).unwrap();
    s.slot::<ActiveSnapshots>().0 = Some(0);
    Plpgsql.inline(s, "declare x int; begin commit; x := g(); end").unwrap();
    assert_eq!(*s.slot::<ActiveSnapshots>(), ActiveSnapshots(Some(0)));
}

/// Gives a table and its type another name.
fn rename(s: &mut Session, table: Oid, name: &str) {
    let catalog = s.catalog();
    let class = s.need(CacheId::Reloid, &[table.into()]).unwrap();
    let of = s.need(CacheId::Typeoid, &[class.oid(pg_class::RELTYPE).unwrap().into()]).unwrap();
    let of = of.with(pg_type::TYPNAME, Some(name.into()));
    catalog.update(s, pg_type::TYPE_RELATION_ID, of).unwrap();
    let class = class.with(pg_class::RELNAME, Some(name.into()));
    catalog.update(s, pg_class::RELATION_RELATION_ID, class).unwrap();
}

/// A function already compiled looks the type of a record up again, by the name it was declared with.
#[test]
fn the_type_of_a_record_is_looked_up_again_when_it_changes() {
    let (mut kit, _) = running();
    let columns = [("f1", pg_type::INT4OID)];
    let table = table_with_type(&mut kit, "m2", &columns);
    let s = &mut kit.session;
    for (name, of) in [("f", "m2"), ("k", "m2%rowtype")] {
        let body = format!("declare r {of}; begin r.f1 := x; return r.f1; end");
        define(s, PLPGSQL, pg_proc::PROKIND_FUNCTION, &format!("{name}(x int) returns int"), &body);
    }
    let call = |s: &mut Session, name: &str| select(s, &format!("select * from {name}(3)"));
    let fails = |s: &mut Session, message: &str| {
        for name in ["f", "k"] {
            let e = call(s, name).unwrap_err();
            let context = format!("PL/pgSQL function {name}(integer) line 1 at assignment");
            assert_eq!((&*e.message, &e.fields.context[..]), (message, &[context][..]));
        }
    };
    assert_eq!(
        (call(s, "f").unwrap(), call(s, "k").unwrap()),
        (vec![vec!["3".into()]], vec![vec!["3".into()]])
    );
    rename(s, table, "m3");
    fails(s, "type \"m2\" does not exist");
    let row = s.need(CacheId::Typeoid, &[pg_type::INT4OID.into()]).unwrap();
    let catalog = s.catalog();
    let oid = catalog.new_oid(s, pg_type::TYPE_RELATION_ID).unwrap();
    let row = row.with(pg_type::OID, Some(oid.into())).with(pg_type::TYPNAME, Some("m2".into()));
    catalog.insert(s, pg_type::TYPE_RELATION_ID, row.clone()).unwrap();
    fails(s, "type m2 is not composite");
    let row = row.with(pg_type::TYPNAME, Some("m4".into()));
    catalog.update(s, pg_type::TYPE_RELATION_ID, row).unwrap();
    table_with_type(&mut kit, "m2", &[("f0", pg_type::TEXTOID), columns[0]]);
    let s = &mut kit.session;
    assert_eq!(
        (call(s, "f").unwrap(), call(s, "k").unwrap()),
        (vec![vec!["3".into()]], vec![vec!["3".into()]])
    );
}

/// The value of a function that the planner works out goes when another function takes its place.
#[test]
fn an_expression_is_made_again_when_its_function_changes() {
    let (mut kit, _) = running();
    let s = &mut kit.session;
    define(s, PLPGSQL, pg_proc::PROKIND_FUNCTION, "g() returns int", "begin return 1; end");
    let change = |s: &mut Session, column: i16, value: Datum| {
        let oid = sql::function_named(s, "g").unwrap();
        let row = s.need(CacheId::Procoid, &[oid.into()]).unwrap().with(column, Some(value));
        s.catalog().update(s, pg_proc::PROCEDURE_RELATION_ID, row).unwrap();
    };
    change(s, pg_proc::PROVOLATILE, pg_proc::PROVOLATILE_IMMUTABLE.into());
    let body = "begin return g(); end";
    define(s, PLPGSQL, pg_proc::PROKIND_FUNCTION, "f() returns int", body);
    assert_eq!(select(s, "select * from f()").unwrap(), [["1"]]);
    change(s, pg_proc::PROSRC, "begin return 2; end".into());
    assert_eq!(select(s, "select * from f()").unwrap(), [["2"]]);
}

/// The columns of a record are those its type had when it got its row.
#[test]
fn a_record_of_before_a_change_of_its_type_is_not_one_of_after() {
    let (mut kit, spi) = running();
    let (one, two) = (("f1", pg_type::INT4OID), ("f2", pg_type::INT4OID));
    let table = table_with_type(&mut kit, "mv", &[one, two]);
    spi.answer("select 1, 2", move |_, _| Ok(rows(&[one, two], vec![vec![Some(1.into()); 2]])));
    spi.answer("select 3", move |_, _| Ok(rows(&[one], vec![vec![Some(3.into())]])));
    // Takes the second column out.
    spi.answer("alter table mv", move |s, _| {
        let catalog = s.catalog();
        let key = [(pg_attribute::ATTRELID, table.into()), (pg_attribute::ATTNUM, 2i16.into())];
        let row = catalog.scan(s, pg_attribute::ATTRIBUTE_RELATION_ID, &key)?.remove(0);
        let row = row
            .with(pg_attribute::ATTISDROPPED, Some(true.into()))
            .with(pg_attribute::ATTTYPID, Some(Oid::INVALID.into()));
        catalog.update(s, pg_attribute::ATTRIBUTE_RELATION_ID, row)?;
        Ok(done("ALTER TABLE", 0))
    });
    let mut run = |after: &str| {
        kit.notices.borrow_mut().clear();
        let body = format!("declare r1 mv; r2 mv; r3 mv; begin {after} end");
        let result = Plpgsql.inline(&mut kit.session, &body);
        let notices: Vec<_> = kit.notices.borrow().iter().map(|n| n.message.clone()).collect();
        (result, notices)
    };
    let read = "execute 'select 1, 2' into r1;";
    let (result, notices) = run(&format!(
        "{read} r3 := r1; execute 'alter table mv'; r3 := r1; raise notice '%', r3.f2;
         execute 'select 3' into r2; r2 := r1;"
    ));
    let e = result.unwrap_err();
    assert_eq!(notices, ["1"]);
    assert_eq!(e.message, "assigned value is incompatible with the variable's type");
    let detail = "A variable can retain the type definition established when it was first used.";
    assert_eq!(e.fields.detail.as_deref(), Some(detail));
}

/// The tag of `CREATE TABLE AS` is that of a `SELECT`, and it gives no rows to anyone.
#[test]
fn a_statement_that_makes_a_table_gives_no_rows() {
    let (mut kit, spi) = running();
    spi.answer("create table made as select 1 as x", |_, _| Ok(done("SELECT", 1)));
    let s = &mut kit.session;
    let body = "begin create table made as select 1 as x; raise notice '%', found; end";
    Plpgsql.inline(s, body).unwrap();
    assert_eq!(kit.notices.borrow()[0].message, "f");
}

/// Notes a version in the columns of a table from one on, as a change of the type of a column does.
fn set_version(s: &mut Session, table: Oid, from: i16, version: u64) -> SqlResult<()> {
    let catalog = s.catalog();
    let filter = [(pg_attribute::ATTRELID, table.into())];
    for row in catalog.scan(s, pg_attribute::ATTRIBUTE_RELATION_ID, &filter)? {
        if row.need(pg_attribute::ATTNUM)?.as_i16()? >= from {
            let options = vec![Some(Datum::text(format!("pg_attver={version}")))];
            let layout = s.type_info(pg_type::TEXTOID)?.layout;
            let options = Array::vector(pg_type::TEXTOID, options).to_datum(layout)?;
            let row = row.with(pg_attribute::ATTOPTIONS, Some(options));
            catalog.update(s, pg_attribute::ATTRIBUTE_RELATION_ID, row)?;
        }
    }
    Ok(())
}

/// A value of a type and the columns of a record have to be of the same version. What is expected is what the reference
/// gave.
#[test]
fn a_record_is_not_taken_apart_with_the_columns_of_another_version() {
    const OLD: &str = "row type of datum tuple was altered after the datum's creation";
    const NEW: &str = "using outdated tuple descriptor when deforming row type";
    let cases = [
        ("r1 := r1; alter table mv; raise notice '%', r1;", Err(OLD)),
        ("alter table mv; raise notice '%', r1.f2;", Ok("2")),
        ("alter table mv; r3 := r1; raise notice '%', r3.f2;", Ok("2")),
        (
            "alter table mv; execute 'select 1, 2' into r2; r1 := r2; raise notice '%', r1;",
            Err(OLD),
        ),
        (
            "alter table mv; execute 'select 1, 2' into r2; r1 := (r2); raise notice '%', r2;",
            Ok("(1,2)"),
        ),
        ("alter table mv; r2 := r1; raise notice '%', r2;", Err(OLD)),
        ("alter table mv; execute 'select v' into r3; r1 := r3.v;", Err(NEW)),
        (
            "alter table mv; execute 'select v' into r3; r2 := r3.v; raise notice '%', r2;",
            Ok("(1,2)"),
        ),
        ("alter table mv; r1.f1 := 5; r2 := r1; raise notice '%', r2;", Err(OLD)),
    ];
    for (body, expected) in cases {
        let (mut kit, spi) = running();
        let (one, two) = (("f1", pg_type::INT4OID), ("f2", pg_type::INT4OID));
        let table = table_with_type(&mut kit, "mv", &[one, two]);
        set_version(&mut kit.session, table, 1, 3).unwrap();
        let values = vec![Some(1.into()), Some(2.into())];
        let row = values.clone();
        spi.answer("select 1, 2", move |_, _| Ok(rows(&[one, two], vec![row.clone()])));
        spi.answer("select v", move |s, _| {
            let mv = s.relation(table)?.desc.clone();
            let value = teseladb_rel_core::record::form(s, &mv, Row(values.clone()))?;
            Ok(rows(&[("v", mv.type_oid)], vec![vec![Some(value)]]))
        });
        spi.answer("alter table mv", move |s, _| {
            set_version(s, table, 2, 9).map(|()| done("ALTER TABLE", 0))
        });
        let head = "declare r1 mv; r2 mv; r3 record; begin execute 'select 1, 2' into r1; ";
        let result = Plpgsql.inline(&mut kit.session, &format!("{head}{body} end"));
        let given = match &result {
            Ok(()) => Ok(kit.notices.borrow().last().unwrap().message.clone()),
            Err(e) => Err(e.message.clone()),
        };
        assert_eq!(given.as_deref().map_err(|e| &**e), expected, "{body}");
    }
}
