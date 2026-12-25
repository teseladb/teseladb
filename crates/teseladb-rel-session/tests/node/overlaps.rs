//! Keys `WITHOUT OVERLAPS`. The answers are those of the reference.

use crate::statements::Client;

#[test]
fn a_key_without_overlaps_takes_no_empty_range() {
    let mut c = Client::new();
    let made = [
        "create domain span as int4range",
        "create table r (id int4range, at daterange, \
         constraint k primary key (id, at without overlaps))",
        "create table m (id int4range, at datemultirange, \
         constraint u unique (id, at without overlaps) deferrable)",
        "create table d (id int4range, at span, constraint k3 unique (id, at without overlaps))",
        "insert into r values ('[1,2)', '[2018-01-01,2018-02-01)')",
        "insert into m values ('[1,2)', '{[2018-01-01,2018-02-01)}'), (null, null)",
    ];
    for text in made {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    let merge = "merge into r using (values (1)) v (n) on true \
                 when matched then update set at = 'empty'";
    for (table, text) in [
        ("r", "insert into r values ('[3,4)', 'empty')"),
        ("r", "insert into r values ('[3,4)', 'empty') on conflict do nothing"),
        ("r", "update r set at = 'empty'"),
        ("r", merge),
        ("m", "insert into m values ('[3,4)', '{}')"),
        ("m", "insert into m values (null, '{}')"),
        ("m", "update m set at = '{}' where id is null"),
        ("d", "insert into d values (null, 'empty')"),
    ] {
        let found = "ERROR: empty WITHOUT OVERLAPS value found in column \"at\" in relation";
        assert_eq!(c.send(text), format!("{found} \"{table}\"\n"), "{text}");
    }
    assert_eq!(c.send("insert into d values ('[1,2)', null)"), "[INSERT 0 1]\n");
    assert_eq!(c.send("select count(*) from r"), "count\n1\n[SELECT 1]\n");
}
