//! `$readPreference` (007 FR-013) as the reference router 9.0.4 reads it with `find` (measured):
//! the types of its fields, its rules, and where it is checked among the other arguments.

use teseladb_bson::{Document, Value};
use teseladb_router::read_pref::Mode;
use teseladb_wire::error::CommandError;
use teseladb_wire::generic::parse;

fn d(fields: &[(&str, Value)]) -> Document {
    let mut doc = Document::new();
    for (k, v) in fields {
        doc.push(*k, v.clone());
    }
    doc
}

fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

fn find(rp: Value) -> Document {
    d(&[("find", s("c")), ("$readPreference", rp)])
}

fn err<T: std::fmt::Debug>(r: Result<T, CommandError>) -> (i32, String) {
    let e = r.unwrap_err();
    (e.code.code, e.errmsg)
}

#[test]
fn a_read_preference_is_read_with_its_tags_and_staleness() {
    let tags = Value::Array(vec![
        Value::Document(d(&[("dc", s("east"))])),
        Value::Document(d(&[("dc", Value::Int32(1))])),
        s("x"),
    ]);
    let rp = d(&[
        ("mode", s("secondary")),
        ("maxStalenessSeconds", Value::Int64(100)),
        ("tags", tags),
        ("hedge", Value::Document(d(&[("enabled", Value::Boolean(true))]))),
        ("zz", Value::Int32(1)),
    ]);
    let p = parse(&find(Value::Document(rp)), "find").unwrap().read_pref.unwrap();
    assert_eq!(p.mode, Mode::Secondary);
    assert_eq!(p.max_staleness_ms, Some(100_000));
    assert_eq!(p.tag_sets, vec![Some(vec![("dc".to_owned(), "east".to_owned())]), None, None]);
    assert_eq!(parse(&d(&[("find", s("c"))]), "find").unwrap().read_pref, None);
    // Hedging off is fine with `primary`.
    let off = d(&[
        ("mode", s("primary")),
        ("hedge", Value::Document(d(&[("enabled", Value::Boolean(false))]))),
    ]);
    assert!(parse(&find(Value::Document(off)), "find").is_ok());
}

#[test]
fn bad_fields_get_the_reference_router_codes_and_messages() {
    let rp = |fields: &[(&str, Value)]| find(Value::Document(d(fields)));
    assert_eq!(
        err(parse(&find(s("nearest")), "find")),
        (
            14,
            "BSON field 'find.$readPreference' is the wrong type 'string', expected type 'object'"
                .into()
        )
    );
    assert_eq!(
        err(parse(&rp(&[("tags", Value::Array(vec![]))]), "find")),
        (40414, "BSON field 'readPreference.mode' is missing but a required field".into())
    );
    assert_eq!(
        err(parse(&rp(&[("mode", Value::Int32(1))]), "find")),
        (
            14,
            "BSON field 'readPreference.mode' is the wrong type 'int', expected type 'string'"
                .into()
        )
    );
    assert_eq!(
        err(parse(&rp(&[("mode", s("secondary")), ("maxStalenessSeconds", s("x"))]), "find")),
        (
            14,
            "BSON field 'readPreference.maxStalenessSeconds' is the wrong type 'string', expected \
             types '[int, long, double, decimal]'"
                .into()
        )
    );
    assert_eq!(
        err(parse(&rp(&[("mode", s("secondary")), ("tags", Value::Document(d(&[])))]), "find")),
        (
            14,
            "BSON field 'readPreference.tags' is the wrong type 'object', expected type 'array'"
                .into()
        )
    );
    assert_eq!(
        err(parse(&rp(&[("mode", s("nearest")), ("hedge", Value::Int32(1))]), "find")),
        (
            14,
            "BSON field 'readPreference.hedge' is the wrong type 'int', expected type 'object'"
                .into()
        )
    );
    assert_eq!(
        err(parse(
            &rp(&[("mode", s("secondary")), ("maxStalenessSeconds", Value::Int32(30))]),
            "find"
        )),
        (160, "maxStalenessSeconds value cannot be less than 90".into())
    );
    assert_eq!(
        err(parse(&rp(&[("mode", s("primary")), ("hedge", Value::Document(d(&[])))]), "find")),
        (72, "cannot enable hedging for $readPreference mode \"primaryOnly\"".into())
    );
    assert_eq!(
        err(parse(&rp(&[("mode", s("x"))]), "find")),
        (2, "Enumeration value 'x' for field 'readPreference.mode' is not a valid value.".into())
    );
}

#[test]
fn it_is_checked_in_the_order_of_the_fields() {
    let bad = Value::Document(d(&[("mode", s("x"))]));
    let unknown = (40415, "BSON field 'find.zz' is an unknown field.".to_owned());
    let enum_error = (
        2,
        "Enumeration value 'x' for field 'readPreference.mode' is not a valid value.".to_owned(),
    );
    let first = d(&[("find", s("c")), ("$readPreference", bad.clone()), ("zz", Value::Int32(1))]);
    assert_eq!(err(parse(&first, "find")), enum_error);
    let after = d(&[("find", s("c")), ("zz", Value::Int32(1)), ("$readPreference", bad.clone())]);
    assert_eq!(err(parse(&after, "find")), unknown);
    let fine = Value::Document(d(&[("mode", s("nearest"))]));
    let good_first = d(&[("find", s("c")), ("$readPreference", fine), ("zz", Value::Int32(1))]);
    assert_eq!(err(parse(&good_first, "find")), unknown);
    // A command parsed late reads it before its unknown fields.
    let late = d(&[
        ("listCollections", Value::Int32(1)),
        ("zz", Value::Int32(1)),
        ("$readPreference", bad.clone()),
    ]);
    assert_eq!(err(parse(&late, "listCollections")), enum_error);
    let rc = Value::Document(d(&[("level", s("zz"))]));
    let rc_first = d(&[("find", s("c")), ("readConcern", rc), ("$readPreference", bad)]);
    assert_eq!(
        err(parse(&rc_first, "find")).1,
        "Enumeration value 'zz' for field 'readConcern.level' is not a valid value."
    );
}

/// Lane R8: `linearizable` reads the primary only (the reference's documentation); a read
/// preference that sends it to a secondary answers `NotWritablePrimary` (10107), as the secondary
/// does. `primary` and `primaryPreferred` read the primary; the `sql` command reads the leaders.
#[test]
fn a_linearizable_read_with_a_preference_for_secondaries_is_refused_with_not_writable_primary() {
    use teseladb_wire::generic::{
        LINEARIZABLE_ON_NON_PRIMARY, linearizable_on_chosen_node, linearizable_on_secondary,
    };
    let generic = |name: &str, mode: &str| {
        let cmd = d(&[
            (name, s("c")),
            ("readConcern", Value::Document(d(&[("level", s("linearizable"))]))),
            ("$readPreference", Value::Document(d(&[("mode", s(mode))]))),
        ]);
        parse(&cmd, name).unwrap()
    };
    let with = |name: &str, mode: &str| {
        linearizable_on_secondary(name, &generic(name, mode)).map(|e| (e.code.code, e.errmsg))
    };
    let chosen = |name: &str, mode: &str| linearizable_on_chosen_node(name, &generic(name, mode));
    // `secondary` always picks a secondary: refused before the read.
    let refused = Some((10107, LINEARIZABLE_ON_NON_PRIMARY.to_owned()));
    assert_eq!(with("find", "secondary"), refused);
    assert_eq!(with("aggregate", "secondary"), refused);
    assert!(!chosen("find", "secondary"));
    // `secondaryPreferred` and `nearest`: refused by the backend only for a range whose picked node
    // does not lead it.
    for mode in ["secondaryPreferred", "nearest"] {
        assert_eq!(with("find", mode), None, "{mode}");
        assert!(chosen("find", mode), "{mode}");
    }
    for mode in ["secondary", "secondaryPreferred", "nearest"] {
        assert_eq!(with("sql", mode), None, "{mode}: the sql command reads the leaders");
        assert!(!chosen("sql", mode), "{mode}");
    }
    for mode in ["primary", "primaryPreferred"] {
        assert_eq!(with("find", mode), None, "{mode}");
        assert!(!chosen("find", mode), "{mode}");
    }
    // Another level on a secondary is not refused.
    let local = d(&[
        ("find", s("c")),
        ("readConcern", Value::Document(d(&[("level", s("local"))]))),
        ("$readPreference", Value::Document(d(&[("mode", s("secondary"))]))),
    ]);
    assert_eq!(linearizable_on_secondary("find", &parse(&local, "find").unwrap()), None);
}

/// MQLR row 11: the dispatcher's one call gives what the two checks give, for every mode and
/// command, and nothing for a command that does not read `linearizable`.
#[test]
fn the_linearizable_checks_of_a_command_are_both_checks_and_nothing_without_linearizable() {
    use teseladb_wire::generic::{
        linearizable_checks, linearizable_on_chosen_node, linearizable_on_secondary,
    };
    let modes = ["primary", "primaryPreferred", "secondary", "secondaryPreferred", "nearest"];
    for level in ["linearizable", "local", "majority"] {
        for name in ["find", "aggregate", "sql"] {
            for mode in modes {
                let cmd = d(&[
                    (name, s("c")),
                    ("readConcern", Value::Document(d(&[("level", s(level))]))),
                    ("$readPreference", Value::Document(d(&[("mode", s(mode))]))),
                ]);
                let g = parse(&cmd, name).unwrap();
                let (refused, chosen) = linearizable_checks(name, &g);
                let code = |e: Option<teseladb_wire::error::CommandError>| e.map(|e| e.code.code);
                assert_eq!(
                    code(refused),
                    code(linearizable_on_secondary(name, &g)),
                    "{level} {name} {mode}"
                );
                assert_eq!(chosen, linearizable_on_chosen_node(name, &g), "{level} {name} {mode}");
                if level != "linearizable" {
                    assert!(code(linearizable_checks(name, &g).0).is_none() && !chosen);
                }
            }
        }
    }
}
