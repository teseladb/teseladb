//! What several sessions change at once in the row of the same relation: what is told in place stops nobody and is not taken
//! back, as in the reference.

use std::cell::Cell;
use std::rc::Rc;

use crate::statements::{Client, when_it_waits};

const TABLE: &str = "create table r (a int, b int, c int, d int); \
                     insert into r select i, i, i, i from generate_series(1, 100) i";
const TOLD: &str = "select relhasindex, reltuples from pg_class where relname = 'r'";

fn run(c: &mut Client, texts: &[&str]) {
    for text in texts {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
}

/// A table with rows, and a session in each of two nodes besides the one that made it.
fn table() -> (Client, Client, Client) {
    let mut a = Client::new();
    run(&mut a, &[TABLE]);
    let (b, c) = (a.another(), a.elsewhere());
    (a, b, c)
}

/// From here on none of these may wait.
fn nobody_waits(clients: &[&Client]) {
    for c in clients {
        when_it_waits(&c.cluster, || panic!("a session waits for another"));
    }
}

/// The indexes of the table, each with whether a search uses it and finds its row.
fn check_indexes(c: &mut Client, columns: &[&str]) {
    run(c, &["set enable_seqscan = off"]);
    for column in columns {
        let plan = c.send(&format!("explain (costs off) select * from r where {column} = 7"));
        assert!(plan.contains(&format!("r_{column}")), "{column}: {plan}");
        let found = c.send(&format!("select a from r where {column} = 7"));
        assert_eq!(found, "a\n7\n[SELECT 1]\n", "{column}");
    }
}

#[test]
fn two_indexes_of_a_table_are_made_at_once() {
    for in_other_node in [false, true] {
        let (mut a, mut b, mut c) = table();
        nobody_waits(&[&a, &b, &c]);
        run(&mut a, &["begin", "create index r_a on r (a)"]);
        let other = if in_other_node { &mut c } else { &mut b };
        run(other, &["create index r_b on r (b)"]);
        run(&mut a, &["commit"]);
        for client in [&mut a, &mut b, &mut c] {
            check_indexes(client, &["a", "b"]);
            assert_eq!(client.send(TOLD), "relhasindex|reltuples\nt|100\n[SELECT 1]\n");
        }
    }
}

#[test]
fn four_indexes_are_made_at_once_and_end_in_any_order() {
    let (mut a, mut b, mut c) = table();
    let mut d = c.another();
    nobody_waits(&[&a, &b, &c, &d]);
    run(&mut a, &["begin", "create index r_a on r (a)"]);
    run(&mut b, &["begin", "create unique index r_b on r (b)"]);
    run(&mut c, &["begin", "create index r_c on r (c)"]);
    run(&mut d, &["begin", "create index r_d on r (d)"]);
    for client in [&mut c, &mut a, &mut d, &mut b] {
        run(client, &["commit"]);
    }
    for client in [&mut a, &mut b, &mut c, &mut d] {
        check_indexes(client, &["a", "b", "c", "d"]);
    }
}

#[test]
fn an_index_that_is_undone_leaves_the_one_made_meanwhile() {
    for first_ends_first in [true, false] {
        let (mut a, mut b, mut c) = table();
        nobody_waits(&[&a, &b, &c]);
        run(&mut a, &["begin", "create index r_a on r (a)"]);
        run(&mut b, &["begin", "create index r_b on r (b)"]);
        if first_ends_first {
            run(&mut a, &["rollback"]);
            run(&mut b, &["commit"]);
        } else {
            run(&mut b, &["commit"]);
            run(&mut a, &["rollback"]);
        }
        for client in [&mut a, &mut b, &mut c] {
            check_indexes(client, &["b"]);
            let left = client
                .send("select indexrelid::regclass from pg_index where indrelid = 'r'::regclass");
            assert_eq!(left, "indexrelid\nr_b\n[SELECT 1]\n");
        }
    }
}

/// `index_update_stats`: what was counted is true whatever becomes of the index.
#[test]
fn what_an_index_told_of_its_table_stays_when_it_is_undone() {
    let (mut a, mut b, _) = table();
    run(&mut a, &["begin", "create index r_a on r (a)"]);
    assert_eq!(b.send(TOLD), "relhasindex|reltuples\nt|100\n[SELECT 1]\n");
    run(&mut a, &["rollback"]);
    for client in [&mut a, &mut b] {
        assert_eq!(client.send(TOLD), "relhasindex|reltuples\nt|100\n[SELECT 1]\n");
        assert_eq!(client.send("select a from r where a = 7"), "a\n7\n[SELECT 1]\n");
    }
    run(&mut b, &["vacuum r"]);
    assert_eq!(a.send(TOLD), "relhasindex|reltuples\nf|100\n[SELECT 1]\n");
}

/// A primary key takes the whole table: it waits for the index in course, and both stay.
#[test]
fn a_primary_key_waits_for_an_index_and_both_stay() {
    let (mut a, mut b, mut c) = table();
    run(&mut a, &["begin", "create index r_b on r (b)"]);
    let waited = Rc::new(Cell::new(false));
    let told = waited.clone();
    when_it_waits(&b.cluster, move || {
        run(&mut a, &["commit"]);
        told.set(true);
    });
    run(&mut b, &["alter table r add constraint r_a primary key (a)"]);
    assert!(waited.get());
    for client in [&mut b, &mut c] {
        check_indexes(client, &["a", "b"]);
    }
}

/// `intra-grant-inplace` of the reference: `GRANT` has no lock of the table, and neither of the two loses what the other did.
#[test]
fn a_privilege_and_an_index_keep_what_each_other_did() {
    let acl = "select relhasindex, relacl from pg_class where relname = 'r'";
    let both = "relhasindex|relacl\nt|{super=arwdDxtm/super,=r/super}\n[SELECT 1]\n";
    // The index first: nobody waits.
    let (mut a, mut b, mut c) = table();
    let owner = a.send("select current_user");
    let both = both.replace("super", owner.lines().nth(1).unwrap());
    // The row of the table is in the memory of the other session from before.
    run(&mut b, &["select * from r where a = 1"]);
    run(&mut a, &["begin", "create index r_a on r (a)"]);
    run(&mut b, &["grant select on r to public"]);
    run(&mut a, &["commit"]);
    assert_eq!(c.send(acl), both);
    check_indexes(&mut c, &["a"]);
    // The privilege first: the index waits for its end and tells its part over it.
    let (mut a, mut b, mut c) = table();
    run(&mut a, &["begin", "grant select on r to public"]);
    let waited = Rc::new(Cell::new(false));
    let told = waited.clone();
    when_it_waits(&b.cluster, move || {
        run(&mut a, &["commit"]);
        told.set(true);
    });
    run(&mut b, &["create index r_a on r (a)"]);
    assert!(waited.get());
    assert_eq!(c.send(acl), both);
    check_indexes(&mut c, &["a"]);
}

#[test]
fn a_privilege_is_given_while_a_transaction_that_counted_the_table_goes_on() {
    let (mut a, mut b, _) = table();
    nobody_waits(&[&a, &b]);
    run(&mut a, &["begin", "analyze r"]);
    run(&mut b, &["grant select on r to public"]);
    run(&mut a, &["commit"]);
    let told = "select reltuples, relacl is null from pg_class where relname = 'r'";
    assert_eq!(b.send(told), "reltuples|?column?\n100|f\n[SELECT 1]\n");
}

/// The transaction that changed the row itself tells it with the rest, whatever its level.
#[test]
fn an_index_of_a_table_of_its_own_transaction_goes_with_it() {
    for level in ["read committed", "repeatable read", "serializable"] {
        let (mut a, mut b, _) = table();
        run(&mut a, &[&format!("begin isolation level {level}"), "grant select on r to public"]);
        run(&mut a, &["create index r_a on r (a)", "create table n (a int)"]);
        run(&mut a, &["insert into n values (1)", "create index n_a on n (a)"]);
        assert_eq!(b.send(TOLD), "relhasindex|reltuples\nf|-1\n[SELECT 1]\n", "{level}");
        run(&mut a, &["commit"]);
        check_indexes(&mut b, &["a"]);
        let (mut a, _, _) = table();
        let look = "select relhasindex from pg_class where relname = 'r'";
        run(&mut a, &[&format!("begin isolation level {level}"), look]);
        run(&mut a, &["select * from r where a = 1", "create index r_a on r (a)", "commit"]);
        check_indexes(&mut a, &["a"]);
    }
}
