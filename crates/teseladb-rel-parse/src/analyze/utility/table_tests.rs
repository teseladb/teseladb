//! `CREATE TABLE`. The errors of `create_errors.tab` are those the reference gives: the statement, the code, the message, the
//! detail and the start of the text at their position.

use teseladb_rel_core::ids::pg_class::RELATION_RELATION_ID;
use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_nodes::definitions::{CommandFacts, Definitions};
use teseladb_rel_nodes::{ColumnDef, Constraint, CreateStmt, IndexStmt, Node};

use crate::analyze::testing::kit;
use crate::{parse, prepare};

/// A session with a double of the commands: every name is free.
fn session(run: impl FnOnce(&mut Session)) {
    let mut kit = kit();
    prepare(&mut kit.session);
    *kit.session.slot::<CommandFacts>() = CommandFacts {
        free_name: |_, table, column, label, _, _| {
            Ok(format!("{table}_{}_{label}", column.unwrap_or_default()))
        },
        ..CommandFacts::default()
    };
    run(&mut kit.session);
}

fn create(s: &mut Session, text: &str) -> SqlResult<Vec<Node>> {
    let stmt = parse(s, text)?.remove(0).stmt.unwrap();
    let slot = *s.slot::<Definitions>();
    match stmt {
        Node::CreateStmt(stmt) => (slot.create_table)(s, &stmt, text),
        Node::CreateForeignTableStmt(stmt) => (slot.create_foreign_table)(s, &stmt, text),
        other => panic!("not a table: {}", other.tag()),
    }
}

fn tags(steps: &[Node]) -> Vec<&str> {
    steps.iter().map(Node::tag).collect()
}

fn table(steps: &[Node]) -> &CreateStmt {
    let found = steps.iter().find_map(|n| match n {
        Node::CreateStmt(stmt) => Some(&**stmt),
        _ => None,
    });
    found.expect("a table")
}

fn columns(stmt: &CreateStmt) -> Vec<&ColumnDef> {
    fn column(n: &Node) -> &ColumnDef {
        match n {
            Node::ColumnDef(c) => c,
            other => panic!("not a column: {}", other.tag()),
        }
    }
    stmt.table_elts.iter().map(column).collect()
}

fn indexes(steps: &[Node]) -> Vec<&IndexStmt> {
    fn index(n: &Node) -> Option<&IndexStmt> {
        match n {
            Node::IndexStmt(i) => Some(i),
            _ => None,
        }
    }
    steps.iter().filter_map(index).collect()
}

fn names(params: &[Node]) -> Vec<&str> {
    fn name(n: &Node) -> &str {
        match n {
            Node::IndexElem(e) => e.name.as_deref().unwrap_or_default(),
            other => panic!("not a column: {}", other.tag()),
        }
    }
    params.iter().map(name).collect()
}

fn not_nulls(stmt: &CreateStmt) -> Vec<&str> {
    fn name(n: &Node) -> &str {
        match n {
            Node::Constraint(c) => c.keys[0].as_string().unwrap(),
            other => panic!("not a constraint: {}", other.tag()),
        }
    }
    stmt.nnconstraints.iter().map(name).collect()
}

#[test]
fn the_errors_are_those_of_the_reference() {
    let cases = include_str!("create_errors.tab");
    let mut wrong = Vec::new();
    session(|s| {
        for case in cases.lines() {
            let [text, code, message, detail, at] = case.split('\t').collect::<Vec<_>>()[..] else {
                panic!("a case with other columns: {case}")
            };
            let found = match create(s, text) {
                Ok(_) => "no error".to_owned(),
                Err(e) => {
                    let place = e.fields.position.map_or("", |p| &text[p as usize - 1..]);
                    let start: String = place.chars().take(10).collect();
                    let detail = e.fields.detail.clone().unwrap_or_default();
                    format!("{}|{}|{detail}|{}", e.code.as_str(), e.message, start.trim_end())
                }
            };
            let expected = format!("{code}|{message}|{detail}|{at}");
            if found != expected {
                wrong.push(format!("{text}\n  {found}\n  {expected}"));
            }
        }
    });
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_serial_is_an_integer_with_its_sequence_before_and_its_owner_after() {
    session(|s| {
        let steps = create(s, "create table t (a serial, b text)").unwrap();
        assert_eq!(tags(&steps), ["CreateSeqStmt", "CreateStmt", "AlterSeqStmt"]);
        let made = table(&steps);
        // The table is found in its schema by the commands around it.
        assert_eq!(made.relation.as_ref().unwrap().schemaname.as_deref(), Some("public"));
        let columns = columns(made);
        assert!(columns[0].is_not_null && columns[0].raw_default.is_some());
        assert!(!columns[1].is_not_null && columns[1].raw_default.is_none());
        assert_eq!(not_nulls(made), ["a"]);
        let Node::CreateSeqStmt(sequence) = &steps[0] else { panic!("not a sequence") };
        let name = sequence.sequence.as_ref().unwrap();
        assert_eq!(name.relname.as_deref(), Some("t_a_seq"));
        assert!(!sequence.for_identity);
    });
}

#[test]
fn the_primary_key_goes_first_and_alike_constraints_are_one() {
    session(|s| {
        let text =
            "create table t (a int4 unique, b int4, constraint c unique (a), primary key (b))";
        let steps = create(s, text).unwrap();
        assert_eq!(tags(&steps), ["CreateStmt", "IndexStmt", "IndexStmt"]);
        let made = indexes(&steps);
        assert!(made[0].primary && made[0].unique && !made[1].primary && made[1].unique);
        assert_eq!(
            (names(&made[0].index_params), names(&made[1].index_params)),
            (vec!["b"], vec!["a"])
        );
        assert_eq!(made[1].idxname.as_deref(), Some("c"));
        assert_eq!(not_nulls(table(&steps)), ["b"]);
    });
}

#[test]
fn a_foreign_key_is_added_when_the_table_and_its_indexes_are_there() {
    session(|s| {
        let text = "create table t (a int4 primary key, b int4 references t, check (a > b))";
        let steps = create(s, text).unwrap();
        assert_eq!(tags(&steps), ["CreateStmt", "IndexStmt", "AlterTableStmt"]);
        let made: Vec<&Constraint> = table(&steps)
            .constraints
            .iter()
            .map(|n| match n {
                Node::Constraint(c) => &**c,
                other => panic!("not a constraint: {}", other.tag()),
            })
            .collect();
        // There are no rows to look at yet.
        assert!(made.len() == 1 && made[0].skip_validation && made[0].initially_valid);
    });
}

#[test]
fn like_brings_the_columns_and_leaves_the_rest_for_later() {
    session(|s| {
        let steps =
            create(s, "create table t (like pg_description including all, z int4)").unwrap();
        assert_eq!(tags(&steps), ["CreateStmt", "TableLikeClause"]);
        let made = columns(table(&steps));
        let found: Vec<_> = made.iter().map(|c| c.colname.as_deref().unwrap()).collect();
        assert_eq!(found, ["objoid", "classoid", "objsubid", "description", "z"]);
        let plain = create(s, "create table t (like pg_description)").unwrap();
        assert_eq!(tags(&plain), ["CreateStmt"]);
    });
}

#[test]
fn the_indexes_of_a_like_are_those_of_the_other_table() {
    session(|s| {
        let steps = create(s, "create table t (like pg_class including indexes)").unwrap();
        let Some(Node::TableLikeClause(like)) = steps.last() else { panic!("no LIKE is left") };
        assert_eq!(like.relation_oid, RELATION_RELATION_ID);
        // Over the same table, as the new one is not made here.
        let expand = s.slot::<Definitions>().table_like;
        let made = expand(s, RELATION_RELATION_ID, like).unwrap();
        let made = indexes(&made);
        let found: Vec<_> =
            made.iter().map(|i| (i.primary, i.unique, names(&i.index_params))).collect();
        // `\d` of a table made so in the reference.
        assert_eq!(
            found,
            [
                (true, true, vec!["oid"]),
                (false, true, vec!["relname", "relnamespace"]),
                (false, false, vec!["reltablespace", "relfilenode"]),
            ]
        );
        assert!(made.iter().all(|i| i.transformed && i.access_method.as_deref() == Some("btree")));
    });
}

#[test]
fn a_like_that_was_not_analysed_is_an_error() {
    session(|s| {
        let expand = s.slot::<Definitions>().table_like;
        let error = expand(s, Oid(1), &teseladb_rel_nodes::TableLikeClause::default()).unwrap_err();
        assert_eq!(error.message, "expandTableLikeClause called on untransformed LIKE clause");
    });
}
