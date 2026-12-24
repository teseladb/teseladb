//! The texts of the queries and of the objects that a file has, written again.

use teseladb_rel_catalog::forms::{Form, PgAttrdef, PgProc};
use teseladb_rel_catalog::lsyscache::get_function;
use teseladb_rel_catalog::syscache::object_row;
use teseladb_rel_core::functions as f;
use teseladb_rel_core::{Datum, Oid, Session, SqlResult};
use teseladb_rel_nodes::{CmdType, Node, Query, to_text};
use teseladb_rel_parse::deparse::{PrettyFlags, deparse_query};

use super::replay::{Replay, error_text, text};

/// The number of a function that no session has.
const BODY: Oid = Oid(4_000_000_000);

/// The text of a query as the body of a function.
fn body(s: &mut Session, query: &Query) -> SqlResult<String> {
    let queries = Node::List(vec![Node::from(query.clone())]);
    let form = PgProc {
        oid: BODY,
        proname: "written".into(),
        prosqlbody: Some(to_text(&Node::List(vec![queries]))),
        ..get_function(s, f::F_NOW)?
    };
    let catalog = s.catalog();
    catalog.insert(s, PgProc::CATALOG, form.row())?;
    let written = s.call(f::F_PG_GET_FUNCTION_SQLBODY, Oid::INVALID, &[Some(BODY.into())]);
    catalog.delete(s, PgProc::CATALOG, &form.row())?;
    written?.map_or(Ok(String::new()), |t| t.as_str().map(str::to_owned))
}

/// The query with the names that the columns of a view over it have: all the queries of a set operation have those of the
/// first one.
fn of_view(query: &Query) -> Query {
    let mut query = query.clone();
    let names: Vec<_> = query.target_list.iter().map(target_name).collect();
    name_arms(&mut query, &names);
    query
}

fn target_name(target: &Node) -> Option<String> {
    let Node::TargetEntry(entry) = target else { panic!("not a column") };
    entry.resname.clone()
}

fn name_arms(query: &mut Query, names: &[Option<String>]) {
    if query.set_operations.is_none() {
        return;
    }
    for table in &mut query.rtable {
        let Node::RangeTblEntry(entry) = table else { panic!("not a table") };
        let Some(arm) = &mut entry.subquery else { continue };
        for (target, name) in arm.target_list.iter_mut().zip(names) {
            let Node::TargetEntry(entry) = target else { panic!("not a column") };
            entry.resname = name.clone();
        }
        name_arms(arm, names);
    }
}

/// What a function of SQL writes of an object.
fn definition(s: &mut Session, what: &str, oid: Oid) -> SqlResult<String> {
    let object = || Some(Datum::from(oid));
    let (function, args) = match what {
        "rule" => (f::F_PG_GET_RULEDEF_OID, vec![object()]),
        "rulep" => (f::F_PG_GET_RULEDEF_OID_BOOL, vec![object(), Some(true.into())]),
        "view" => (f::F_PG_GET_VIEWDEF_OID, vec![object()]),
        "viewp" => (f::F_PG_GET_VIEWDEF_OID_BOOL, vec![object(), Some(true.into())]),
        "vieww" => (f::F_PG_GET_VIEWDEF_OID_INT4, vec![object(), Some(40.into())]),
        "partcon" => (f::F_PG_GET_PARTITION_CONSTRAINTDEF, vec![object()]),
        "index" => (f::F_PG_GET_INDEXDEF_OID, vec![object()]),
        "indexp" => {
            let args = vec![object(), Some(0.into()), Some(true.into())];
            (f::F_PG_GET_INDEXDEF_OID_INT4_BOOL, args)
        }
        "index1" => {
            let args = vec![object(), Some(1.into()), Some(false.into())];
            (f::F_PG_GET_INDEXDEF_OID_INT4_BOOL, args)
        }
        "con" => (f::F_PG_GET_CONSTRAINTDEF_OID, vec![object()]),
        "conp" => (f::F_PG_GET_CONSTRAINTDEF_OID_BOOL, vec![object(), Some(true.into())]),
        "trigger" => (f::F_PG_GET_TRIGGERDEF_OID, vec![object()]),
        "triggerp" => (f::F_PG_GET_TRIGGERDEF_OID_BOOL, vec![object(), Some(true.into())]),
        "partkey" => (f::F_PG_GET_PARTKEYDEF, vec![object()]),
        "stat" => (f::F_PG_GET_STATISTICSOBJDEF, vec![object()]),
        "statcols" => (f::F_PG_GET_STATISTICSOBJDEF_COLUMNS, vec![object()]),
        "statexprs" => (f::F_PG_GET_STATISTICSOBJDEF_EXPRESSIONS, vec![object()]),
        "func" => (f::F_PG_GET_FUNCTIONDEF, vec![object()]),
        "funcargs" => (f::F_PG_GET_FUNCTION_ARGUMENTS, vec![object()]),
        "funcid" => (f::F_PG_GET_FUNCTION_IDENTITY_ARGUMENTS, vec![object()]),
        "funcres" => (f::F_PG_GET_FUNCTION_RESULT, vec![object()]),
        "funcdef1" => (f::F_PG_GET_FUNCTION_ARG_DEFAULT, vec![object(), Some(1.into())]),
        "funcdef2" => (f::F_PG_GET_FUNCTION_ARG_DEFAULT, vec![object(), Some(2.into())]),
        "def" | "defp" => {
            let row = object_row(s, PgAttrdef::CATALOG, oid)?.expect("a default");
            let row = PgAttrdef::of(&row)?;
            let mut args = vec![Some(row.adbin.as_str().into()), Some(row.adrelid.into())];
            if what == "def" {
                (f::F_PG_GET_EXPR_PG_NODE_TREE_OID, args)
            } else {
                args.push(Some(true.into()));
                (f::F_PG_GET_EXPR_PG_NODE_TREE_OID_BOOL, args)
            }
        }
        other => panic!("not a definition: {other}"),
    };
    let mut found = s.call(function, Oid::INVALID, &args)?;
    if what == "statexprs" {
        found = s.call(f::F_ARRAY_OUT, Oid::INVALID, &[found])?;
    }
    found.map_or(Ok("(null)".into()), |t| Ok(String::from_utf8_lossy(t.as_bytes()?).into_owned()))
}

/// What a line of the file has: what it is, the text written now and the one of the reference.
pub fn texts(replay: &mut Replay, line: &str) -> Vec<(String, String, String)> {
    let parts: Vec<&str> = line.split('\t').collect();
    let written = |found: SqlResult<String>| found.unwrap_or_else(error_text);
    if let ["!", what, oid, expected] = parts[..] {
        let oid = Oid(oid.parse().expect("a number"));
        let found = written(definition(&mut replay.kit.session, what, oid));
        return vec![(format!("{what} {oid}"), found, text(expected).unwrap_or_default())];
    }
    let [_, _, place, statement, of_body, view, pretty_view] = parts[..] else {
        panic!("not a statement: {line}")
    };
    let statement = text(statement).unwrap_or_default();
    let query = match replay.analyze(&statement, false) {
        Ok(query) => query,
        Err(e) => return vec![(format!("{place} analysis"), error_text(e), String::new())],
    };
    let s = &mut replay.kit.session;
    let mut texts = Vec::new();
    if let Some(expected) = text(of_body) {
        texts.push((format!("{place} body"), written(body(s, &query)), expected));
    }
    let views = [(view, PrettyFlags::INDENT), (pretty_view, PrettyFlags::asked(true))];
    for (expected, flags) in views {
        if let Some(expected) = text(expected)
            && query.command_type == CmdType::CmdSelect
        {
            let found = deparse_query(s, &of_view(&query), flags).map(|text| text + ";");
            texts.push((format!("{place} view"), written(found), expected));
        }
    }
    texts
}
