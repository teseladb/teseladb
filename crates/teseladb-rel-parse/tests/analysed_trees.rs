//! The analysis of statements of the tests of the reference, each with the catalogs and the settings it had there.
//!
//! `data/analysed_trees.txt` has the changes of the catalogs and the statements, with the error or the fingerprint of the
//! tree of each one, locations included. A statement is there only if its tree was compared field by field with the
//! one that the reference writes with `debug_print_parse`.

mod alter_table;
mod explained;
mod replay;
mod trees;
mod written;

use teseladb_rel_catalog::forms::{Form, PgClass, PgRewrite};
use teseladb_rel_catalog::lsyscache::get_relname_relid;
use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_core::{CacheId, Oid, Session, SqlResult};
use teseladb_rel_nodes::definitions::{Definitions, RuleDefinition};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{Node, to_text};
use teseladb_rel_parse::rewrite::column_default;

fn fingerprint(text: &str) -> String {
    let mix = |hash: u64, byte: u8| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    format!("{:016x}", text.bytes().fold(0xcbf2_9ce4_8422_2325, mix))
}

#[test]
fn the_trees_are_those_of_the_reference() {
    let mut replay = replay::Replay::new();
    let (mut wrong, mut count) = (Vec::new(), 0);
    for line in include_str!("data/analysed_trees.txt").lines() {
        if replay.follow(line).unwrap_or_else(|e| panic!("{line}: {}", e.message)) {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        let [_, kind, place, text, outcome, expected] = parts[..] else {
            panic!("not a statement: {line}")
        };
        let text = replay::text(text).unwrap_or_default();
        let expected = replay::text(expected).unwrap_or_default();
        let (found, result) = match replay.analyze(&text, kind == "q") {
            Ok(query) => ("T", fingerprint(&trees::text(&mut replay.kit.session, &query))),
            Err(error) => ("E", replay::error_text(error)),
        };
        count += 1;
        if (found, result.as_str()) != (outcome, expected.as_str()) {
            wrong.push(format!("{place}: {text}\n  {found} {result}\n  {outcome} {expected}"));
        }
    }
    assert!(wrong.is_empty(), "{} of {count}:\n{}", wrong.len(), wrong.join("\n"));
    assert!(count > 1000, "only {count} statements");
}

/// `data/rewritten_trees.txt` has the statements that write or read tables with rules, views, generated columns and
/// recursive queries, with the error or the fingerprint of the trees they are after their rewriting, compared field by
/// field with the ones the reference writes with `debug_print_rewritten`.
#[test]
fn the_rewritten_trees_are_those_of_the_reference() {
    let mut replay = replay::Replay::new();
    let (mut wrong, mut count) = (Vec::new(), 0);
    for line in include_str!("data/rewritten_trees.txt").lines() {
        if replay.follow(line).unwrap_or_else(|e| panic!("{line}: {}", e.message)) {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        let [_, kind, place, text, outcome, expected] = parts[..] else {
            panic!("not a statement: {line}")
        };
        let text = replay::text(text).unwrap_or_default();
        let expected = replay::text(expected).unwrap_or_default();
        let made = replay.analyze(&text, kind == "q");
        let made = made.and_then(|query| {
            let s = &mut replay.kit.session;
            let rewrite = s.slot::<Pipeline>().rewrite;
            rewrite(s, query)
        });
        let (found, result) = match made {
            Ok(queries) => {
                let s = &mut replay.kit.session;
                let trees: Vec<String> = queries.iter().map(|q| trees::text(s, q)).collect();
                ("T", fingerprint(&trees.join("\n")))
            }
            Err(error) => ("E", replay::error_text(error)),
        };
        count += 1;
        if (found, result.as_str()) != (outcome, expected.as_str()) {
            wrong.push(format!("{place}: {text}\n  {found} {result}\n  {outcome} {expected}"));
        }
    }
    assert!(wrong.is_empty(), "{} of {count}:\n{}", wrong.len(), wrong.join("\n"));
    assert!(count > 1000, "only {count} statements");
}

/// The dates and the intervals of the files are in these styles.
fn set_styles(replay: &mut replay::Replay) {
    let settings = &mut replay.kit.session.guc;
    settings.set("datestyle", &format!("{}, MDY", teseladb_names::rel::PRODUCT_SHORT));
    settings.set("intervalstyle", &format!("{}_verbose", teseladb_names::rel::PRODUCT_LOWER));
}

/// `data/written_texts.txt` has the texts that the reference gives of its statements, as the body of a function and as a view,
/// and of the objects they make.
#[test]
fn the_texts_are_those_of_the_reference() {
    let mut replay = replay::Replay::new();
    set_styles(&mut replay);
    let (mut wrong, mut count) = (Vec::new(), 0);
    for line in include_str!("data/written_texts.txt").lines() {
        if replay.follow(line).unwrap_or_else(|e| panic!("{line}: {}", e.message)) {
            continue;
        }
        for (what, found, expected) in written::texts(&mut replay, line) {
            count += 1;
            if found != expected {
                wrong.push(format!("{what}\n{found}\n{expected}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {count}:\n{}", wrong.len(), wrong.join("\n"));
    assert!(count > 3000, "only {count} texts");
}

/// `data/plan_texts.txt` has plans of the reference and what its `EXPLAIN` shows of them. A part that works by columns gives the
/// expressions of the plan it has.
#[test]
fn the_expressions_of_the_plans_are_those_of_the_reference() {
    let mut replay = replay::Replay::new();
    set_styles(&mut replay);
    let (mut wrong, mut count) = (Vec::new(), 0);
    for line in include_str!("data/plan_texts.txt").lines() {
        if replay.follow(line).unwrap_or_else(|e| panic!("{line}: {}", e.message)) {
            continue;
        }
        let (what, found, expected) = explained::plan(&mut replay, line);
        count += 1;
        if found != expected {
            wrong.push(format!("{what}\n{found}\n{expected}"));
        }
    }
    assert!(wrong.is_empty(), "{} of {count}:\n{}", wrong.len(), wrong.join("\n"));
    assert!(count > 150, "only {count} plans");
}

const PUBLIC: Oid = Oid(2200);

/// `data/column_defaults.txt` has the rows that a `CREATE TABLE` leaves in the catalogs of the reference and the expressions
/// it puts in an `INSERT … DEFAULT VALUES`.
#[test]
fn the_defaults_of_the_columns_are_those_of_the_reference() {
    let mut replay = replay::Replay::new();
    let mut expected = vec![None; 9];
    for line in include_str!("data/column_defaults.txt").lines() {
        if replay.follow(line).unwrap() {
            continue;
        }
        let [_, number, tree] = line.split('\t').collect::<Vec<_>>()[..] else {
            panic!("not an expression: {line}")
        };
        expected[number.parse::<usize>().unwrap() - 1] = replay::text(tree);
    }
    let s = &mut replay.kit.session;
    let table = get_relname_relid(s, "defaults_table", PUBLIC).unwrap();
    let table = s.relation(table).unwrap();
    let mut found = Vec::new();
    for number in 1..=9 {
        let expr = column_default(s, &table, number).unwrap();
        // The reference does not write the generated columns.
        let is_generated = table.desc.attributes[number as usize - 1].generated != 0;
        assert_eq!(expr.is_some(), is_generated || expected[number as usize - 1].is_some());
        found.push(expr.filter(|_| !is_generated).map(|e| to_text(&e)));
    }
    assert_eq!(found, expected);
}

/// `CREATE RULE`: the row it leaves, after which the catalog is as it was, and nothing for a rule that does nothing.
fn create_rule(s: &mut Session, text: &str) -> SqlResult<Option<PgRewrite>> {
    let raw = teseladb_rel_parse::parse(s, text)?.swap_remove(0);
    let Some(Node::RuleStmt(stmt)) = raw.stmt else { panic!("not a rule: {text}") };
    let (rule, define) = {
        let slot = s.slot::<Definitions>();
        (slot.rule, slot.define_rule)
    };
    let (actions, condition) = rule(s, &stmt, text)?;
    let table = stmt.relation.as_deref().unwrap();
    let relation = range_var_relid(s, table, Lookup::default(), None)?;
    let definition = RuleDefinition {
        name: stmt.rulename.as_deref().unwrap(),
        relation,
        condition,
        event: stmt.event,
        instead: stmt.instead,
        replace: stmt.replace,
        actions,
    };
    let keys = [relation.into(), definition.name.into()];
    let old = s.lookup(CacheId::Rulerelname, &keys)?;
    let oid = define(s, &definition)?;
    if !oid.is_valid() {
        return Ok(None);
    }
    let class = s.lookup(CacheId::Reloid, &[relation.into()])?.unwrap();
    assert!(PgClass::of(&class)?.relhasrules);
    let row = s.lookup(CacheId::Rulerelname, &keys)?.unwrap();
    let catalog = s.catalog();
    match old {
        Some(old) => catalog.update(s, PgRewrite::CATALOG, (*old).clone())?,
        None => catalog.delete(s, PgRewrite::CATALOG, &row)?,
    }
    PgRewrite::of(&row).map(Some)
}

/// `data/rules.txt` has the statements that define rules, each with its error or, after it, the row the reference keeps.
#[test]
fn the_rules_are_those_of_the_reference() {
    let mut replay = replay::Replay::new();
    let (mut wrong, mut count) = (Vec::new(), 0);
    let mut made: Option<(String, PgRewrite)> = None;
    for line in include_str!("data/rules.txt").lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if let ["+", "pg_rewrite", _, name, .., qual, action] = parts[..]
            && let Some((place, row)) = made.take_if(|(_, row)| row.rulename == name)
        {
            for (found, expected) in [(row.ev_qual, qual), (row.ev_action, action)] {
                let expected = replay::text(expected).unwrap_or_default();
                if found != expected {
                    let same = found.bytes().zip(expected.bytes()).take_while(|(a, b)| a == b);
                    let at = same.count().saturating_sub(100);
                    let part = |text: &str| text.chars().skip(at).take(300).collect::<String>();
                    wrong.push(format!("{place}\n  {}\n  {}", part(&found), part(&expected)));
                }
            }
        }
        if replay.follow(line).unwrap_or_else(|e| panic!("{line}: {}", e.message)) {
            continue;
        }
        let [_, place, text, expected] = parts[..] else { panic!("not a statement: {line}") };
        if let Some((place, _)) = made.take() {
            wrong.push(format!("{place}: the reference kept no row"));
        }
        let text = replay::text(text).unwrap_or_default();
        let expected = replay::text(expected).unwrap_or_default();
        count += 1;
        let found = match create_rule(&mut replay.kit.session, &text) {
            Ok(row) => {
                made = row.map(|row| (place.to_owned(), row));
                String::new()
            }
            Err(error) => replay::error_text(error),
        };
        if found != expected {
            wrong.push(format!("{place}: {text}\n  {found:?}\n  {expected:?}"));
        }
    }
    assert!(wrong.is_empty(), "{} of {count}:\n{}", wrong.len(), wrong.join("\n"));
    assert!(count > 90, "only {count} rules");
}
