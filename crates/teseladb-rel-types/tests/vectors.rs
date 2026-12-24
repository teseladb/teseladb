//! Every function against what the reference answered to the same calls (029 SC-001). The files come from
//! `scripts/rel-vectors.py`.

use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_rel_core::fmgr::{FnInfo, FnState};
use teseladb_rel_core::ids::{pg_collation, pg_type};
use teseladb_rel_core::{
    Datum, FnCall, FnTable, Oid, PgFn, Row, Session, SqlError, SqlResult, functions, record, states,
};
use teseladb_rel_testkit::Kit;
use teseladb_rel_types::{input, vector};

/// The text of a value that COPY wrote.
fn unescape(field: &str) -> String {
    let mut out = String::new();
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next() {
                Some('n') => '\n',
                Some('t') => '\t',
                Some('r') => '\r',
                Some('b') => '\x08',
                Some('f') => '\x0c',
                Some('v') => '\x0b',
                Some(c) => c,
                None => '\\',
            },
            c => c,
        });
    }
    out
}

fn invoke(
    s: &mut Session,
    name: &str,
    function: PgFn,
    types: (&[Oid], Oid),
    args: &[Option<Datum>],
) -> SqlResult<Option<Datum>> {
    let info = FnInfo {
        oid: Oid(1),
        name: Rc::from(name),
        source: Rc::from(name),
        language: Oid(12),
        strict: true,
        returns_set: false,
        arg_types: types.0.to_vec(),
        result_type: types.1,
        variadic: false,
        function: Some(function),
    };
    // The arguments of the calls to the reference are texts changed to their type, with the collation of those.
    let mut collation = Oid::INVALID;
    for arg in types.0 {
        if s.type_info(*arg)?.collation.is_valid() {
            collation = pg_collation::DEFAULT_COLLATION_OID;
        }
    }
    s.invoke(&mut FnCall { args, collation, info: &info, state: &mut FnState::default() })
}

fn read(s: &mut Session, type_oid: Oid, text: &str) -> SqlResult<Option<Datum>> {
    if type_oid == pg_type::CSTRINGOID {
        return Ok(Some(text.into()));
    }
    let info = s.type_info(type_oid)?;
    let args = [Some(text.into()), Some(info.element.into()), Some((-1).into())];
    let given = s.function(info.io[0])?.arg_types.len();
    s.call(info.io[0], Oid::INVALID, &args[..given])
}

fn write(s: &mut Session, type_oid: Oid, value: Datum) -> SqlResult<String> {
    if type_oid == pg_type::CSTRINGOID {
        return Ok(value.as_str()?.to_owned());
    }
    if type_oid == pg_type::TEXTARRAYOID {
        let array = vector::open(s, &value)?;
        let values = array.values.iter().map(|v| v.as_ref().map_or(Ok("\x1e"), Datum::as_str));
        return Ok(values.collect::<SqlResult<Vec<_>>>()?.join("\x1f"));
    }
    let output = s.type_info(type_oid)?.io[1];
    let text = s.call(output, Oid::INVALID, &[Some(value)])?;
    text.as_ref().ok_or_else(|| SqlError::internal("no text"))?.as_str().map(str::to_owned)
}

/// Whether two answers are of the same order, or the same number but for the last bits, in which the libraries of
/// mathematics differ.
fn near(name: &str, type_oid: Oid, ours: &str, theirs: &str) -> bool {
    if type_oid == pg_type::INT4OID && name.contains("cmp") {
        // Only the sign of a comparison has a meaning.
        let sign =
            |t: &str| t.strip_prefix('=').and_then(|t| t.parse::<i32>().ok()).map(i32::signum);
        return sign(ours).is_some_and(|s| Some(s) == sign(theirs));
    }
    if type_oid != pg_type::FLOAT8OID {
        return false;
    }
    let number = |t: &str| t.strip_prefix('=').and_then(|t| t.parse::<f64>().ok());
    number(ours).zip(number(theirs)).is_some_and(|(a, b)| (a - b).abs() <= b.abs() * 4e-15)
}

fn answer(s: &mut Session, name: &str, function: PgFn, fields: &[String]) -> String {
    let result = Oid(fields[1].parse().unwrap());
    let types: Vec<Oid> = fields[2].split(',').map(|t| Oid(t.parse().unwrap())).collect();
    let mut run = || -> SqlResult<Option<String>> {
        let args = types
            .iter()
            .zip(fields[5].split('\x01'))
            .map(|(t, text)| if text == "\x02" { Ok(None) } else { read(s, *t, text) })
            .collect::<SqlResult<Vec<_>>>()?;
        let value = invoke(s, name, function, (&types, result), &args)?;
        value.map(|v| write(s, result, v)).transpose()
    };
    match run() {
        Ok(Some(text)) => format!("={text}"),
        Ok(None) => "null".into(),
        Err(e) => format!("!{} {}", e.code.as_str(), e.message),
    }
}

fn set<'a>(s: &mut Session, settings: impl IntoIterator<Item = &'a str>) {
    for (name, value) in settings.into_iter().filter_map(|kv| kv.split_once('=')) {
        s.guc.set(name, value);
    }
}

/// Compares every call of a file and fails with the ones that differ, by function.
fn check(file: &str) {
    let register = || {
        let mut table = FnTable::default();
        teseladb_rel_types::register(&mut table);
        table
    };
    let (table, mut kit) = (register(), Kit::with_table(register()));
    let mut wrong: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut settings = String::new();
    let base = ["timezone=America/New_York", "datestyle=ISO, MDY"];
    set(&mut kit.session, base);
    // An hour without a date depends on the day of the call.
    let now = file.lines().next().and_then(|line| line.strip_prefix("now\t"));
    if let Some(now) = now {
        kit.clock.set(now.parse().unwrap());
    }
    for line in file.lines().skip(now.map_or(0, |_| 1)) {
        let line = line.replace("{style}", PRODUCT_LOWER);
        let fields: Vec<String> = line.split('\t').map(unescape).collect();
        let name = &fields[0];
        let Some(function) = table.get(name) else {
            wrong.entry(name.clone()).or_default().push("is not registered".into());
            continue;
        };
        if fields[3] != settings {
            for name in settings.split(';').filter_map(|kv| kv.split_once('=')).map(|kv| kv.0) {
                kit.session.guc.clear(name);
            }
            settings.clone_from(&fields[3]);
            set(&mut kit.session, base.into_iter().chain(settings.split(';')));
        }
        let ours = answer(&mut kit.session, name, function, &fields);
        if ours != fields[4] && !near(name, Oid(fields[1].parse().unwrap()), &ours, &fields[4]) {
            let args = fields[5].replace('\x01', " | ");
            wrong.entry(name.clone()).or_default().push(format!(
                "({args}) [{settings}]\n      ours {ours}\n    theirs {}",
                fields[4]
            ));
        }
    }
    let total: usize = wrong.values().map(Vec::len).sum();
    let shown: Vec<String> = wrong
        .iter()
        .map(|(name, calls)| {
            format!("{name}: {}\n  {}", calls.len(), calls[..calls.len().min(3)].join("\n  "))
        })
        .collect();
    assert!(wrong.is_empty(), "{total} calls of {} functions:\n{}", wrong.len(), shown.join("\n"));
}

#[test]
fn numbers_answer_as_the_reference() {
    check(include_str!("vectors/numbers.tsv"));
}

#[test]
fn identifiers_and_hashes_answer_as_the_reference() {
    check(include_str!("vectors/ids.tsv"));
}

#[test]
fn texts_answer_as_the_reference() {
    check(include_str!("vectors/text.tsv"));
}

#[test]
fn regular_expressions_answer_as_the_reference() {
    check(include_str!("vectors/regex.tsv"));
}

#[test]
fn geometry_answers_as_the_reference() {
    check(include_str!("vectors/geo.tsv"));
}

#[test]
fn dates_answer_as_the_reference() {
    check(include_str!("vectors/dates.tsv"));
}

#[test]
fn formats_answer_as_the_reference() {
    check(include_str!("vectors/to_char.tsv"));
}

#[test]
fn addresses_bits_and_money_answer_as_the_reference() {
    check(include_str!("vectors/net.tsv"));
}

#[test]
fn conversions_answer_as_the_reference() {
    check(include_str!("vectors/convert.tsv"));
}

#[test]
fn types_without_values_refuse_them_as_the_reference() {
    check(include_str!("vectors/pseudo.tsv"));
}

/// What an input function leaves to who calls it.
fn soft_answer(s: &mut Session, text: &str, type_oid: Oid, type_mod: i32) -> String {
    match input::read(s, text, type_oid, type_mod) {
        Ok(Ok(_)) => "ok".into(),
        Ok(Err(e)) => {
            let parts =
                [Some(e.code.as_str().into()), Some(e.message), e.fields.detail, e.fields.hint];
            format!("?{}", parts.into_iter().flatten().collect::<Vec<String>>().join(" | "))
        }
        Err(e) => format!("!{} {}", e.code.as_str(), e.message),
    }
}

#[test]
fn input_functions_leave_the_errors_that_the_reference_leaves() {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    let mut kit = Kit::with_table(table);
    let s = &mut kit.session;
    set(s, ["timezone=America/New_York", "datestyle=ISO, MDY"]);
    let mut wrong = Vec::new();
    for line in include_str!("vectors/soft.tsv").lines().skip(1) {
        let line = line.replace("{style}", PRODUCT_LOWER);
        let fields: Vec<String> = line.split('\t').map(unescape).collect();
        let (type_oid, type_mod) = (Oid(fields[1].parse().unwrap()), fields[2].parse().unwrap());
        let ours = soft_answer(s, &fields[5], type_oid, type_mod);
        if ours != fields[4] {
            let (name, text) = (&fields[0], &fields[5]);
            wrong.push(format!("{name} {type_mod} ({text})\n   {ours}\n   {}", fields[4]));
        }
    }
    let shown = wrong[..wrong.len().min(40)].join("\n");
    assert!(wrong.is_empty(), "{} calls:\n{shown}", wrong.len());
}

/// The type of a name, in place of the functions of the catalogs.
fn type_of(c: &FnCall<'_>) -> SqlResult<Option<(Oid, i32)>> {
    Ok(match c.arg_str(0)? {
        "int4" => Some((pg_type::INT4OID, -1)),
        "varchar(2)" => Some((pg_type::VARCHAROID, 6)),
        _ => None,
    })
}

#[test]
fn a_text_says_what_is_wrong_with_it() {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    table.add(&[
        ("to_regtypemod", |_, c| Ok(type_of(c)?.map(|t| t.1.into()))),
        ("regtypein", |_, c| {
            let name = c.arg_str(0)?;
            let known = type_of(c)?.map(|t| Some(t.0.into()));
            known.ok_or_else(|| {
                SqlError::new(states::UNDEFINED_OBJECT, format!("type \"{name}\" does not exist"))
            })
        }),
    ]);
    let mut kit = Kit::with_table(table);
    let s = &mut kit.session;
    let mut ask = |function: Oid, text: &str, name: &str| {
        s.call(function, Oid::INVALID, &[Some(text.into()), Some(name.into())])
    };
    for (text, name, valid) in [
        ("12", "int4", true),
        ("x", "int4", false),
        ("ab", "varchar(2)", true),
        ("abc", "varchar(2)", false),
    ] {
        let answer = ask(functions::F_PG_INPUT_IS_VALID, text, name).unwrap();
        assert_eq!(answer, Some(valid.into()), "{text} {name}");
    }
    let error = ask(functions::F_PG_INPUT_IS_VALID, "1", "nope").unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.message.as_str()),
        ("42704", "type \"nope\" does not exist")
    );
    let right = ask(functions::F_PG_INPUT_ERROR_INFO, "ab", "varchar(2)").unwrap().unwrap();
    let wrong = ask(functions::F_PG_INPUT_ERROR_INFO, "abc", "varchar(2)").unwrap().unwrap();
    assert_eq!(record::deform(s, &right).unwrap().1, Row(vec![None, None, None, None]));
    let (desc, row) = record::deform(s, &wrong).unwrap();
    let names: Vec<&str> = desc.attributes.iter().map(|a| &*a.name).collect();
    assert_eq!(names, ["message", "detail", "hint", "sql_error_code"]);
    let message = "value too long for type character varying(2)";
    assert_eq!(row, Row(vec![Some(message.into()), None, None, Some("22001".into())]));
}

#[test]
fn sizes_and_parts_of_names_answer_as_the_reference() {
    check(include_str!("vectors/misc.tsv"));
}
