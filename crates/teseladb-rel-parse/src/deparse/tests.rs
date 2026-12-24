//! What the functions of SQL answer when there is nothing to write, and the functions of the initial catalogs. The
//! answers are those of the reference.

use teseladb_rel_core::functions as f;
use teseladb_rel_core::{Datum, Oid, Session, SqlState, states};
use teseladb_rel_nodes::explain::{PlanPlace, PlanStyle};
use teseladb_rel_nodes::{
    Alias, Bitmapset, LookupJoin, NestLoop, NestLoopParam, Node, Param, ParamKind, PlannedStmt,
    Query, RTEKind, RangeTblEntry, SeqScan, Var, to_text,
};

use super::{PrettyFlags, deparse, deparse_expr, index_command, partition_text, plan_texts};
use crate::analyze::testing::kit;

const RELATIONS: Oid = Oid(1259);

fn call(
    s: &mut Session,
    function: Oid,
    args: Vec<Datum>,
) -> Result<Option<String>, (SqlState, String)> {
    let args: Vec<_> = args.into_iter().map(Some).collect();
    match s.call(function, Oid::INVALID, &args) {
        Ok(found) => Ok(found.map(|t| t.as_str().unwrap().to_owned())),
        Err(e) => Err((e.code, e.message.to_string())),
    }
}

#[test]
fn what_does_not_exist_has_no_text() {
    let s = &mut kit().session;
    for (function, oid) in [
        (f::F_PG_GET_VIEWDEF_OID, RELATIONS),
        (f::F_PG_GET_RULEDEF_OID, Oid(1)),
        (f::F_PG_GET_INDEXDEF_OID, Oid(1)),
        (f::F_PG_GET_TRIGGERDEF_OID, Oid(1)),
        (f::F_PG_GET_CONSTRAINTDEF_OID, Oid(1)),
        (f::F_PG_GET_PARTKEYDEF, RELATIONS),
        (f::F_PG_GET_STATISTICSOBJDEF, Oid(1)),
        (f::F_PG_GET_STATISTICSOBJDEF_EXPRESSIONS, Oid(1)),
        (f::F_PG_GET_FUNCTIONDEF, Oid(1)),
        (f::F_PG_GET_FUNCTION_RESULT, Oid(1)),
        (f::F_PG_GET_PARTITION_CONSTRAINTDEF, RELATIONS),
        (f::F_PG_GET_FUNCTION_SQLBODY, f::F_NOW),
    ] {
        assert_eq!(call(s, function, vec![oid.into()]), Ok(None), "{function}");
    }
    let unknown = call(s, f::F_PG_GET_USERBYID, vec![Oid(99999).into()]);
    assert_eq!(unknown, Ok(Some("unknown (OID=99999)".into())));
    assert_eq!(partition_text(s, RELATIONS, "a").unwrap(), "");
    assert!(index_command(s, Oid(1)).is_err());
}

#[test]
fn what_cannot_be_written_is_refused() {
    let s = &mut kit().session;
    let refused = |code, message: &str| Err((code, message.to_owned()));
    let count = call(s, f::F_PG_GET_FUNCTIONDEF, vec![f::F_COUNT_.into()]);
    assert_eq!(count, refused(states::WRONG_OBJECT_TYPE, "\"count\" is an aggregate function"));
    let name = call(s, f::F_PG_GET_VIEWDEF_TEXT, vec!["a..b".into()]);
    assert_eq!(name, refused(states::INVALID_NAME, "invalid name syntax"));
    let schema = call(s, f::F_PG_GET_VIEWDEF_TEXT, vec!["nope.nothing".into()]);
    assert_eq!(schema, refused(states::INVALID_SCHEMA_NAME, "schema \"nope\" does not exist"));
    let column = call(s, f::F_PG_GET_SERIAL_SEQUENCE, vec!["pg_class".into(), "Q".into()]);
    let message = "column \"Q\" of relation \"pg_class\" does not exist";
    assert_eq!(column, refused(states::UNDEFINED_COLUMN, message));

    let var = |varno| to_text(&Node::from(Var { varno, varattno: 1, ..Var::default() }));
    let query = to_text(&Node::List(vec![Node::from(Query::default())]));
    for (tree, table, message) in [
        (query, 0, "input is a query, not an expression"),
        (var(1), 0, "expression contains variables"),
        (var(2), 1259, "expression contains variables of more than one relation"),
    ] {
        let found = call(
            s,
            f::F_PG_GET_EXPR_PG_NODE_TREE_OID,
            vec![tree.as_str().into(), Oid(table).into()],
        );
        assert_eq!(found, refused(states::INVALID_PARAMETER_VALUE, message));
    }
    let gone = vec![var(1).as_str().into(), Oid(1).into()];
    assert_eq!(call(s, f::F_PG_GET_EXPR_PG_NODE_TREE_OID, gone), Ok(None));
}

#[test]
fn the_functions_of_the_catalogs_are_written_as_the_command_that_makes_them() {
    let s = &mut kit().session;
    let now = "CREATE OR REPLACE FUNCTION pg_catalog.now()\n RETURNS timestamp with time zone\n \
               LANGUAGE internal\n STABLE PARALLEL SAFE STRICT\nAS $function$now$function$\n";
    let series = "CREATE OR REPLACE FUNCTION pg_catalog.generate_series(integer, integer)\n \
                  RETURNS SETOF integer\n LANGUAGE internal\n IMMUTABLE PARALLEL SAFE STRICT \
                  SUPPORT generate_series_int4_support\n\
                  AS $function$generate_series_int4$function$\n";
    let arguments = f::F_PG_GET_FUNCTION_ARGUMENTS;
    for (function, of, expected) in [
        (f::F_PG_GET_FUNCTIONDEF, f::F_NOW, now),
        (f::F_PG_GET_FUNCTIONDEF, f::F_GENERATE_SERIES_INT4_INT4, series),
        (arguments, f::F_RANK_ANY, "VARIADIC \"any\" ORDER BY VARIADIC \"any\""),
        (arguments, f::F_PERCENTILE_CONT_FLOAT8_INTERVAL, "double precision ORDER BY interval"),
        (f::F_PG_GET_FUNCTION_RESULT, f::F_PG_LOCK_STATUS, "SETOF record"),
        (
            f::F_PG_GET_FUNCTION_IDENTITY_ARGUMENTS,
            f::F_JSONB_PATH_EXISTS,
            "target jsonb, path jsonpath, vars jsonb, silent boolean",
        ),
    ] {
        assert_eq!(call(s, function, vec![of.into()]), Ok(Some(expected.into())));
    }
    for (number, expected) in [(3, Some("'{}'::jsonb")), (1, None), (0, None), (5, None)] {
        let args = vec![f::F_JSONB_PATH_EXISTS.into(), number.into()];
        let found = call(s, f::F_PG_GET_FUNCTION_ARG_DEFAULT, args);
        assert_eq!(found, Ok(expected.map(str::to_owned)));
    }
}

#[test]
fn an_expression_is_over_the_columns_of_its_relation() {
    let s = &mut kit().session;
    let column = Node::from(Var { varno: 1, varattno: 2, ..Var::default() });
    assert_eq!(deparse(s, &column, RELATIONS, false).unwrap(), "relname");
    assert_eq!(deparse(s, &column, RELATIONS, true).unwrap(), "pg_class.relname");
    let found = deparse_expr(s, &column, Some(RELATIONS), PrettyFlags::default());
    assert_eq!(found.unwrap(), "relname");
    assert!(deparse(s, &column, Oid::INVALID, false).is_err());
}

/// A table of a plan, with its name in it.
fn entry(relid: Oid, name: &str) -> Node {
    let eref = Alias { aliasname: Some(name.to_owned()), ..Alias::default() };
    let rtekind = RTEKind::RteRelation;
    RangeTblEntry { rtekind, relid, eref: Some(eref.into()), ..RangeTblEntry::default() }.into()
}

#[test]
fn a_parameter_of_a_join_is_the_column_of_the_other_table() {
    let s = &mut kit().session;
    let rtable = vec![entry(RELATIONS, "pg_class"), entry(Oid(1249), "pg_attribute")];
    let stmt = PlannedStmt { rtable, ..PlannedStmt::default() };
    let texts = plan_texts(s, &stmt, &Bitmapset::from_iter([1, 2])).unwrap();
    let name = Var { varno: 1, varattno: 2, ..Var::default() };
    let own = NestLoopParam { paramno: 3, paramval: Some(name.into()) };
    let mut nest = NestLoop { nest_params: vec![own.into()], ..NestLoop::default() };
    nest.join.plan.righttree = Some(SeqScan::default().into());
    let param = Param { paramkind: ParamKind::ParamExec, paramid: 3, ..Param::default() }.into();
    let joins: [Node; 2] =
        [nest.clone().into(), LookupJoin { nest, ..LookupJoin::default() }.into()];
    for join in &joins {
        let inner = join.plan().unwrap().righttree.as_ref().unwrap();
        let ancestors = [join];
        let place = PlanPlace { plan: inner, ancestors: &ancestors };
        let style = PlanStyle { prefix: true, ..PlanStyle::default() };
        assert_eq!(
            texts.text(s, place, &param, style).unwrap(),
            "pg_class.relname",
            "{}",
            join.tag()
        );
    }
}
