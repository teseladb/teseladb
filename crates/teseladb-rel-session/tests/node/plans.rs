//! When the plans a session keeps are made again.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgAuthid};
use teseladb_rel_catalog::increment;
use teseladb_rel_core::Oid;
use teseladb_rel_core::plans::PlanResets;

use crate::statements::{Client, when_it_waits};

/// Adds a role, for which there is no command yet.
fn role(c: &mut Client, oid: Oid, name: &str) {
    assert_eq!(c.send("begin"), "[BEGIN]\n");
    let role = PgAuthid { oid, rolname: name.into(), rolinherit: true, ..PgAuthid::default() };
    let s = &mut c.session;
    let txn = s.txn();
    let snapshot = txn.statement_snapshot(s).expect("a snapshot");
    txn.push_snapshot(s, snapshot);
    s.catalog().insert(s, PgAuthid::CATALOG, role.row()).expect("a role");
    increment(s).expect("another version");
    txn.pop_snapshot(s);
    assert_eq!(c.send("commit"), "[COMMIT]\n");
}

/// What the reference answers with `"$user", public` as the path: the names are looked for again when the role changes.
#[test]
fn a_kept_plan_reads_the_table_of_the_schema_of_the_role() {
    let mut c = Client::new();
    role(&mut c, Oid(20_100), "ana");
    let made = [
        "create schema ana authorization ana",
        "create table public.t (a text)",
        "insert into public.t values ('public')",
        "create table ana.t (a text)",
        "insert into ana.t values ('ana')",
        "grant select on public.t, ana.t to ana",
        "create function f() returns text language sql volatile as 'select a from t'",
        "prepare p as select a from t",
    ];
    for text in made {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    assert_eq!(c.send("show search_path"), "search_path\n\"$user\", public\n[SHOW]\n");
    let mut wrong = Vec::new();
    for (change, read) in
        [("reset role", "public"), ("set role ana", "ana"), ("reset role", "public")]
    {
        c.send(change);
        let calls = [("execute p", "a"), ("select f()", "f")];
        for (text, column) in calls {
            let answer = c.send(text);
            if answer != format!("{column}\n{read}\n[SELECT 1]\n") {
                wrong.push(format!("{change}; {text}: {answer}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn discarding_the_plans_makes_the_kept_ones_again() {
    let mut c = Client::new();
    let resets = |c: &mut Client| c.session.slot::<PlanResets>().0;
    let before = resets(&mut c);
    assert_eq!(c.send("discard plans"), "[DISCARD PLANS]\n");
    assert_eq!(resets(&mut c), before + 1);
    assert_eq!(c.send("discard all"), "[DISCARD ALL]\n");
    assert!(resets(&mut c) > before + 1);
}

/// Between its plan and its rows a statement keeps the indexes it reads by, also when the plan is new: another session makes
/// none of them again until the transaction ends. The answers are those of the reference.
#[test]
fn an_index_is_not_made_again_between_the_plan_and_its_rows() {
    let mut c = Client::new();
    for text in [
        "create table lk (a int, b int)",
        "insert into lk values (1, 1), (2, 2)",
        "create index lk_a on lk (a)",
        "set enable_seqscan = off",
    ] {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    for level in ["read committed", "repeatable read"] {
        c.send(&format!("begin isolation level {level}"));
        assert_eq!(c.message(b'P', b"\0select a, b from lk where a = 2\0\0\0"), "");
        assert_eq!(c.message(b'B', &[0; 8]), "");
        let mut other = c.another();
        let (ended, cluster) = (Rc::new(RefCell::new(None)), other.cluster.clone());
        let kept = ended.clone();
        when_it_waits(&cluster, move || {
            let rows = c.message(b'E', &[0; 5]) + &c.message(b'S', b"");
            assert_eq!(rows, "2|2\n[SELECT 1]\n", "{level}");
            assert_eq!(c.send("commit"), "[COMMIT]\n");
            kept.replace(Some(c));
        });
        assert_eq!(other.send("reindex index lk_a"), "[REINDEX]\n");
        c = ended.take().expect("the other session waits");
    }
}

/// The variables of the plans of several nodes, which the reference does not have (034 FR-005).
#[test]
fn the_plans_of_several_nodes_have_variables() {
    let mut c = Client::new();
    let read = "select name, setting, vartype, min_val from pg_settings where name like 'tesela.%'";
    let rows = "tesela.distributed_plans|on|bool|null\ntesela.network_cost|1|real|0\ntesela.range_lookup_cost|25|real|0";
    assert_eq!(c.send(read), format!("name|setting|vartype|min_val\n{rows}\n[SELECT 3]\n"));
    c.send("set tesela.distributed_plans = off; set tesela.network_cost = 2.5");
    let shown = c.send("explain (costs off, settings) select 1");
    let settings = "Settings: tesela.distributed_plans = 'off', tesela.network_cost = '2.5'";
    assert!(shown.contains(settings), "{shown}");
    assert!(c.send("set tesela.network_cost = -1").contains("ERROR"));
    let unknown = c.send("set tesela.network = 1");
    assert!(
        unknown.contains("invalid configuration parameter name \"tesela.network\""),
        "{unknown}"
    );
}

/// What `EXPLAIN` shows, a line for each one.
fn shown(c: &mut Client, text: &str) -> String {
    let answer = c.send(text);
    let lines = answer.strip_prefix("QUERY PLAN\n").and_then(|a| a.strip_suffix("[EXPLAIN]\n"));
    lines.unwrap_or_else(|| panic!("{text}: {answer}")).to_owned()
}

/// The answers of the reference: a table that was left out is not named, though a change keeps one when all of them were.
#[test]
fn a_change_does_not_name_the_partitions_left_out() {
    let mut c = Client::new();
    for text in [
        "create table pt (a int, b int) partition by range (a)",
        "create table pt1 partition of pt for values from (0) to (1)",
        "create table pt2 partition of pt for values from (1) to (2)",
        "set enable_bitmapscan = off",
    ] {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    let change = "explain (costs off) update pt set b = 1 where a = current_setting('my.key')::int";
    c.send("set my.key = '7'");
    let none = "Update on pt\n  ->  Append\n        Subplans Removed: 2\n";
    assert_eq!(shown(&mut c, change), none);
    let json = shown(&mut c, &change.replacen(")", ", format json)", 1));
    assert!(!json.contains("Target Tables"), "{json}");
    for (key, table) in [("0", "pt1"), ("1", "pt2")] {
        c.send(&format!("set my.key = '{key}'"));
        let one = format!(
            "Update on pt
  Update on {table} pt_1
  ->  Append
        Subplans Removed: 1
        ->  Seq Scan on {table} pt_1
              Filter: (a = (current_setting('my.key'::text))::integer)
"
        );
        assert_eq!(shown(&mut c, change), one);
    }
}

/// The answers of the reference: the subqueries that say which partitions to read are of the `Append`, unless one of its scans
/// has shown them.
#[test]
fn the_subqueries_that_leave_partitions_out_are_shown() {
    let mut c = Client::new();
    for text in [
        "create table few (f int)",
        "create table pt (a int primary key, b int) partition by range (a)",
        "create table pt1 partition of pt for values from (0) to (1)",
        "create table pt2 partition of pt for values from (1) to (2)",
        "set enable_bitmapscan = off",
        "set enable_hashjoin = off",
        "set enable_mergejoin = off",
        "set enable_material = off",
        "set enable_seqscan = off",
    ] {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    let query =
        "select * from (select exists (select 1 from few t where t.f = o.f) as b from few o) ss, pt
                 where pt.a > ss.b::int";
    let plan = |hashed: &str, own: &str| {
        format!(
            "Nested Loop
  ->  Seq Scan on few o
        Disabled: true
  ->  Append
        ->  Index Scan using pt1_pkey on pt1 pt_1
              Index Cond: (a > ((ANY (o.f = (hashed SubPlan exists_to_any_2).col1)))::integer)
              SubPlan exists_to_any_2
                ->  Seq Scan on few {hashed}
                      Disabled: true
        ->  Index Scan using pt2_pkey on pt2 pt_2
              Index Cond: (a > ((ANY (o.f = (hashed SubPlan exists_to_any_2).col1)))::integer)
{own}  SubPlan exists_to_any_1
    ->  Seq Scan on few t
          Disabled: true
"
        )
    };
    let own = "        SubPlan exists_2
          ->  Seq Scan on few t_1
                Disabled: true
                Filter: (f = o.f)
";
    assert_eq!(shown(&mut c, &format!("explain (costs off) {query}")), plan("t_2", own));
    // Nobody looks which ones to read.
    let generic = shown(&mut c, &format!("explain (generic_plan, costs off) {query}"));
    assert_eq!(generic, plan("t_1", ""));
}
