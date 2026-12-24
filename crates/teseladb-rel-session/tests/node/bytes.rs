//! Types whose values have the same bytes and are held in another way. The answers are those of a server of the reference.

use crate::statements::Client;

/// Sends some statements that answer nothing but their tag.
fn made(c: &mut Client, statements: &[&str]) {
    for text in statements {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
}

#[track_caller]
fn check(c: &mut Client, text: &str, answer: &str) {
    assert_eq!(c.send(text), answer, "{text}");
}

#[test]
fn a_type_like_an_integer_holds_integers() {
    let mut c = Client::new();
    made(
        &mut c,
        &[
            "create type myint",
            "create function myintin(cstring) returns myint language internal strict immutable as 'int4in'",
            "create function myintout(myint) returns cstring language internal strict immutable as 'int4out'",
            "create type myint (input = myintin, output = myintout, like = int4)",
            "create cast (int4 as myint) without function",
            "create cast (myint as int4) without function",
            "create cast (myint as oid) without function",
            "create table likes (a int primary key, b myint, c myint[])",
            "insert into likes values (1, '-7', '{-1,2}'), (2, 3::int4::myint, array[4::int4::myint])",
        ],
    );
    check(
        &mut c,
        "select a, b, c, b::int4 + 1, b::oid, c[1]::int4 from likes order by a",
        "a|b|c|?column?|b|c\n1|-7|{-1,2}|-6|4294967289|-1\n2|3|{4}|4|3|4\n[SELECT 2]\n",
    );
}

#[test]
fn a_type_like_a_float_that_reads_integers_has_the_bytes_of_both() {
    let mut c = Client::new();
    made(
        &mut c,
        &[
            "create type xfloat4",
            "create function xfloat4in(cstring) returns xfloat4 language internal strict immutable as 'int4in'",
            "create function xfloat4out(xfloat4) returns cstring language internal strict immutable as 'int4out'",
            "create type xfloat4 (input = xfloat4in, output = xfloat4out, like = float4)",
            "create cast (xfloat4 as float4) without function",
            "create cast (float4 as xfloat4) without function",
            "create cast (integer as xfloat4) without function",
        ],
    );
    check(
        &mut c,
        "select f, f::int4::xfloat4::float4, f::float4::xfloat4 from (values (1065353216), (-1082130432)) v (f) order by 1",
        "f|f|f\n-1082130432|-1|-830406656\n1065353216|1|1316880384\n[SELECT 2]\n",
    );
}

#[test]
fn a_type_like_a_float_of_eight_bytes_has_the_bytes_of_a_bigint() {
    let mut c = Client::new();
    made(
        &mut c,
        &[
            "create type xfloat8",
            "create function xfloat8in(cstring) returns xfloat8 language internal strict immutable as 'int8in'",
            "create function xfloat8out(xfloat8) returns cstring language internal strict immutable as 'int8out'",
            "create type xfloat8 (input = xfloat8in, output = xfloat8out, like = float8)",
            "create cast (xfloat8 as float8) without function",
            "create cast (float8 as xfloat8) without function",
            "create cast (bigint as xfloat8) without function",
        ],
    );
    check(
        &mut c,
        "select f, f::xfloat8::float8, 1.5::float8::xfloat8 from (values (4607182418800017408)) v (f)",
        "f|f|xfloat8\n4607182418800017408|1|4609434218613702656\n[SELECT 1]\n",
    );
}

#[test]
fn a_type_like_a_bigint_holds_bigints() {
    let mut c = Client::new();
    made(
        &mut c,
        &[
            "create type mybig",
            "create function mybigin(cstring) returns mybig language internal strict immutable as 'int8in'",
            "create function mybigout(mybig) returns cstring language internal strict immutable as 'int8out'",
            "create type mybig (input = mybigin, output = mybigout, like = int8)",
            "create cast (mybig as int8) without function",
            "create cast (int8 as mybig) without function",
            "create table bigs (a mybig, b mybig[])",
            "insert into bigs values ('-7', '{9000000000,-1}'), (5::int8::mybig, null)",
        ],
    );
    check(
        &mut c,
        "select a, b, a::int8 + 1, b[1]::int8 from bigs order by a::int8",
        "a|b|?column?|b\n-7|{9000000000,-1}|-6|9000000000\n5|null|6|null\n[SELECT 2]\n",
    );
}

#[test]
fn a_transaction_is_compared_with_an_integer() {
    let mut c = Client::new();
    made(&mut c, &["create table likes (a int primary key)", "insert into likes values (1), (2)"]);
    check(
        &mut c,
        "select a, xmax = 0, xmax <> 0, xmin = 0 from likes order by a",
        "a|?column?|?column?|?column?\n1|t|f|f\n2|t|f|f\n[SELECT 2]\n",
    );
    check(
        &mut c,
        "select '4294967295'::xid = -1, '4294967295'::xid <> -1, '5'::xid = 5",
        "?column?|?column?|?column?\nt|f|t\n[SELECT 1]\n",
    );
}
