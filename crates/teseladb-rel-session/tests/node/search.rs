//! The searches of `tesela_search` over the store of the tables: their plan, their order, what each snapshot sees and what
//! the memory of another node has of them (038 FR-001 to FR-004).

use crate::statements::Client;

const BEST: &str =
    "select id from notes where body @@@ 'cat' order by tesela_score(notes) desc limit 3";

fn notes() -> Client {
    let mut c = Client::new();
    let made = [
        "create extension tesela_search",
        "create table notes (id int primary key, body text, price int)",
        "insert into notes select i, 'a dog and ' || i, i from generate_series(1, 500) i",
        // The more a text says a word and the shorter it is, the better.
        "insert into notes values (1001, 'cat cat cat', 1), (1002, 'cat cat dog', 2), (1003, 'cat dog dog', 3), \
         (1004, 'cat dog dog dog dog dog', 4)",
        "create index notes_search on notes using tesela_search (body, price)",
        "analyze notes",
    ];
    for text in made {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    c
}

fn ids(c: &mut Client, text: &str) -> Vec<i32> {
    let answer = c.send(text);
    let rows = answer.lines().filter_map(|l| l.parse().ok()).collect();
    assert!(answer.contains("[SELECT "), "{text}: {answer}");
    rows
}

#[test]
fn the_best_rows_come_from_the_index_without_a_sort() {
    let mut c = notes();
    let plan = c.send(&format!("explain (costs off) {BEST}"));
    assert_eq!(
        plan,
        "QUERY PLAN\nLimit\n  ->  Index Scan using notes_search on notes\n        Index Cond: (body @@@ 'cat'::text)\n[EXPLAIN]\n"
    );
    assert_eq!(ids(&mut c, BEST), [1001, 1002, 1003]);
    // The filter is of the index too, and does not change the order.
    let text = BEST.replace("order by", "and price > 1 order by");
    let plan = c.send(&format!("explain (costs off) {text}"));
    assert!(plan.contains("Index Cond: ((body @@@ 'cat'::text) AND (price > 1))"), "{plan}");
    assert!(!plan.contains("Sort"), "{plan}");
    assert_eq!(ids(&mut c, &text), [1002, 1003, 1004]);
    // However many are asked for, each one comes once.
    let all = "select id from notes where body @@@ 'dog' order by tesela_score(notes) desc";
    let mut found = ids(&mut c, all);
    found.sort_unstable();
    let expected: Vec<i32> = (1..=500).chain(1002..=1004).collect();
    assert_eq!(found, expected);
}

#[test]
fn a_search_sees_its_snapshot_in_every_node() {
    let mut c = notes();
    let mut other = c.elsewhere();
    assert_eq!(ids(&mut other, BEST), [1001, 1002, 1003]);
    other.send("begin isolation level repeatable read");
    assert_eq!(ids(&mut other, BEST), [1001, 1002, 1003]);
    c.send("begin");
    c.send("delete from notes where id = 1001");
    c.send("update notes set body = 'cat' where id = 7");
    c.send("insert into notes values (1005, 'cat cat', 5)");
    let own = ids(&mut c, BEST);
    assert!(!own.contains(&1001) && own.contains(&7) && own.contains(&1005), "{own:?}");
    // Nobody else sees them before they are committed, nor a snapshot from before afterwards.
    let mut third = other.another();
    assert_eq!(ids(&mut third, BEST), [1001, 1002, 1003]);
    c.send("commit");
    assert_eq!(ids(&mut other, BEST), [1001, 1002, 1003]);
    assert_eq!(ids(&mut third, BEST), own);
    other.send("commit");
    assert_eq!(ids(&mut other, BEST), own);
    c.send("begin; delete from notes where id = 7; rollback");
    assert_eq!(ids(&mut c, BEST), own);
}

#[test]
fn a_search_goes_over_any_column_of_its_index() {
    let mut c = notes();
    c.send("create table posts (id int primary key, title text, body text, price int)");
    c.send("insert into posts select id, 'post ' || id, body, price from notes");
    c.send("create index posts_search on posts using tesela_search (title, body, price)");
    c.send("analyze posts");
    let text =
        "select id from posts where body @@@ 'cat' order by tesela_score(posts) desc limit 3";
    let plan = c.send(&format!("explain (costs off) {text}"));
    assert!(plan.contains("Index Scan using posts_search on posts"), "{plan}");
    assert_eq!(ids(&mut c, text), [1001, 1002, 1003]);
    // Without a search the index gives nothing: the rows come from the table.
    let plan = c.send("explain (costs off) select id from posts where price = 3");
    assert!(!plan.contains("posts_search"), "{plan}");
    assert_eq!(ids(&mut c, "select id from posts where price = 3 order by id"), [3, 1003]);
}

/// The policies of a table are met by what its searches give and count, and the search goes on using its index.
#[test]
fn a_search_gives_only_what_the_policies_let_see() {
    let mut c = notes();
    for text in [
        "alter table notes add owner name default 'nobody'",
        "create role search_reader",
        "update notes set owner = 'search_reader' where id in (1002, 1004, 5)",
        "create policy own on notes using (owner = current_user)",
        "alter table notes enable row level security",
        "grant select on notes to search_reader",
        "set role search_reader",
    ] {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    let plan = c.send(&format!("explain (costs off) {BEST}"));
    assert!(plan.contains("Index Cond: (body @@@ 'cat'::text)"), "{plan}");
    assert!(plan.contains("Filter: (owner = CURRENT_USER)"), "{plan}");
    assert_eq!(ids(&mut c, BEST), [1002, 1004]);
    let counted = c.send("select count(*) from notes where body @@@ 'dog'");
    assert_eq!(counted, "count\n3\n[SELECT 1]\n");
    let facets = "select tesela_facets(notes, '{\"prices\": {\"type\": \"number\", \"path\": \"price\", \
                  \"boundaries\": [0, 3, 10]}}') from notes where body @@@ 'dog'";
    let given = c.send(facets);
    assert!(given.contains("\"count\": 1") && given.contains("\"count\": 2"), "{given}");
}
