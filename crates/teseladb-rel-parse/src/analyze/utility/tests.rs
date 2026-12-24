//! The errors and the names are those the reference gives for a table with the columns of `pg_description`.

use teseladb_rel_core::ids::pg_collation::C_COLLATION_OID;
use teseladb_rel_core::ids::pg_description::DESCRIPTION_RELATION_ID;
use teseladb_rel_core::ids::pg_type::INT4OID;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, SqlState, states};
use teseladb_rel_nodes::definitions::{DefinitionExpr, Definitions, ExprScope};
use teseladb_rel_nodes::hooks::{self, DefinitionPlace, DefinitionScope};
use teseladb_rel_nodes::{CreateStatsStmt, IndexStmt, Node};

use crate::analyze::testing::kit;
use crate::{parse, prepare};

const TABLE: Oid = DESCRIPTION_RELATION_ID;

fn session(run: impl FnOnce(&mut Session)) {
    let mut kit = kit();
    prepare(&mut kit.session);
    run(&mut kit.session);
}

fn statement(s: &mut Session, text: &str) -> Node {
    parse(s, text).unwrap().remove(0).stmt.unwrap()
}

fn index(s: &mut Session, text: &str) -> SqlResult<IndexStmt> {
    let Node::IndexStmt(stmt) = statement(s, text) else { panic!("not an index: {text}") };
    let index = s.slot::<Definitions>().index;
    index(s, TABLE, &stmt, text)
}

fn statistics(s: &mut Session, text: &str) -> SqlResult<CreateStatsStmt> {
    let Node::CreateStatsStmt(stmt) = statement(s, text) else { panic!("no statistics: {text}") };
    let statistics = s.slot::<Definitions>().statistics;
    statistics(s, TABLE, &stmt, text)
}

/// The expression of the `CHECK` of a domain, which is any expression.
fn raw(s: &mut Session, text: &str) -> Node {
    let Node::SelectStmt(select) = statement(s, &format!("select {text}")) else {
        panic!("not a query: {text}")
    };
    let Some(Node::ResTarget(target)) = select.target_list.into_iter().next() else {
        panic!("no expression: {text}")
    };
    target.val.unwrap()
}

fn expression(s: &mut Session, text: &str, kind: DefinitionExpr, relation: Oid) -> SqlResult<Node> {
    let node = raw(s, text);
    let value = (kind == DefinitionExpr::DomainCheck).then_some((INT4OID, -1, Oid::INVALID));
    let expression = s.slot::<Definitions>().expression;
    expression(s, &node, &ExprScope { kind, relation, value, text: "" })
}

/// Checks an error with what the text has from its position on, or nothing if it has none.
fn check(error: &SqlError, text: &str, code: SqlState, message: &str, at: &str) {
    assert_eq!((error.code, error.message.as_str()), (code, message), "{text}");
    let place = error.fields.position.map(|p| text.char_indices().nth(p as usize - 1).unwrap().0);
    assert_eq!(place.map_or("", |p| &text[p..]), at, "{text}");
}

#[test]
fn an_index_names_its_expressions_and_resolves_them() {
    session(|s| {
        let text = "create index on t (lower(description), (objsubid + 1), \
                    (description::varchar), objoid) where objsubid > 0";
        let made = index(s, text).unwrap();
        assert!(made.transformed);
        assert!(matches!(made.where_clause, Some(Node::OpExpr(_))));
        let columns: Vec<_> = made
            .index_params
            .iter()
            .map(|c| match c {
                Node::IndexElem(c) => (c.indexcolname.as_deref(), c.expr.as_ref()),
                other => panic!("not a column: {}", other.tag()),
            })
            .collect();
        let names: Vec<_> = columns.iter().map(|c| c.0).collect();
        assert_eq!(names, [Some("lower"), None, Some("description"), None]);
        let Some(Node::FuncExpr(lower)) = columns[0].1 else { panic!("not a function") };
        assert_eq!(lower.inputcollid, C_COLLATION_OID);
        assert!(columns[3].1.is_none());
        // What is ready is not analysed again.
        let again = s.slot::<Definitions>().index;
        assert_eq!(again(s, TABLE, &made, text).unwrap(), made);
    });
}

#[test]
fn what_an_index_cannot_have_is_an_error_at_its_place() {
    let cases = [
        (
            "create index on t ((description || nope))",
            states::UNDEFINED_COLUMN,
            "column \"nope\" does not exist",
            "nope))",
        ),
        (
            "create index on t ((sum(objoid::int8)))",
            states::GROUPING_ERROR,
            "aggregate functions are not allowed in index expressions",
            "sum(objoid::int8)))",
        ),
        (
            "create index on t (objoid) where description",
            states::DATATYPE_MISMATCH,
            "argument of WHERE must be type boolean, not type text",
            "description",
        ),
        (
            "create index on t (objoid) where objoid in (select 1)",
            states::FEATURE_NOT_SUPPORTED,
            "cannot use subquery in index predicate",
            "in (select 1)",
        ),
    ];
    session(|s| {
        for (text, code, message, at) in cases {
            check(&index(s, text).unwrap_err(), text, code, message, at);
        }
    });
}

#[test]
fn statistics_resolve_their_expressions() {
    session(|s| {
        let made = statistics(s, "create statistics st on (objsubid + 1), objoid from t").unwrap();
        assert!(made.transformed);
        let Node::StatsElem(first) = &made.exprs[0] else { panic!("not a column") };
        assert!(matches!(first.expr, Some(Node::OpExpr(_))));
        let text = "create statistics st on (generate_series(1, objsubid)), objoid from t";
        let message = "set-returning functions are not allowed in statistics expressions";
        let at = "generate_series(1, objsubid)), objoid from t";
        let error = statistics(s, text).unwrap_err();
        check(&error, text, states::FEATURE_NOT_SUPPORTED, message, at);
    });
}

#[test]
fn an_expression_is_judged_by_what_it_is_of() {
    use DefinitionExpr::*;
    let none = Oid::INVALID;
    let cases = [
        (
            CheckConstraint,
            TABLE,
            "description",
            states::DATATYPE_MISMATCH,
            "argument of CHECK must be type boolean, not type text",
        ),
        (
            CheckConstraint,
            TABLE,
            "count(*) > 0",
            states::GROUPING_ERROR,
            "aggregate functions are not allowed in check constraints",
        ),
        (
            DomainCheck,
            none,
            "valeu > 0",
            states::UNDEFINED_COLUMN,
            "column \"valeu\" does not exist",
        ),
        (
            DomainCheck,
            none,
            "value",
            states::DATATYPE_MISMATCH,
            "argument of CHECK must be type boolean, not type integer",
        ),
        (
            ColumnDefault,
            TABLE,
            "objoid",
            states::FEATURE_NOT_SUPPORTED,
            "cannot use column reference in DEFAULT expression",
        ),
        (
            Policy,
            TABLE,
            "objsubid",
            states::DATATYPE_MISMATCH,
            "argument of POLICY must be type boolean, not type integer",
        ),
    ];
    session(|s| {
        for (kind, relation, text, code, message) in cases {
            check(&expression(s, text, kind, relation).unwrap_err(), text, code, message, "");
        }
        let Node::OpExpr(made) = expression(s, "value > 0", DomainCheck, none).unwrap() else {
            panic!("not an operator")
        };
        assert!(matches!(&made.args[0], Node::CoerceToDomainValue(v) if v.type_id == INT4OID));
    });
}

#[test]
fn the_rows_of_a_trigger_are_two_entries() {
    session(|s| {
        let node = raw(s, "old.objsubid < new.objsubid");
        let scope = DefinitionScope {
            place: DefinitionPlace::TriggerWhen,
            text: None,
            relations: &[(TABLE, Some("old")), (TABLE, Some("new"))],
            condition: Some("WHEN"),
        };
        let hooks::Definitions(define) = *s.slot::<hooks::Definitions>();
        let made = define(s, &node, &scope).unwrap();
        assert_eq!(made.rtable.len(), 2);
        let Node::OpExpr(op) = made.expr else { panic!("not an operator") };
        let entries: Vec<_> = op
            .args
            .iter()
            .map(|a| match a {
                Node::Var(v) => (v.varno, v.varattno),
                other => panic!("not a column: {}", other.tag()),
            })
            .collect();
        assert_eq!(entries, [(1, 3), (2, 3)]);
    });
}

#[test]
fn an_error_of_a_partition_key_says_no_place() {
    session(|s| {
        let text = "SELECT avg(objsubid)";
        let node = raw(s, "avg(objsubid)");
        let hooks::Definitions(define) = *s.slot::<hooks::Definitions>();
        let mut position = |place| {
            let relations = &[(TABLE, None)];
            let scope = DefinitionScope { place, text: Some(text), relations, condition: None };
            let error = define(s, &node, &scope).unwrap_err();
            error.fields.position
        };
        assert_eq!(position(DefinitionPlace::PartitionExpression), None);
        assert_eq!(position(DefinitionPlace::Policy), Some(8));
    });
}
