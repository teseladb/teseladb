use teseladb_rel_core::fmgr::{FnCall, FnState};
use teseladb_rel_core::ids::{pg_language, pg_proc};
use teseladb_rel_core::{Attribute, TupleDesc};
use teseladb_rel_nodes::{
    CmdType, FuncExpr, Node, Param, RangeTblFunction, SetOperationStmt, TargetEntry, Var, to_text,
};

use super::*;
use crate::double::cases::{columns, define, line, select};
use crate::double::{running, table_with_type};

const HEADS: [&str; 4] = ["function ", "table ", "call ", "-- case"];

/// Each function answers what the reference answered to its definition and to its calls.
#[test]
fn the_functions_answer_as_the_reference() {
    let mut lines = include_str!("functions.txt").lines().peekable();
    let mut wrong = Vec::new();
    let mut kit = running().0;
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
        let (kind, rest) = head.split_once(' ').expect("a word");
        kit.notices.borrow_mut().clear();
        kit.clock.set(kit.clock.get() + 1);
        let s = &mut kit.session;
        let result = match kind {
            "--" => {
                case += 1;
                kit = running().0;
                continue;
            }
            "table" => {
                let (name, list) = rest.split_once('(').expect("columns");
                let list = columns(s, list.trim_end_matches(')'));
                let list: Vec<_> = list.iter().map(|(n, t, _)| (&**n, *t)).collect();
                table_with_type(&mut kit, name, &list);
                continue;
            }
            "function" => {
                let (language, kind) = (pg_language::SQLLANGUAGE_ID, pg_proc::PROKIND_FUNCTION);
                let function = define(s, language, kind, rest, &body);
                SqlLanguage.validate(s, function).map(|()| Vec::new())
            }
            _ => select(s, rest),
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

fn target(resno: i16, vartype: Oid) -> Node {
    let var = Var { varno: 1, varattno: resno, vartype, ..Var::default() };
    let expr = Some(Node::Var(Box::new(var)));
    let resname = Some(format!("c{resno}"));
    Node::TargetEntry(Box::new(TargetEntry { expr, resno, resname, ..TargetEntry::default() }))
}

fn types(s: &mut Session, list: &[Node]) -> Vec<Oid> {
    let mut found = Vec::new();
    for node in list {
        let Node::TargetEntry(t) = node else { panic!("{node:?}") };
        found.push(expr_type(s, t.expr.as_ref().unwrap()).unwrap());
    }
    found
}

fn two_columns(dropped: bool) -> Expected {
    let column = |name: &str, oid| Attribute::new(name, oid, -1, Oid::INVALID);
    let mut columns = vec![column("a", pg_type::TEXTOID), column("b", pg_type::TEXTOID)];
    if dropped {
        let gone = Attribute { dropped: true, ..column("gone", Oid::INVALID) };
        columns.insert(1, gone);
    }
    Expected {
        oid: pg_type::RECORDOID,
        desc: Some(Rc::new(TupleDesc::new(columns))),
        kind: pg_proc::PROKIND_FUNCTION,
    }
}

#[test]
fn what_a_statement_returns_becomes_the_result() {
    use pg_type::{INT4OID, TEXTOID};
    let (mut kit, _) = running();
    let s = &mut kit.session;
    let returning_list = vec![target(1, INT4OID), target(2, TEXTOID)];
    let command_type = CmdType::CmdInsert;
    let insert = Query { command_type, can_set_tag: true, returning_list, ..Query::default() };
    // What a rule adds after it gives nothing.
    let mut queries = [insert, Query { command_type, ..Query::default() }];
    assert_eq!(check_retval(s, &mut queries, &two_columns(true), false), Ok(true));
    assert_eq!(types(s, &queries[0].returning_list), [TEXTOID, TEXTOID]);
    assert_eq!(queries[0].command_type, command_type);
}

#[test]
fn a_query_that_cannot_change_goes_inside_another() {
    use pg_type::{INT4OID, TEXTOID};
    let (mut kit, _) = running();
    let s = &mut kit.session;
    let union = Query {
        command_type: CmdType::CmdSelect,
        can_set_tag: true,
        target_list: vec![target(1, INT4OID), target(2, TEXTOID)],
        set_operations: Some(Node::SetOperationStmt(Box::<SetOperationStmt>::default())),
        ..Query::default()
    };
    let mut queries = [union.clone()];
    assert_eq!(check_retval(s, &mut queries, &two_columns(true), true), Ok(true));
    let [outer] = &queries;
    assert_eq!(types(s, &outer.target_list), [TEXTOID, INT4OID, TEXTOID]);
    let Node::RangeTblEntry(table) = &outer.rtable[0] else { panic!("no table") };
    assert_eq!(table.subquery.as_deref(), Some(&union));
    let names = &table.eref.as_ref().unwrap().colnames;
    assert_eq!(names[..], [Node::string("c1"), Node::string("c2")]);
}

/// A function that keeps its statements analyzed, as `BEGIN ATOMIC` and `RETURN` do.
#[test]
fn a_body_already_analyzed_runs() {
    let (mut kit, _) = running();
    let s = &mut kit.session;
    let (language, kind) = (pg_language::SQLLANGUAGE_ID, pg_proc::PROKIND_FUNCTION);
    let oid = define(s, language, kind, "f(a int) returns int", "");
    let param =
        Param { paramid: 1, paramtype: pg_type::INT4OID, paramtypmod: -1, ..Param::default() };
    let expr = Some(Node::Param(Box::new(param)));
    let entry = TargetEntry { expr, resno: 1, ..TargetEntry::default() };
    let query = Query {
        command_type: CmdType::CmdSelect,
        can_set_tag: true,
        target_list: vec![Node::TargetEntry(Box::new(entry))],
        ..Query::default()
    };
    let query = Node::Query(Box::new(query));
    let atomic = Node::List(vec![Node::List(vec![query.clone(), query.clone()])]);
    for body in [query, atomic] {
        let row = s.need(CacheId::Procoid, &[oid.into()]).unwrap();
        let row = row.with(pg_proc::PROSQLBODY, Some(Datum::text(to_text(&body))));
        s.catalog().update(s, pg_proc::PROCEDURE_RELATION_ID, row).unwrap();
        SqlLanguage.validate(s, oid).unwrap();
        assert_eq!(select(s, "select f(7)").unwrap(), [["7"]]);
    }
}

/// A function calls another whose definition changes between two calls.
#[test]
fn a_new_definition_is_seen_by_the_next_call() {
    let (mut kit, _) = running();
    let s = &mut kit.session;
    let (language, kind) = (pg_language::SQLLANGUAGE_ID, pg_proc::PROKIND_FUNCTION);
    let inner = define(s, language, kind, "g() returns int", "select 1");
    define(s, language, kind, "f() returns int", "select g()");
    assert_eq!(select(s, "select f()").unwrap(), [["1"]]);
    let row = s.need(CacheId::Procoid, &[inner.into()]).unwrap();
    let row = row.with(pg_proc::PROSRC, Some(Datum::text("select 2")));
    s.catalog().update(s, pg_proc::PROCEDURE_RELATION_ID, row).unwrap();
    assert_eq!(select(s, "select f()").unwrap(), [["2"]]);
}

#[test]
fn a_block_cannot_be_of_sql() {
    let (mut kit, _) = running();
    let e = SqlLanguage.inline(&mut kit.session, "select 1").unwrap_err();
    assert_eq!(e.message, "language \"sql\" does not support inline code execution");
}

/// A function that returns a set of `void` does not say what its columns are, as it has none.
#[test]
fn a_set_of_void_has_no_columns_to_say() {
    let mut kit = running().0;
    let s = &mut kit.session;
    let (language, kind) = (pg_language::SQLLANGUAGE_ID, pg_proc::PROKIND_FUNCTION);
    let function = define(s, language, kind, "f() returns setof void", "select 1");
    let info = s.function(function).unwrap();
    let column = Attribute::new("f", pg_type::VOIDOID, -1, Oid::INVALID);
    let wanted = TupleDesc { attributes: vec![column], ..TupleDesc::default() };
    let mut state = FnState::default();
    state.set.desc = Some(Rc::new(wanted));
    let mut call = FnCall { args: &[], collation: Oid::INVALID, info: &info, state: &mut state };
    assert!(s.invoke(&mut call).unwrap().is_none());
    assert!(state.set.desc.is_none());
    assert!(state.set.rows.is_some_and(|rows| rows.is_empty()));
}

/// The query of a function of the `FROM`, by the types of what it gives.
fn table_types(
    s: &mut Session,
    (head, body): (&str, &str),
    columns: &[(&str, Oid)],
) -> SqlResult<Option<Vec<Oid>>> {
    let (language, kind) = (pg_language::SQLLANGUAGE_ID, pg_proc::PROKIND_FUNCTION);
    let funcid = define(s, language, kind, head, body);
    let row = s.need(CacheId::Procoid, &[funcid.into()])?;
    let funcresulttype = row.oid(pg_proc::PRORETTYPE)?;
    let call = FuncExpr { funcid, funcresulttype, funcretset: true, ..FuncExpr::default() };
    let function = RangeTblFunction {
        funcexpr: Some(Node::FuncExpr(Box::new(call))),
        funccolnames: columns.iter().map(|(name, _)| Node::string(*name)).collect(),
        funccoltypes: columns.iter().map(|(_, oid)| Node::OidItem(*oid)).collect(),
        funccoltypmods: vec![Node::IntItem(-1); columns.len()],
        funccolcollations: vec![Node::OidItem(Oid::INVALID); columns.len()],
        ..RangeTblFunction::default()
    };
    Ok(table(s, &function)?.map(|query| types(s, &query.target_list)))
}

#[test]
fn a_function_of_the_from_gives_its_query() {
    use pg_type::{INT4OID, TEXTOID};
    let mut kit = running().0;
    let s = &mut kit.session;
    let one = |s: &mut Session, head, body| table_types(s, (head, body), &[]).unwrap();
    assert_eq!(one(s, "a() returns setof int", "select 1"), Some(vec![INT4OID]));
    // The columns become those the function says.
    assert_eq!(one(s, "b() returns setof text", "select 1"), Some(vec![TEXTOID]));
    let head = "c(out x int, out y text) returns setof record";
    assert_eq!(one(s, head, "select 1, 2"), Some(vec![INT4OID, TEXTOID]));
    // Those of a record are said by the call.
    let columns = [("x", TEXTOID), ("y", INT4OID)];
    let record = ("d() returns setof record", "select 1, 2");
    assert_eq!(table_types(s, record, &columns).unwrap(), Some(vec![TEXTOID, INT4OID]));
    // Two statements, and one that is not a SELECT.
    assert_eq!(one(s, "e() returns setof int", "select 1; select 2"), None);
    // What it gives is not what it says.
    let wrong = table_types(s, ("g() returns setof int", "select 1, 2"), &[]).unwrap_err();
    assert_eq!(wrong.code, states::INVALID_FUNCTION_DEFINITION);
}
