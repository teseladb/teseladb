use crate::testing::Test;
use crate::testing::eval::check_cases;

#[test]
fn the_cases_of_the_battery_pass() {
    check_cases(&mut Test::new(), include_str!("cases/arrays.txt"));
}

#[test]
fn the_types_that_stand_for_any_are_written_as_the_value_is() {
    check_cases(&mut Test::new(), include_str!("cases/pseudo.txt"));
    let table = crate::testing::table();
    assert!(table.get("anyenum_out").is_some());
}

use teseladb_rel_core::fmgr::FnState;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::subscript::{Subscript, SubscriptCall};
use teseladb_rel_core::{Datum, FnCall, FnInfo, Oid, functions as f};

use crate::testing::{Value, describe};

#[test]
fn the_binary_form_comes_back() {
    let mut test = Test::new();
    for text in ["{}", "{1,NULL,3}", "[-5:-3]={9,8,7}", "{{1,2},{3,4}}"] {
        assert_eq!(test.through_binary(t::INT4ARRAYOID, text), text);
    }
    assert_eq!(test.through_binary(t::TEXTARRAYOID, "{a,\"b c\",\"\"}"), "{a,\"b c\",\"\"}");
}

#[test]
fn a_broken_message_is_an_error() {
    let mut test = Test::new();
    let mut receive = |numbers: &[i32]| {
        let bytes: Vec<u8> = numbers.iter().flat_map(|n| n.to_be_bytes()).collect();
        let types = [t::INTERNALOID, t::OIDOID, t::INT4OID];
        let args = [Some(bytes.into()), Some(t::INT4OID.into()), Some((-1).into())];
        describe(test.call(f::F_ARRAY_RECV, &types, &args).unwrap_err())
    };
    assert_eq!(receive(&[-1]), "invalid number of dimensions: -1");
    assert_eq!(receive(&[7]), "number of array dimensions (7) exceeds the maximum allowed (6)");
    assert_eq!(receive(&[1, 2]), "invalid array flags");
    assert_eq!(
        receive(&[1, 0, 25]),
        "binary data has array element type 25 (text) instead of expected 23 (integer)"
    );
    assert_eq!(receive(&[1, 0, 23, 1, i32::MAX]), "array lower bound is too large: 2147483647");
    assert_eq!(receive(&[1, 0, 23, 2, 1, 4, 5]), "insufficient data left in message");
    assert_eq!(receive(&[0, 0]), "insufficient data left in message");
}

fn subscript(
    test: &mut Test,
    type_oid: Oid,
    container: &Value,
    subscripts: &[[Option<i32>; 2]],
    new: Option<&Value>,
) -> String {
    let info = test.s().type_info(type_oid).unwrap();
    let slice = subscripts.iter().any(|b| b[0].is_some());
    // Here 0 as a bound is a null.
    let bound = |b: Option<i32>| b.map(|n| (n != 0).then(|| n.into()));
    let request = SubscriptCall {
        assign: new.is_some(),
        slice,
        subscripts: subscripts
            .iter()
            .map(|[lower, upper]| Subscript { lower: bound(*lower), upper: bound(*upper) })
            .collect(),
        container: type_oid,
        element: info.element,
        types: vec![t::INT4OID; subscripts.len()],
    };
    let assigned = new.is_some();
    let handler = test.s().function(f::F_ARRAY_SUBSCRIPT_HANDLER).unwrap();
    let handler = FnInfo { strict: false, ..(*handler).clone() };
    let context: std::rc::Rc<dyn std::any::Any> = std::rc::Rc::new(request);
    let value = test.kit.session.invoke(&mut FnCall {
        args: &[container.clone(), new.cloned().flatten()],
        collation: Oid::INVALID,
        info: &handler,
        state: &mut FnState { context: Some(context), ..FnState::default() },
    });
    match value {
        Ok(value) => test.show(if assigned || slice { type_oid } else { info.element }, &value),
        Err(e) => describe(e),
    }
}

#[test]
fn an_assignment_grows_an_array_of_one_dimension() {
    let test = &mut Test::new();
    let int = t::INT4ARRAYOID;
    let array = test.val(int, "{1,2,3}");
    let nine: Value = Some(9.into());
    let at = |i| [[None, Some(i)]];
    assert_eq!(subscript(test, int, &array, &at(2), Some(&nine)), "{1,9,3}");
    assert_eq!(subscript(test, int, &array, &at(6), Some(&nine)), "{1,2,3,NULL,NULL,9}");
    assert_eq!(subscript(test, int, &array, &at(-1), Some(&nine)), "[-1:3]={9,NULL,1,2,3}");
    assert_eq!(subscript(test, int, &array, &at(3), Some(&None)), "{1,2,NULL}");
    assert_eq!(subscript(test, int, &None, &at(2), Some(&nine)), "[2:2]={9}");
    assert_eq!(
        subscript(test, int, &array, &at(i32::MIN), Some(&nine)),
        "array size exceeds the maximum allowed (134217727)"
    );
    assert_eq!(
        subscript(test, int, &array, &at(0), Some(&nine)),
        "array subscript in assignment must not be null"
    );
    let two = [[None, Some(1)], [None, Some(1)]];
    assert_eq!(subscript(test, int, &array, &two, Some(&nine)), "wrong number of array subscripts");
    let square = test.val(int, "{{1,2},{3,4}}");
    let out = [[None, Some(1)], [None, Some(3)]];
    assert_eq!(subscript(test, int, &square, &two, Some(&nine)), "{{9,2},{3,4}}");
    assert_eq!(subscript(test, int, &square, &out, Some(&nine)), "array subscript out of range");
}

#[test]
fn a_slice_takes_the_elements_of_another_array() {
    let test = &mut Test::new();
    let int = t::INT4ARRAYOID;
    let (array, new) = (test.val(int, "{1,2,3}"), test.val(int, "{7,8,9}"));
    let slice = |a, b| [[Some(a), Some(b)]];
    assert_eq!(subscript(test, int, &array, &slice(2, 3), Some(&new)), "{1,7,8}");
    assert_eq!(subscript(test, int, &array, &slice(5, 6), Some(&new)), "{1,2,3,NULL,7,8}");
    assert_eq!(subscript(test, int, &array, &slice(1, 9), Some(&new)), "source array too small");
    assert_eq!(
        subscript(test, int, &array, &slice(3, 2), Some(&new)),
        "upper bound cannot be less than lower bound"
    );
    assert_eq!(subscript(test, int, &None, &slice(2, 3), Some(&new)), "[2:3]={7,8}");
    assert!(
        subscript(test, int, &None, &[[Some(2), None]], Some(&new)).starts_with(
            "array slice subscript must provide both boundaries DETAIL: When assigning"
        )
    );
    let square = test.val(int, "{{1,2},{3,4}}");
    let column = [[Some(1), Some(2)], [Some(2), Some(2)]];
    assert_eq!(subscript(test, int, &square, &column, Some(&new)), "{{1,7},{3,8}}");
    assert_eq!(subscript(test, int, &square, &column, None), "{{2},{4}}");
    assert_eq!(subscript(test, int, &square, &slice(2, 5), None), "{{3,4}}");
}

#[test]
fn the_letters_of_a_name_are_read_and_changed() {
    let test = &mut Test::new();
    let name = Some(Datum::text("abc"));
    let run = |test: &mut Test, at: i32, new: Option<Value>| {
        let request = SubscriptCall {
            assign: new.is_some(),
            slice: false,
            subscripts: vec![Subscript { lower: None, upper: Some(Some(at.into())) }],
            container: t::NAMEOID,
            element: t::CHAROID,
            types: vec![t::INT4OID],
        };
        let context: std::rc::Rc<dyn std::any::Any> = std::rc::Rc::new(request);
        let handler = test.s().function(f::F_RAW_ARRAY_SUBSCRIPT_HANDLER).unwrap();
        let handler = FnInfo { strict: false, ..(*handler).clone() };
        test.kit.session.invoke(&mut FnCall {
            args: &[name.clone(), new.flatten()],
            collation: Oid::INVALID,
            info: &handler,
            state: &mut FnState { context: Some(context), ..FnState::default() },
        })
    };
    assert_eq!(run(test, 1, None), Ok(Some(b'b'.into())));
    assert_eq!(run(test, 64, None), Ok(None));
    assert_eq!(run(test, 1, Some(Some(b'x'.into()))), Ok(Some("axc".into())));
    assert_eq!(run(test, 1, Some(None)), Ok(Some("abc".into())));
    let far = run(test, 63, Some(Some(b'x'.into()))).unwrap_err();
    assert_eq!(far.message, "array subscript out of range");
}

#[test]
fn array_agg_joins_its_partial_states() {
    let test = &mut Test::new();
    let types = [t::INTERNALOID, t::INT4OID];
    let rows = [vec![Some(1.into())], vec![None], vec![Some(3.into())]];
    let (mut a, _) = test.aggregate(f::F_ARRAY_AGG_TRANSFN, &types, &rows[..2]).unwrap();
    let (mut b, _) = test.aggregate(f::F_ARRAY_AGG_TRANSFN, &types, &rows[2..]).unwrap();
    let sent = test.over_state(f::F_ARRAY_AGG_SERIALIZE, &mut b, &[None]).unwrap();
    b.agg.as_mut().unwrap().internal = None;
    test.over_state(f::F_ARRAY_AGG_DESERIALIZE, &mut b, &[sent, None]).unwrap();
    a.extra = b.agg.unwrap().internal;
    test.over_state(f::F_ARRAY_AGG_COMBINE, &mut a, &[None, None]).unwrap();
    let all = test.over_state(f::F_ARRAY_AGG_FINALFN, &mut a, &[None, None]).unwrap();
    assert_eq!(test.show(t::INT4ARRAYOID, &all), "{1,NULL,3}");
}

#[test]
fn array_agg_of_arrays_adds_a_dimension() {
    let test = &mut Test::new();
    let types = [t::INTERNALOID, t::INT4ARRAYOID];
    let mut over = |arrays: &[&str]| {
        let rows: Vec<Vec<Value>> = arrays
            .iter()
            .map(|a| vec![if *a == "NULL" { None } else { test.val(t::INT4ARRAYOID, a) }])
            .collect();
        match test.aggregate(f::F_ARRAY_AGG_ARRAY_TRANSFN, &types, &rows) {
            Ok((mut state, _)) => {
                let value = test
                    .over_state(f::F_ARRAY_AGG_ARRAY_FINALFN, &mut state, &[None, None])
                    .unwrap();
                test.show(t::INT4ARRAYOID, &value)
            }
            Err(e) => describe(e),
        }
    };
    assert_eq!(over(&["{1,2}", "{3,4}"]), "{{1,2},{3,4}}");
    assert_eq!(over(&["{}"]), "cannot accumulate empty arrays");
    assert_eq!(over(&["NULL"]), "cannot accumulate null arrays");
    assert_eq!(over(&["{1,2}", "{3}"]), "cannot accumulate arrays of different dimensionality");
}

#[test]
fn equal_arrays_have_one_hash() {
    let test = &mut Test::new();
    let int = t::INT4ARRAYOID;
    let mut hash = |text| test.f(f::F_HASH_ARRAY, &[(int, text)], t::INT4OID);
    assert_eq!(hash("{}"), "1");
    assert_eq!(hash("{NULL}"), "31");
    assert_eq!(hash("{1,2}"), hash("[2:3]={1,2}"));
    assert_ne!(hash("{1,2}"), hash("{2,1}"));
    let mut seeded =
        |seed| test.f(f::F_HASH_ARRAY_EXTENDED, &[(int, "{1}"), (t::INT8OID, seed)], t::INT8OID);
    assert_ne!(seeded("1"), seeded("2"));
}

#[test]
fn shuffling_keeps_the_elements() {
    let test = &mut Test::new();
    let int = t::INT4ARRAYOID;
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..40 {
        let out = test.f(f::F_ARRAY_SHUFFLE, &[(int, "[4:6]={1,2,3}")], int);
        let inner = out.strip_prefix("[4:6]={").unwrap().trim_end_matches('}').to_owned();
        let mut numbers: Vec<&str> = inner.split(',').collect();
        numbers.sort_unstable();
        assert_eq!(numbers, ["1", "2", "3"]);
        seen.insert(out);
    }
    assert_eq!(seen.len(), 6);
    let sample = test.f(f::F_ARRAY_SAMPLE, &[(int, "[4:6]={1,1,1}"), (t::INT4OID, "2")], int);
    assert_eq!(sample, "{1,1}");
}
