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
