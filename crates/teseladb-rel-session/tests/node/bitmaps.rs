//! The rows that several indexes find together, over the store of the tables.

use crate::statements::Client;

/// The rows are counted twice: by the indexes and by reading all of the table, which is what they have to agree with.
#[test]
fn several_indexes_find_each_row_once() {
    let mut c = Client::new();
    let made = [
        "create table ta (h int, t int)",
        "insert into ta select i % 100, i % 1000 from generate_series(0, 9999) i",
        "create index ta_h on ta (h)",
        "create index ta_t on ta (t)",
        "analyze ta",
    ];
    for text in made {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    let check = |c: &mut Client, both: &str, any: &str, wanted: [u32; 2]| {
        for (condition, wanted) in [(both, wanted[0]), (any, wanted[1])] {
            let text = format!("select count(*), count(distinct ctid) from ta where {condition}");
            let answer = format!("count|count\n{wanted}|{wanted}\n[SELECT 1]\n");
            c.send("set enable_seqscan = off; set enable_indexscan = off");
            let plan = c.send(&format!("explain (costs off) {text}"));
            assert!(plan.contains("BitmapAnd") || plan.contains("BitmapOr"), "{plan}");
            assert_eq!(c.send(&text), answer, "{condition}");
            c.send("reset enable_seqscan; reset enable_indexscan; set enable_bitmapscan = off");
            assert_eq!(c.send(&text), answer, "{condition}, without them");
            c.send("reset enable_bitmapscan");
        }
    };
    check(&mut c, "h = 42 and t = 42", "h = 42 or t = 43 or t = 142", [10, 110]);
    // The entries of the other index stay as they were.
    let changes = [
        (
            "update ta set t = t + 1 where h = 42",
            "h = 42 and t = 43",
            "h = 42 or t = 43 or t = 142",
        ),
        ("update ta set h = h + 1 where t = 43", "h = 43 and t = 43", "h = 43 or t = 43"),
    ];
    for (change, both, any) in changes {
        assert!(c.send(change).starts_with("[UPDATE "), "{change}");
        check(&mut c, both, any, [10, 110]);
    }
}

/// The answers are those of the reference.
#[test]
fn a_list_of_values_is_looked_for_in_an_index_that_takes_none() {
    let mut c = Client::new();
    let made = [
        "create table words (id int, a tsvector, p point)",
        "insert into words select i, to_tsvector('simple', 'w' || i % 10 || ' x' || i % 7), \
         point(i, i) from generate_series(1, 200) i",
        "analyze words",
        "set enable_seqscan = off; set enable_indexonlyscan = off",
    ];
    for text in made {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    let check = |c: &mut Client, condition: &str, wanted: u32| {
        let text = format!("select count(*) from words where {condition}");
        let plan = c.send(&format!("explain (costs off) {text}"));
        assert!(plan.contains("Bitmap Index Scan"), "{plan}");
        assert_eq!(c.send(&text), format!("count\n{wanted}\n[SELECT 1]\n"), "{condition}");
    };
    for method in ["gist", "gin"] {
        c.send(&format!("create index words_a on words using {method} (a)"));
        check(&mut c, "a @@ any ('{w1,x3}')", 46);
        check(&mut c, "a @@ any ('{w1&x3,w2,null,w2}')", 23);
        check(&mut c, "a @@ any ('{}')", 0);
        c.send("drop index words_a");
    }
    c.send("create index words_p on words using spgist (p)");
    check(&mut c, "p <@ any (array[box '((0,0),(5,5))', box '((3,3),(9,9))'])", 9);
    c.send("drop index words_p; create index words_id on words using brin (id)");
    check(&mut c, "id = any ('{7,8,900}')", 2);
}
