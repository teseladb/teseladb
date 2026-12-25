//! The indexes of a plan that is kept, while another session makes them again (034 FR-002, 035).

use std::cell::Cell;
use std::rc::Rc;

use crate::statements::{Client, when_it_waits};

/// Whoever runs a plan that was made before has not opened its indexes: it waits for a session that is making one again. The
/// answers are those of the reference.
#[test]
fn a_kept_plan_locks_the_indexes_it_reads_by() {
    let mut c = Client::new();
    for text in [
        "create table lk (a int, b int)",
        "insert into lk values (1, 1), (2, 2)",
        "create index lk_a on lk (a)",
        "set plan_cache_mode = force_generic_plan",
        "set enable_seqscan = off",
        "prepare whole(int) as select a, b from lk where a = $1",
        "prepare alone(int) as select a from lk where a = $1",
    ] {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    let both = "a|b\n2|2\n[SELECT 1]\n";
    for (setting, node, text, wanted) in [
        ("set enable_bitmapscan = off", "Index Scan", "execute whole(2)", both),
        (
            "set enable_bitmapscan = off",
            "Index Only Scan",
            "execute alone(2)",
            "a\n2\n[SELECT 1]\n",
        ),
        ("set enable_indexscan = off", "Bitmap Index Scan", "execute whole(2)", both),
    ] {
        c.send("discard plans");
        c.send("set enable_bitmapscan = on");
        c.send(setting);
        let plan = c.send(&format!("explain (costs off) {text}"));
        assert!(plan.contains(node), "{plan}");
        assert_eq!(c.send(text), wanted, "{text}");
        let mut other = c.another();
        assert_eq!(other.send("begin"), "[BEGIN]\n");
        assert_eq!(other.send("reindex index lk_a"), "[REINDEX]\n");
        let waited = Rc::new(Cell::new(false));
        let told = waited.clone();
        when_it_waits(&c.cluster, move || {
            told.set(true);
            assert_eq!(other.send("commit"), "[COMMIT]\n");
        });
        assert_eq!(c.send(text), wanted, "{node}");
        assert!(waited.get(), "{node}");
        c.send("begin");
        c.send(text);
        let held = c.send("select mode from pg_locks where relation = 'lk_a'::regclass");
        assert_eq!(held, "mode\nAccessShareLock\n[SELECT 1]\n", "{node}");
        c.send("commit");
    }
}

/// Another session makes the index of a kept plan again, or gives the table one, after the snapshot of whoever reads by it. The
/// rows are those of the reference.
#[test]
fn a_scan_finds_the_rows_of_its_snapshot_in_an_index_made_again() {
    let mut c = Client::new();
    for text in [
        "create table lk (a int, b int)",
        "insert into lk values (1, 1), (2, 2)",
        "create index lk_a on lk (a)",
        "set plan_cache_mode = force_generic_plan",
        "set enable_seqscan = off",
        "prepare whole(int) as select a, b from lk where a = $1",
        "prepare alone(int) as select a from lk where a = $1",
    ] {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    let both = "a|b\n2|2\n[SELECT 1]\n";
    let one = "a\n2\n[SELECT 1]\n";
    for (setting, node, text, wanted) in [
        ("set enable_bitmapscan = off", "Index Scan", "execute whole(2)", both),
        ("set enable_bitmapscan = off", "Index Only Scan", "execute alone(2)", one),
        ("set enable_indexscan = off", "Bitmap Index Scan", "execute whole(2)", both),
    ] {
        for text in ["discard plans", "set enable_bitmapscan = on", "set enable_indexscan = on"] {
            c.send(text);
        }
        c.send(setting);
        let plan = c.send(&format!("explain (costs off) {text}"));
        assert!(plan.contains(node), "{plan}");
        for level in ["read committed", "repeatable read"] {
            for change in ["reindex index lk_a", "drop index lk_a; create index lk_a on lk (a)"] {
                c.send(&format!("begin isolation level {level}"));
                c.send("select 1 from pg_class limit 1");
                let mut other = c.another();
                let answer = other.send(change);
                assert!(!answer.contains("ERROR"), "{change}: {answer}");
                assert_eq!(c.send(text), wanted, "{node}, {level}, {change}");
                c.send("commit");
            }
        }
    }
}
