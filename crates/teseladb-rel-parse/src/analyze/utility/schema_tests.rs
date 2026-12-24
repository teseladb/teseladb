//! The commands inside `CREATE SCHEMA`. The errors of `schema_errors.tab` are those the reference gives.

use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::{AlterTableStmt, Node};

use super::schema::schema_elements;
use crate::analyze::testing::kit;
use crate::parse;

fn elements(s: &mut Session, text: &str) -> SqlResult<Vec<Node>> {
    let Some(Node::CreateSchemaStmt(stmt)) = parse(s, text)?.remove(0).stmt else {
        panic!("not a schema: {text}")
    };
    let name = stmt.schemaname.as_deref().unwrap_or_default();
    schema_elements(s, &stmt.schema_elts, name, text)
}

#[test]
fn the_errors_are_those_of_the_reference() {
    let mut kit = kit();
    for case in include_str!("schema_errors.tab").lines() {
        let (text, expected) = case.split_once('\t').expect("a text and its error");
        let error = elements(&mut kit.session, text).expect_err(text);
        let position = error.fields.position.unwrap_or_default();
        assert_eq!(format!("{}\t{}\t{position}", error.code.as_str(), error.message), expected);
    }
}

#[test]
fn what_others_name_goes_first_and_the_foreign_keys_go_last() {
    let mut kit = kit();
    let text = "create schema s grant select on t to public create view v as select 1 \
        create table t (a int4 references u deferrable initially deferred primary key, \
        b int4, foreign key (b) references u) create index on t (b) \
        create table u (a int4 primary key) create sequence q";
    let made = elements(&mut kit.session, text).unwrap();
    let tags: Vec<_> = made.iter().map(Node::tag).collect();
    assert_eq!(
        tags,
        [
            "CreateSeqStmt",
            "CreateStmt",
            "CreateStmt",
            "ViewStmt",
            "IndexStmt",
            "GrantStmt",
            "AlterTableStmt",
            "AlterTableStmt"
        ]
    );
    let Node::CreateStmt(table) = &made[1] else { panic!("not a table") };
    let schema = |r: &Option<Box<teseladb_rel_nodes::RangeVar>>| {
        r.as_ref().and_then(|r| r.schemaname.clone()).unwrap_or_default()
    };
    assert_eq!(schema(&table.relation), "s");
    let [Node::ColumnDef(a), Node::ColumnDef(_)] = &table.table_elts[..] else {
        panic!("a foreign key is still in the table")
    };
    assert_eq!(a.constraints.len(), 1);
    let key = |stmt: &AlterTableStmt| {
        let Node::AlterTableCmd(step) = &stmt.cmds[0] else { panic!("not a step") };
        let Some(Node::Constraint(key)) = &step.def else { panic!("not a constraint") };
        assert_eq!(schema(&stmt.relation), "s");
        (key.fk_attrs[0].as_string().map(str::to_owned), key.deferrable, key.initdeferred)
    };
    let keys: Vec<_> = made
        .iter()
        .filter_map(|n| match n {
            Node::AlterTableStmt(stmt) => Some(key(stmt)),
            _ => None,
        })
        .collect();
    assert_eq!(keys, [(Some("a".to_owned()), true, true), (Some("b".to_owned()), false, false)]);
}
