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

/// Without a target every constraint of the table counts, and a row that one refuses is not left there.
#[test]
fn a_row_that_an_exclusion_refuses_is_not_added_on_conflict_do_nothing() {
    let mut c = Client::new();
    for text in [
        "create table ex (a int, r int4range, exclude using gist (r with &&))",
        "create table wo (id int4range, at daterange, u int unique, \
         constraint k primary key (id, at without overlaps))",
        "create table pa (a int, r int4range) partition by list (a)",
        "create table pa1 partition of pa for values in (1)",
        "alter table pa1 add exclude using gist (r with &&)",
        "insert into ex values (1, '[1,10)')",
        "insert into wo values ('[1,2)', '[2000-01-01,2010-01-01)', 1)",
        "insert into pa values (1, '[1,10)')",
    ] {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    let year = "'[2005-01-01,2006-01-01)'";
    for (text, answer) in [
        ("insert into ex values (2, '[2,3)'), (3, '[20,30)'), (4, '[25,26)')", "[INSERT 0 1]\n"),
        (
            &format!(
                "insert into wo values ('[1,2)', {year}, 2), ('[2,3)', {year}, 1), ('[2,3)', {year}, 3)"
            ),
            "[INSERT 0 1]\n",
        ),
        ("insert into pa values (1, '[2,3)')", "[INSERT 0 0]\n"),
    ] {
        assert_eq!(c.send(&format!("{text} on conflict do nothing")), answer, "{text}");
    }
    assert_eq!(c.send("select * from ex"), "a|r\n1|[1,10)\n3|[20,30)\n[SELECT 2]\n");
    assert_eq!(c.send("select id, u from wo order by u"), "id|u\n[1,2)|1\n[2,3)|3\n[SELECT 2]\n");
    assert_eq!(c.send("select * from pa"), "a|r\n1|[1,10)\n[SELECT 1]\n");
}
