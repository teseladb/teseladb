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
    for text in ["empty", "[1,5)", "(,3)", "[7,)", "(,)"] {
        assert_eq!(test.through_binary(t::INT4RANGEOID, text), text);
    }
}

#[test]
fn a_broken_message_is_an_error() {
    let mut test = Test::new();
    let mut receive = |bytes: &[u8]| {
        let types = [t::INTERNALOID, t::OIDOID, t::INT4OID];
        let args = [Some(bytes.to_vec().into()), Some(t::INT4RANGEOID.into()), Some((-1).into())];
        test.call(f::F_RANGE_RECV, &types, &args).map_err(describe).map(|_| ()).unwrap_err()
    };
    assert_eq!(receive(&[]), "insufficient data left in message");
    assert_eq!(receive(&[2, 0, 0, 0, 9]), "insufficient data left in message");
    assert_eq!(receive(&[1, 0]), "incorrect binary data format");
    let both = [2, 0, 0, 0, 4, 0, 0, 0, 5, 0, 0, 0, 4, 0, 0, 0, 1];
    assert_eq!(receive(&both), "range lower bound must be less than or equal to range upper bound");
}

#[test]
fn the_ranges_that_all_rows_share() {
    let test = &mut Test::new();
    let range = t::INT4RANGEOID;
    let rows: Vec<_> = ["[1,8)", "[3,9)"].map(|r| test.val(range, r)).into();
    let mut state = teseladb_rel_core::FnState {
        agg: Some(crate::testing::agg_state(&[range])),
        ..Default::default()
    };
    let info = test.s().function(f::F_RANGE_INTERSECT_AGG_TRANSFN).unwrap();
    let info = teseladb_rel_core::FnInfo { arg_types: vec![range; 2], ..(*info).clone() };
    let value = test
        .kit
        .session
        .invoke(&mut teseladb_rel_core::FnCall {
            args: &rows,
            collation: teseladb_rel_core::Oid::INVALID,
            info: &info,
            state: &mut state,
        })
        .unwrap();
    assert_eq!(test.show(range, &value), "[3,8)");
}
