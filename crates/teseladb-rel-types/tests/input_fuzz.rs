//! Broken inputs of the scalar types, as text and in binary, and broken patterns of the functions that read one: an error,
//! never a panic, and what is read is read again from its own text (029, 027 FR-020).

use teseladb_rel_core::ids::{pg_collation, pg_type as t};
use teseladb_rel_core::{Datum, FnTable, Oid, Session, SqlResult, functions as f};
use teseladb_rel_testkit::{Kit, fuzz};

/// About how many inputs each type is given.
const ROUNDS: u64 = 2_000;
/// Splits the arguments in an entry of a corpus.
const SPLIT: char = '|';

fn kit() -> Kit {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    Kit::with_table(table)
}

/// Reads a value with the input function of its type, or with the one that receives it.
fn read(s: &mut Session, type_oid: Oid, function: Oid, value: Datum) -> SqlResult<Option<Datum>> {
    let element = s.type_info(type_oid)?.element;
    let args = [Some(value), Some(element.into()), Some((-1).into())];
    let given = s.function(function)?.arg_types.len();
    s.call(function, Oid::INVALID, &args[..given])
}

/// What the protocol can bring in a text: valid in the encoding and without zeros.
fn text_of(bytes: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes).ok()?.split('\0').next()
}

/// Whether the zone of a `timetz` is further from UTC than a number can say, as that of `15:00 abc40`: its own text is of
/// another zone or of none, here and in the reference.
fn is_too_far(value: &Datum) -> bool {
    const LIMIT: i32 = 16 * 3600;
    let zone = value.as_bytes().unwrap()[8..].try_into().unwrap();
    i32::from_le_bytes(zone).abs() >= LIMIT
}

fn text(type_oid: Oid, corpus: &[&str]) {
    let mut kit = kit();
    let s = &mut kit.session;
    let [input, output, ..] = s.type_info(type_oid).unwrap().io;
    for good in corpus {
        assert!(read(s, type_oid, input, (*good).into()).is_ok(), "{good}");
    }
    fuzz::run(corpus, ROUNDS, |bytes| {
        let Some(text) = text_of(bytes) else { return };
        let Ok(Some(value)) = read(s, type_oid, input, text.into()) else { return };
        if type_oid == t::TIMETZOID && is_too_far(&value) {
            return;
        }
        let written = s.call(output, Oid::INVALID, &[Some(value)]).unwrap().unwrap();
        let again = read(s, type_oid, input, written.clone());
        let Ok(Some(again)) = again else { panic!("{text:?}: {written:?}: {again:?}") };
        let twice = s.call(output, Oid::INVALID, &[Some(again)]).unwrap();
        assert_eq!(twice, Some(written), "{text:?}");
    });
}

fn binary(type_oid: Oid, corpus: &[&str]) {
    let mut kit = kit();
    let s = &mut kit.session;
    let [input, _, receive, send] = s.type_info(type_oid).unwrap().io;
    let mut good = Vec::new();
    for text in corpus {
        let value = read(s, type_oid, input, (*text).into()).unwrap();
        good.push(s.call(send, Oid::INVALID, &[value]).unwrap().unwrap());
    }
    fuzz::run(&[], ROUNDS, |noise| {
        let _ = read(s, type_oid, receive, Datum::bytes(noise));
        // The noise says which good message to break and where.
        let [which, at, bits, cut, ..] = noise else { return };
        let mut bytes = good[*which as usize % good.len()].as_bytes().unwrap().to_vec();
        if bytes.is_empty() {
            return;
        }
        let at = *at as usize % bytes.len();
        bytes[at] ^= bits;
        let end = if cut % 4 == 0 { at } else { bytes.len() };
        if let Ok(Some(value)) = read(s, type_oid, receive, Datum::bytes(&bytes[..end])) {
            s.call(send, Oid::INVALID, &[Some(value)]).unwrap();
        }
    });
}

fn both(type_oid: Oid, corpus: &[&str]) {
    text(type_oid, corpus);
    binary(type_oid, corpus);
}

/// Calls functions with the texts of an entry, as many as each one takes; the rest of its arguments are `more`.
fn calls(functions: &[(Oid, usize)], more: &[Datum], corpus: &[&str]) {
    let mut kit = kit();
    let s = &mut kit.session;
    fuzz::run(corpus, ROUNDS, |bytes| {
        let Some(text) = text_of(bytes) else { return };
        for (function, texts) in functions {
            let mut args: Vec<_> = more.iter().cloned().map(Some).collect();
            let mut parts = text.splitn(*texts, SPLIT);
            args.extend((0..*texts).map(|_| Some(parts.next().unwrap_or("").into())));
            let _ = s.call(*function, pg_collation::DEFAULT_COLLATION_OID, &args);
        }
    });
}

#[test]
fn numbers() {
    let integers = ["0", " -42 ", "0x7F", "0o17", "0b1010", "1_000", "+7"];
    for type_oid in [t::INT2OID, t::INT4OID, t::INT8OID] {
        both(type_oid, &integers);
    }
    let floats = ["1.5", "-0", "NaN", " inf ", "-Infinity", "1e-30", "123456.789e3"];
    both(t::FLOAT4OID, &floats);
    both(t::FLOAT8OID, &floats);
    let numerics = ["0.000", "-12345678901234567890.0123456789", "NaN", "1e100", "0xFF", "1_0.5"];
    both(t::NUMERICOID, &numerics);
    both(t::MONEYOID, &["$1,234.56", "(7.5)", "-$0.01", "92233720368547758.07"]);
    for type_oid in [t::OIDOID, t::OID8OID, t::XIDOID, t::XID8OID, t::CIDOID] {
        both(type_oid, &["0", "42", "4294967295"]);
    }
}

#[test]
fn texts() {
    both(t::BOOLOID, &["t", " FALSE ", "yes", "off", "1"]);
    both(t::BYTEAOID, &["\\x00fF 12", "a\\\\b\\001", ""]);
    both(t::BITOID, &["1", "0"]);
    both(t::VARBITOID, &["B1010", "xAf", "", "0110"]);
    both(t::CHAROID, &["a", "\\377", ""]);
    both(t::NAMEOID, &["pg_class", "ñandú 日本"]);
    both(
        t::UUIDOID,
        &["{a0eebc99-9c0b4ef8-bb6d6bb9-bd380a11}", "A0EEBC999C0B4EF8BB6D6BB9BD380A11"],
    );
    both(t::PG_LSNOID, &["16/B374D848", "0/0"]);
    both(t::TIDOID, &["(0,1)", "(4294967295,65535)"]);
}

#[test]
fn networks() {
    both(t::INETOID, &["192.168.1.226/24", "::ffff:1.2.3.4", "10:23::f1/64"]);
    both(t::CIDROID, &["192.168.1.0/26", "10", "::/0", "2001:db8::/32"]);
    both(t::MACADDROID, &["08:00:2b:01:02:03", "08002b-010203", "0800.2b01.0203"]);
    both(t::MACADDR8OID, &["08:00:2b:01:02:03:04:05", "08002b010203"]);
}

#[test]
fn shapes() {
    both(t::POINTOID, &["(1,2)", " 1e3 , -Infinity ", "(NaN,0)"]);
    both(t::LINEOID, &["{1,-1,0}", "[(1,2),(3,4)]", "1,2,3,4"]);
    both(t::LSEGOID, &["[(1,2),(3,4)]", "(1,2),(3,4)"]);
    both(t::BOXOID, &["(1,2),(3,4)", "((3,1),(0,5))"]);
    both(t::PATHOID, &["((1,2),(3,4))", "[(0,0),(3,0),(4,5)]", "1,2,3,4"]);
    both(t::POLYGONOID, &["((1,2),(3,4),(5,0))", "(0,0)"]);
    both(t::CIRCLEOID, &["<(1,2),3>", "((1,2),3)", "1,2,3"]);
}

#[test]
fn times() {
    let moments = [
        "1997-02-10 17:32:01.4 -07:00",
        "Mon Feb 10 17:32:01 1997 PST",
        "infinity",
        "J2452271+08",
        "20011227T040506+08",
        "0097-02-16 BC",
        "2001-09-22T18:19:20 America/New_York",
        "epoch",
    ];
    both(t::TIMESTAMPOID, &moments);
    both(t::TIMESTAMPTZOID, &moments);
    both(t::DATEOID, &["January 8, 1999", "1999.008", "08-Jan-99", "-infinity", "J2451187"]);
    both(t::TIMEOID, &["04:05:06.789", "0405", "04:05 PM", "24:00:00"]);
    both(t::TIMETZOID, &["04:05:06-08:00", "2003-04-12 04:05:06 America/New_York", "15:00 zulu"]);
    let lengths = [
        "1 year 2 mons -3 days 04:05:06.5",
        "P1Y2M3DT4H5M6S",
        "P0001-02-03T04:05:06",
        "@ 1 century 2.5 weeks ago",
        "1-2 3 4:05",
        "-infinity",
    ];
    both(t::INTERVALOID, &lengths);
}

#[test]
fn formats() {
    let dates = [
        "2011-12-18 23:38:15|YYYY-MM-DD HH24:MI:SS",
        "Sat Dec 20 1997|FMDy Mon DD YYYY",
        "97/2/16 8:14:30.123456|FMYY/FMMM/FMDD HH12:MI:SS.US AM",
        "2005527|IYYYIWID",
        "19971 -5|YYYYDDD OF",
        "a \"b\\\"c\" x|\"text\" TMMonth J RM Q",
        "2,020-10|Y,YYY-MM\\\"tz",
    ];
    calls(&[(f::F_TO_DATE, 2), (f::F_TO_TIMESTAMP_TEXT_TEXT, 2)], &[], &dates);
    calls(
        &[(f::F_TO_NUMBER, 2)],
        &[],
        &["-34,338,492.654|99G999G999D999", "<$5th>|PRL99TH", "MMXX|RN"],
    );
    let shown = [
        "FMDDDth TMDay, Month YYYY BC HH12:MI:SS.FF6 TZ OF",
        "\"q\\\"\" IYYY-IW-ID SSSSS CC SP J",
        "Y,YYY rm RM Dy",
    ];
    let moment = [Datum::Int8(-61_000_000_123_456)];
    calls(&[(f::F_TO_CHAR_TIMESTAMP_TEXT, 1), (f::F_TO_CHAR_TIMESTAMPTZ_TEXT, 1)], &moment, &shown);
    let numbers = ["FM999,999.009PR", "S0G0D99MI", "RN", "9.99EEEE", "99V999th", "L\"x\"9SG", "$0"];
    calls(&[(f::F_TO_CHAR_FLOAT8_TEXT, 1)], &[Datum::Float8(-1234.5678)], &numbers);
    calls(&[(f::F_TO_CHAR_INT4_TEXT, 1)], &[Datum::Int4(-485)], &numbers);
}

#[test]
fn patterns() {
    let regexes = [
        "foobarbequebaz|(bar)(beque)|\\2-\\1&|g",
        "aaa|(?:a|ab){1,3}?(?=b)|x|gi",
        "Ñandú 12|^[[:alpha:]]+\\s*\\d{2,}$|\\\\|x",
        "abab|(ab)\\1|[\\m\\M\\y]|n",
        "a.b|***=a.b|é|",
        "x|[^a-c[.hyphen.][=e=]]*\\u00e9\\x41|y|c",
    ];
    let functions = [
        (f::F_REGEXP_REPLACE_TEXT_TEXT_TEXT_TEXT, 4),
        (f::F_TEXTREGEXEQ, 2),
        (f::F_REGEXP_COUNT_TEXT_TEXT, 2),
        (f::F_SIMILAR_TO_ESCAPE_TEXT, 1),
    ];
    calls(&functions, &[], &regexes);
    let likes = ["hawkeye|h%aw_|\\", "ind\\_io|_%\\_%|%", "ñ|Ñ%|", "a|\\|\\"];
    let functions = [(f::F_TEXTLIKE, 2), (f::F_TEXTICLIKE, 2), (f::F_LIKE_ESCAPE_TEXT_TEXT, 2)];
    calls(&functions, &[], &likes);
}

#[test]
fn codes() {
    let corpus = [
        "SGVsbG8gd29ybGQ=|base64",
        "SGVsbG8_d29ybGQ-|base64url",
        "1234 aF|hex",
        "a\\\\b\\012|escape",
        "91IMOR3F41BMUSJCCG======|base32hex",
        "h\u{e9}|UTF8",
        "x|LATIN1",
        "日本|EUC_JP",
        "Schema.\"a \"\"b\".c|x",
        "\\0441\\+01F600|NFKD",
    ];
    let functions = [
        (f::F_DECODE, 2),
        (f::F_CONVERT_TO, 2),
        (f::F_NORMALIZE, 2),
        (f::F_UNISTR, 1),
        (f::F_PARSE_IDENT, 1),
        (f::F_PG_SIZE_BYTES, 1),
        (f::F_TO_REGTYPE, 1),
        (f::F_TO_REGCLASS, 1),
        (f::F_TO_REGPROCEDURE, 1),
        (f::F_TO_REGOPERATOR, 1),
    ];
    calls(&functions, &[], &corpus);
}
