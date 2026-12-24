//! The averages and the sums of `numeric` and of `bigint` at the ends of their types. What they have to answer comes from
//! the reference.

use std::rc::Rc;

use teseladb_rel_core::fmgr::{AggState, FnInfo, FnState};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlResult};
use teseladb_rel_testkit::Kit;
use teseladb_rel_types::numeric;

fn table() -> FnTable {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    table
}

type Value = Option<Datum>;

fn call(s: &mut Session, name: &str, args: &[Value], state: &mut FnState) -> SqlResult<Value> {
    let info = FnInfo {
        oid: Oid(1),
        name: Rc::from(name),
        source: Rc::from(name),
        language: Oid(12),
        strict: false,
        returns_set: false,
        arg_types: vec![],
        result_type: Oid::INVALID,
        variadic: false,
        function: table().get(name),
    };
    s.invoke(&mut FnCall { args, collation: Oid::INVALID, info: &info, state })
}

fn new_state() -> FnState {
    let agg = AggState { internal: None, input_types: vec![], direct_args: 0, window: false };
    FnState { agg: Some(agg), ..FnState::default() }
}

fn step(s: &mut Session, name: &str, values: &[Datum], state: &mut FnState) {
    for value in values {
        call(s, name, &[None, Some(value.clone())], state).unwrap();
    }
}

fn result(s: &mut Session, name: &str, state: &mut FnState) -> String {
    let value = call(s, name, &[None], state).unwrap().unwrap();
    let text = call(s, "numeric_out", &[Some(value)], &mut FnState::default());
    text.unwrap().unwrap().as_str().unwrap().to_owned()
}

fn numbers(texts: &[&str]) -> Vec<Datum> {
    texts.iter().map(|text| numeric::parse(text, -1).unwrap().into()).collect()
}

#[test]
fn an_average_of_values_that_are_not_finite_divides_nothing() {
    let mut kit = Kit::with_table(table());
    let s = &mut kit.session;
    for (values, average) in [
        (&["Infinity"][..], "Infinity"),
        (&["-Infinity"], "-Infinity"),
        (&["Infinity", "Infinity"], "Infinity"),
        (&["Infinity", "-Infinity"], "NaN"),
        (&["NaN"], "NaN"),
        (&["NaN", "Infinity"], "NaN"),
        (&["1", "Infinity"], "Infinity"),
        (&["1", "-Infinity", "2"], "-Infinity"),
        (&["1", "2"], "1.5000000000000000"),
    ] {
        let mut state = new_state();
        step(s, "numeric_avg_accum", &numbers(values), &mut state);
        assert_eq!(result(s, "numeric_avg", &mut state), average, "{values:?}");
    }
}

#[test]
fn a_frame_left_with_only_infinities_has_an_average() {
    let mut kit = Kit::with_table(table());
    let s = &mut kit.session;
    let mut state = new_state();
    step(s, "numeric_avg_accum", &numbers(&["2", "Infinity"]), &mut state);
    step(s, "numeric_accum_inv", &numbers(&["2"]), &mut state);
    assert_eq!(result(s, "numeric_avg", &mut state), "Infinity");
}

#[test]
fn a_bigint_average_does_not_add_the_squares() {
    let mut kit = Kit::with_table(table());
    let s = &mut kit.session;
    for (values, sum, average) in [
        ([i64::MAX, i64::MAX, i64::MAX - 1], "27670116110564327420", "9223372036854775807"),
        ([i64::MIN; 3], "-27670116110564327424", "-9223372036854775808"),
    ] {
        let values: Vec<Datum> = values.into_iter().map(Datum::from).collect();
        let mut state = new_state();
        step(s, "int8_avg_accum", &values, &mut state);
        assert_eq!(result(s, "numeric_poly_sum", &mut state), sum);
        assert_eq!(result(s, "numeric_poly_avg", &mut state), average);
        // Another part of the rows with the same values, added and taken out.
        let mut other = new_state();
        step(s, "int8_avg_accum", &values, &mut other);
        state.extra = other.agg.and_then(|agg| agg.internal);
        call(s, "int8_avg_combine", &[None, None], &mut state).unwrap();
        step(s, "int8_avg_accum_inv", &values, &mut state);
        assert_eq!(result(s, "numeric_poly_avg", &mut state), average);
    }
}

#[test]
fn an_integer_variance_adds_the_squares() {
    let mut kit = Kit::with_table(table());
    let s = &mut kit.session;
    let values = [i32::MAX, i32::MIN, i32::MAX].map(Datum::from);
    let mut state = new_state();
    step(s, "int4_accum", &values, &mut state);
    assert_eq!(result(s, "numeric_poly_var_pop", &mut state), "4099276458915470450");
    assert_eq!(result(s, "numeric_poly_stddev_samp", &mut state), "2479700524");
}
