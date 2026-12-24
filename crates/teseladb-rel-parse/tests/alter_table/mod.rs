//! `ALTER TABLE` over the tables of `data/alter_table.txt`: the errors are those the reference gives.

use teseladb_rel_catalog::lsyscache::get_relname_relid;
use teseladb_rel_core::SqlResult;
use teseladb_rel_nodes::definitions::{AlterTableParts, CommandFacts, Definitions};
use teseladb_rel_nodes::{AlterTableCmd, AlterTableType, Constraint, Node, PartitionBoundSpec};

use super::{PUBLIC, replay};

/// The tables, and the statements with their errors.
fn tables() -> (replay::Replay, Vec<(String, String)>) {
    let mut replay = replay::Replay::new();
    replay.kit.session.slot::<CommandFacts>().free_name = |_, table, column, label, _, _| {
        Ok(format!("{table}_{}_{label}", column.unwrap_or_default()))
    };
    let mut cases = Vec::new();
    for line in include_str!("../data/alter_table.txt").lines() {
        if !replay.follow(line).unwrap_or_else(|e| panic!("{line}: {}", e.message)) {
            let mut parts = line.split('\t').skip(1).filter_map(replay::text);
            cases.push((parts.next().unwrap(), parts.next().unwrap()));
        }
    }
    (replay, cases)
}

fn alter(replay: &mut replay::Replay, text: &str) -> SqlResult<AlterTableParts> {
    let s = &mut replay.kit.session;
    let Some(Node::AlterTableStmt(stmt)) = teseladb_rel_parse::parse(s, text)?.remove(0).stmt
    else {
        panic!("not an ALTER TABLE: {text}")
    };
    let name = stmt.relation.as_ref().and_then(|r| r.relname.clone()).unwrap();
    let relation = get_relname_relid(s, &name, PUBLIC)?;
    let alter = s.slot::<Definitions>().alter_table;
    alter(s, relation, &stmt, text)
}

fn steps(parts: &AlterTableParts) -> Vec<&AlterTableCmd> {
    fn step(n: &Node) -> &AlterTableCmd {
        match n {
            Node::AlterTableCmd(step) => step,
            other => panic!("not a step: {}", other.tag()),
        }
    }
    parts.stmt.cmds.iter().map(step).collect()
}

fn kinds(parts: &AlterTableParts) -> Vec<AlterTableType> {
    steps(parts).iter().map(|s| s.subtype).collect()
}

fn tags(nodes: &[Node]) -> Vec<&str> {
    nodes.iter().map(Node::tag).collect()
}

fn constraint(step: &AlterTableCmd) -> &Constraint {
    match &step.def {
        Some(Node::Constraint(c)) => c,
        other => panic!("not a constraint: {other:?}"),
    }
}

/// The name and the options of a sequence that is changed.
fn change(node: &Node) -> (&str, Vec<&str>) {
    let Node::AlterSeqStmt(stmt) = node else { panic!("not a sequence: {}", node.tag()) };
    fn name(n: &Node) -> &str {
        match n {
            Node::DefElem(option) => option.defname.as_deref().unwrap_or_default(),
            other => panic!("not an option: {}", other.tag()),
        }
    }
    let sequence = stmt.sequence.as_ref().unwrap();
    assert!(stmt.for_identity && sequence.schemaname.as_deref() == Some("public"));
    (sequence.relname.as_deref().unwrap(), stmt.options.iter().map(name).collect())
}

#[test]
fn the_errors_are_those_of_the_reference() {
    let (mut replay, cases) = tables();
    let mut wrong = Vec::new();
    for (text, expected) in &cases {
        let found = match alter(&mut replay, text) {
            Ok(_) => "no error".to_owned(),
            Err(error) => replay::error_text(error),
        };
        if found != *expected {
            wrong.push(format!("{text}\n  {found:?}\n  {expected:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(cases.len() > 20, "only {} statements", cases.len());
}

#[test]
fn a_new_column_leaves_its_constraints_and_its_sequence() {
    use AlterTableType::{AtAddColumn, AtAddConstraint, AtAddIndex};
    let (mut replay, _) = tables();
    let text = "alter table alter_plain add column c serial primary key check (c > 0), \
        add column d int4 references alter_plain (a)";
    let made = alter(&mut replay, text).unwrap();
    assert_eq!(
        kinds(&made),
        [AtAddColumn, AtAddColumn, AtAddIndex, AtAddConstraint, AtAddConstraint, AtAddConstraint]
    );
    assert_eq!(
        (tags(&made.before), tags(&made.after)),
        (vec!["CreateSeqStmt"], vec!["AlterSeqStmt"])
    );
    let Some(Node::ColumnDef(column)) = &steps(&made)[0].def else { panic!("not a column") };
    assert!(column.constraints.is_empty() && column.raw_default.is_some() && column.is_not_null);
}

#[test]
fn a_foreign_key_is_looked_at_in_the_rows_unless_its_column_is_new_and_null() {
    let (mut replay, _) = tables();
    let cases = [
        ("add column c int4 references alter_plain (a)", true),
        ("add column c int4 default 1 references alter_plain (a)", false),
        ("add foreign key (a) references alter_plain (a)", false),
    ];
    for (what, skipped) in cases {
        let made = alter(&mut replay, &format!("alter table alter_plain {what}")).unwrap();
        let steps = steps(&made);
        let key = constraint(steps.last().unwrap());
        assert_eq!((key.skip_validation, key.initially_valid), (skipped, true), "{what}");
    }
    let made = alter(&mut replay, "alter table alter_plain add check (a > 0) not valid").unwrap();
    let steps = steps(&made);
    assert!(constraint(steps[0]).skip_validation && !constraint(steps[0]).initially_valid);
}

#[test]
fn a_constraint_can_take_an_index_there_is() {
    let (mut replay, _) = tables();
    let text = "alter table alter_plain add constraint k unique using index alter_plain_key";
    let made = alter(&mut replay, text).unwrap();
    assert_eq!(kinds(&made), [AlterTableType::AtAddIndexConstraint]);
    let Some(Node::IndexStmt(index)) = &steps(&made)[0].def else { panic!("not an index") };
    assert!(index.unique && index.isconstraint && index.transformed);
    assert_eq!(index.idxname.as_deref(), Some("k"));
}

#[test]
fn the_sequence_of_an_identity_column_changes_with_it() {
    let (mut replay, _) = tables();
    let text = "alter table alter_identity alter column a type int8 using a + 1";
    let made = alter(&mut replay, text).unwrap();
    assert_eq!(change(&made.before[0]), ("alter_identity_a_seq", vec!["as"]));
    let Some(Node::ColumnDef(column)) = &steps(&made)[0].def else { panic!("not a column") };
    assert!(matches!(column.cooked_default, Some(Node::OpExpr(_))));
    let text =
        "alter table alter_identity alter column a set generated by default set cache 5 restart";
    let made = alter(&mut replay, text).unwrap();
    assert_eq!(change(&made.before[0]), ("alter_identity_a_seq", vec!["cache", "restart"]));
    let Some(Node::List(left)) = &steps(&made)[0].def else { panic!("not a list") };
    assert_eq!(left.len(), 1);
    // A column that is not of identity has its error later.
    let text = "alter table alter_identity alter column b set generated always";
    assert!(alter(&mut replay, text).unwrap().before.is_empty());
}

#[test]
fn a_column_becomes_an_identity_one_with_its_sequence_made_before() {
    let (mut replay, _) = tables();
    let text = "alter table alter_plain alter column a add generated always as identity (start 7)";
    let made = alter(&mut replay, text).unwrap();
    assert_eq!(kinds(&made), [AlterTableType::AtAddIdentity]);
    assert_eq!(tags(&made.before), ["CreateSeqStmt", "AlterSeqStmt"]);
    assert!(made.after.is_empty());
    let Some(Node::ColumnDef(column)) = &steps(&made)[0].def else { panic!("not a column") };
    assert_eq!((column.colname.as_deref(), column.identity), (Some("a"), b'a'));
    let sequence = column.identity_sequence.as_ref().unwrap();
    assert_eq!(sequence.relname.as_deref(), Some("alter_plain_a_seq"));
}

#[test]
fn only_what_is_partitioned_takes_partitions() {
    let (mut replay, _) = tables();
    replay.kit.session.slot::<Definitions>().partition_bound =
        |_, _, bound, _| Ok(PartitionBoundSpec { strategy: b'r', ..bound.clone() });
    let text = "alter table alter_parted attach partition alter_plain default";
    let made = alter(&mut replay, text).unwrap();
    let Some(Node::PartitionCmd(partition)) = &steps(&made)[0].def else { panic!("no partition") };
    assert_eq!(partition.bound.as_ref().map(|b| b.strategy), Some(b'r'));
    let cases = [
        ("table alter_plain", " default", "42P17|table \"alter_plain\" is not partitioned"),
        (
            "table alter_view",
            " default",
            "XX000|\"alter_view\" is not a partitioned table or index",
        ),
        ("index alter_plain_idx", "", "42P17|index \"alter_plain_idx\" is not partitioned"),
    ];
    for (what, bound, expected) in cases {
        let text = format!("alter {what} attach partition alter_part{bound}");
        let error = alter(&mut replay, &text).unwrap_err();
        assert_eq!(format!("{}|{}", error.code.as_str(), error.message), expected);
    }
    let made = alter(&mut replay, "alter index alter_parted_idx attach partition alter_plain_idx");
    assert_eq!(kinds(&made.unwrap()), [AlterTableType::AtAttachPartition]);
}
