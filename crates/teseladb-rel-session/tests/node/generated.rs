//! Columns that are worked out when they are read. The answers are those of the reference.

use crate::statements::Client;

#[test]
fn a_condition_on_the_whole_row_has_its_generated_columns() {
    let mut c = Client::new();
    let made = [
        "create table g (a int, b int generated always as (a * 2) virtual)",
        "alter table g add constraint whole check (g is not null)",
        "create table told (g text)",
        "create function tell() returns trigger language plpgsql as \
         $$ begin insert into told values (new.a); return new; end $$",
        "create trigger t after insert on g for each row when (new.* is not null) \
         execute function tell()",
    ];
    for text in made {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    assert_eq!(c.send("insert into g values (1)"), "[INSERT 0 1]\n");
    let answer = c.send("insert into g values (null)");
    let error = "ERROR: new row for relation \"g\" violates check constraint \"whole\" \
                 (Failing row contains (null, virtual).)\n";
    assert_eq!(answer, error);
    assert_eq!(c.send("select * from told"), "g\n1\n[SELECT 1]\n");
    // The column that was dropped is a null of the row.
    c.send("alter table g add gone int; alter table g drop gone");
    let error = "ERROR: new row for relation \"g\" violates check constraint \"whole\" \
                 (Failing row contains (1, virtual).)\n";
    assert_eq!(c.send("insert into g values (1)"), error);
}

/// The calls of what the catalogs keep are as they were written: what they leave out is put when they are to run.
#[test]
fn a_kept_expression_has_the_arguments_its_calls_leave_out() {
    let mut c = Client::new();
    let made = [
        "create function f(a int, b int default 5) returns int immutable language sql \
         as 'select a + b'",
        "create function p(a int, b int default 5) returns int immutable language plpgsql \
         as 'begin return 10 * a + b; end'",
        "create domain o as int check (p(b => 1, a => value) > 0)",
        "create table d (a o check (f(a) > 0 and p(b => 1, a => a) > 0), \
         b int generated always as (p(a)) stored, \
         c int check (p(b => 7, a => a) <> 27)) \
         partition by range (p(b => 2, a => a))",
        "create table low partition of d for values from (0) to (31)",
        "create table high partition of d for values from (31) to (100)",
        "create table told (d text)",
        "create function tell() returns trigger language plpgsql as \
         $$ begin insert into told values (new.a); return new; end $$",
        "create trigger t after insert on d for each row when (p(b => 9, a => new.a) = 19) \
         execute function tell()",
    ];
    for text in made {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    assert_eq!(c.send("insert into d (a) values (1), (3)"), "[INSERT 0 2]\n");
    let rows = c.send("select tableoid::regclass, * from d order by a");
    assert_eq!(rows, "tableoid|a|b|c\nlow|1|15|null\nhigh|3|35|null\n[SELECT 2]\n");
    assert_eq!(c.send("select * from told"), "d\n1\n[SELECT 1]\n");
    let answer = c.send("insert into d (a) values (2)");
    let error = "ERROR: new row for relation \"low\" violates check constraint \"d_a_check1\"";
    assert!(answer.starts_with(error), "{answer}");
    let error = "ERROR: value for domain o violates check constraint \"o_check\"\n";
    assert_eq!(c.send("insert into d (a) values (-1)"), error);
}

/// Arguments given by name in another order are put in theirs: each of these values is another one if they are not.
#[test]
fn a_kept_call_has_its_named_arguments_in_their_place() {
    let mut c = Client::new();
    let made = [
        "create function p(a int, b int default 5) returns int immutable language plpgsql \
         as 'begin return 10 * a + b; end'",
        "create table n (a int check (p(b => 1, a => a) <> 21), \
         b int generated always as (p(b => 1, a => a)) stored)",
    ];
    for text in made {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    let refused = "ERROR: new row for relation \"n\" violates check constraint \"n_a_check\" \
                   (Failing row contains (2, 21).)\n";
    for (text, wanted) in [
        ("insert into n values (12), (1) returning *", "a|b\n12|121\n1|11\n[INSERT 0 2]\n"),
        ("insert into n values (2)", refused),
        ("update n set a = 3 where a = 1 returning *", "a|b\n3|31\n[UPDATE 1]\n"),
    ] {
        assert_eq!(c.send(text), wanted, "{text}");
    }
}

/// The other places that see the whole row: what a statement gives back and the policies of its table.
#[test]
fn a_whole_row_has_its_generated_columns_everywhere() {
    let mut c = Client::new();
    let made = [
        "create table g (a int, b int generated always as (a * 2) virtual)",
        "alter table g enable row level security",
        "create policy seen on g using (g is not null) with check ((g).b < 10)",
        "create role someone",
        "grant all on g to someone",
        "insert into g values (null)",
        "set role someone",
    ];
    for text in made {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    let refused = "ERROR: new row violates row-level security policy for table \"g\"\n";
    let merge = "merge into g using (values (2)) v (n) on b = n + 2 \
                 when matched and g is not null then update set a = 3 returning g";
    for (text, wanted) in [
        (
            "insert into g values (1) returning g, g is not null as x",
            "g|x\n(1,2)|t\n[INSERT 0 1]\n",
        ),
        ("insert into g values (5)", refused),
        ("update g set a = 6", refused),
        ("update g set a = 2 returning old, new", "old|new\n(1,2)|(2,4)\n[UPDATE 1]\n"),
        (merge, "g\n(3,6)\n[MERGE 1]\n"),
        ("delete from g returning old", "old\n(3,6)\n[DELETE 1]\n"),
    ] {
        assert_eq!(c.send(text), wanted, "{text}");
    }
}
