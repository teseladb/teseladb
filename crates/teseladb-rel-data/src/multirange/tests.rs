use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::pg_type as t;

use crate::testing::eval::check_cases;
use crate::testing::{Test, describe};

#[test]
fn the_cases_of_the_battery_pass() {
    check_cases(&mut Test::new(), include_str!("cases/battery.txt"));
}

#[test]
fn the_answers_of_the_reference_are_given() {
    check_cases(&mut Test::new(), include_str!("cases/answers.txt"));
}

#[test]
fn the_binary_form_comes_back() {
    let mut test = Test::new();
    for text in ["{}", "{[1,5)}", "{(,3),[7,8),[10,)}"] {
        assert_eq!(test.through_binary(t::INT4MULTIRANGEOID, text), text);
    }
}

#[test]
fn a_broken_message_is_an_error() {
    let mut test = Test::new();
    let mut receive = |bytes: &[u8]| {
        let types = [t::INTERNALOID, t::OIDOID, t::INT4OID];
        let args =
            [Some(bytes.to_vec().into()), Some(t::INT4MULTIRANGEOID.into()), Some((-1).into())];
        describe(test.call(f::F_MULTIRANGE_RECV, &types, &args).unwrap_err())
    };
    assert_eq!(receive(&[0, 0, 0, 1]), "insufficient data left in message");
    assert!(receive(&[255; 4]).starts_with("invalid memory alloc request size"));
}

#[test]
fn range_agg_joins_ranges_and_multiranges() {
    let test = &mut Test::new();
    let mut over = |transition, oid, rows: &[&str]| {
        let rows: Vec<_> =
            rows.iter().map(|r| vec![if *r == "NULL" { None } else { test.val(oid, r) }]).collect();
        let (mut state, _) = test.aggregate(transition, &[t::INTERNALOID, oid], &rows).unwrap();
        let info = test.s().function(f::F_RANGE_AGG_FINALFN).unwrap();
        let info = teseladb_rel_core::FnInfo {
            strict: false,
            result_type: t::INT4MULTIRANGEOID,
            ..(*info).clone()
        };
        let value = test
            .kit
            .session
            .invoke(&mut teseladb_rel_core::FnCall {
                args: &[None, None],
                collation: teseladb_rel_core::Oid::INVALID,
                info: &info,
                state: &mut state,
            })
            .unwrap();
        test.show(t::INT4MULTIRANGEOID, &value)
    };
    let range = f::F_RANGE_AGG_TRANSFN;
    assert_eq!(over(range, t::INT4RANGEOID, &["[5,9)", "NULL", "[1,3)", "[2,4)"]), "{[1,4),[5,9)}");
    assert_eq!(over(range, t::INT4RANGEOID, &["NULL"]), "NULL");
    let multi = f::F_MULTIRANGE_AGG_TRANSFN;
    assert_eq!(over(multi, t::INT4MULTIRANGEOID, &["{[5,9)}", "{}", "{[1,5)}"]), "{[1,9)}");
    assert_eq!(over(multi, t::INT4MULTIRANGEOID, &["{}"]), "{}");
}
