//! The functions of the list against those of the types, value by value.

use teseladb_columns::array::ArrayRef;
use teseladb_rel_core::columns::{ColumnBuilder, value};
use teseladb_rel_core::ids::{pg_collation, pg_proc, pg_type as t};
use teseladb_rel_core::relation::Storage;
use teseladb_rel_core::session::oid_vector;
use teseladb_rel_core::{Datum, Oid};
use teseladb_rel_testkit::Kit;

use super::allowed::{ALLOWED, Allowed};
use super::kernel::{Values, run};
use super::tests::{builtin, kit, shown};

/// The values at the ends of a type and around zero.
fn ends(storage: Storage) -> Vec<Datum> {
    let floats = [
        0.0,
        -0.0,
        1.0,
        -1.5,
        f64::NAN,
        -f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::MIN_POSITIVE,
        f64::from(f32::MAX),
        f64::from(f32::MIN_POSITIVE),
        0.1,
        3.0,
    ];
    match storage {
        Storage::Bool => vec![true.into(), false.into()],
        Storage::Char => [0, 1, 127, 128, 255].map(Datum::Char).to_vec(),
        Storage::Int2 => [0, 1, -1, 2, 7, -7, i16::MAX, i16::MIN].map(Datum::Int2).to_vec(),
        Storage::Int4 => [0, 1, -1, 3, -7, 32767, 32768, -32768, -32769, i32::MAX, i32::MIN]
            .map(Datum::Int4)
            .to_vec(),
        Storage::Int8 => {
            let some = [0, 1, -1, 3, -7, 1 << 31, (1 << 31) - 1, -(1 << 31), -(1 << 31) - 1];
            let more = [32767, -32768, (1 << 53) + 1, (1 << 24) + 1, i64::MAX, i64::MIN];
            some.into_iter().chain(more).map(Datum::Int8).collect()
        }
        Storage::Oid => [0, 1, i32::MAX as u32 + 1, u32::MAX].map(|v| Datum::Oid(Oid(v))).to_vec(),
        Storage::Float4 => floats.map(|v| Datum::Float4(v as f32)).to_vec(),
        Storage::Float8 => {
            floats.into_iter().chain([f64::MAX, f64::MIN]).map(Datum::Float8).collect()
        }
        Storage::Name | Storage::Bytes => {
            ["", "a", "ab", "b", "B", "ñ", "a value longer than the ones in a view", "a\u{1}"]
                .map(Datum::text)
                .to_vec()
        }
    }
}

/// The values a type of sixteen bytes has instead.
fn identifiers() -> Vec<Datum> {
    [[0; 16], [1; 16], [128; 16], [255; 16]].map(Datum::bytes).to_vec()
}

fn column(storage: Storage, values: &[Option<Datum>], views: bool) -> ArrayRef {
    let mut builder = ColumnBuilder::new(storage, views);
    values.iter().for_each(|v| builder.push(v.as_ref()).unwrap());
    builder.finish()
}

fn compare_function(kit: &mut Kit, function: Oid, of: &Allowed, all: [&[Datum]; 2]) {
    let (mut firsts, mut seconds) = (Vec::new(), Vec::new());
    let some = |v: &Datum| Some(v.clone());
    for a in all[0].iter().map(some).chain([None]) {
        for b in all[1].iter().map(some).chain([None]) {
            firsts.push(a.clone());
            seconds.push(b);
        }
    }
    let collation = pg_collation::C_COLLATION_OID;
    let mut good = Vec::new();
    for (i, (a, b)) in firsts.iter().zip(&seconds).enumerate() {
        let sides = [a, b];
        let args: Vec<_> = of.args.iter().zip(sides).map(|(_, v)| v.clone()).collect();
        let expected = kit.session.call(function, collation, &args);
        for views in [false, true] {
            let one = |(storage, v): (&Storage, &Option<Datum>)| {
                let array = column(*storage, std::slice::from_ref(v), views);
                Values { array, one: false }
            };
            let args: Vec<_> = of.args.iter().zip(&args).map(one).collect();
            match (&expected, run(of, &args)) {
                (Ok(expected), Ok(result)) => assert_eq!(
                    shown(expected.as_ref()),
                    shown(value(&result.array, 0).unwrap().as_ref()),
                    "{} {a:?} {b:?}",
                    of.name
                ),
                (Err(_), Err(_)) => assert!(of.fails(), "{} {a:?} {b:?}", of.name),
                (Ok(_), Err(e)) => panic!("{} {a:?} {b:?}: {e}", of.name),
                (Err(e), Ok(result)) => {
                    panic!("{} {a:?} {b:?}: {result:?} for {}", of.name, e.message)
                }
            }
        }
        if let Ok(expected) = expected {
            good.push((i, expected));
        }
    }
    // Whole columns, and one side the same for all the rows.
    let arguments = |rows: &[usize]| -> Vec<Values> {
        let pick = |all: &[Option<Datum>]| rows.iter().map(|i| all[*i].clone()).collect::<Vec<_>>();
        let sides = [pick(&firsts), pick(&seconds)];
        let each = of.args.iter().zip(&sides);
        each.map(|(storage, v)| Values::column(column(*storage, v, false))).collect()
    };
    let check = |rows: &[usize], args: &[Values]| {
        let Ok(result) = run(of, args) else { return assert!(of.fails(), "{}", of.name) };
        for (at, i) in rows.iter().enumerate() {
            let expected = good.iter().find(|(of, _)| of == i).and_then(|(_, v)| v.as_ref());
            let got = value(&result.array, at).unwrap();
            assert_eq!(shown(expected), shown(got.as_ref()), "{} row {i}", of.name);
        }
    };
    let whole: Vec<usize> = good.iter().map(|(i, _)| *i).collect();
    check(&whole, &arguments(&whole));
    if let [_, second] = of.args {
        let width = all[1].len() + 1;
        for b in 0..width {
            let rows: Vec<usize> = whole.iter().copied().filter(|i| i % width == b).collect();
            if rows.is_empty() {
                continue;
            }
            let mut args = arguments(&rows);
            let array = column(*second, &seconds[b..=b], false);
            args[1] = Values { array, one: true };
            check(&rows, &args);
        }
    }
}

#[test]
fn every_function_of_the_list_gives_what_the_one_of_the_types_gives() {
    let kit = &mut kit();
    for of in ALLOWED.iter().copied().flatten() {
        let mut found = 0;
        for (function, row) in builtin(kit, of.name) {
            let types = oid_vector(row.need(pg_proc::PROARGTYPES).unwrap().as_bytes().unwrap());
            let types = types.unwrap();
            let mut storages = Vec::new();
            for oid in &types {
                storages.push(kit.session.type_info(*oid).unwrap().layout.storage);
            }
            if storages != of.args {
                continue;
            }
            found += 1;
            let result = row.oid(pg_proc::PRORETTYPE).unwrap();
            assert_eq!(kit.session.type_info(result).unwrap().layout.storage, of.result);
            let values = |i: usize| match types.get(i) {
                None => vec![],
                Some(&t::UUIDOID) => identifiers(),
                Some(_) => ends(of.args[i]),
            };
            compare_function(kit, function, of, [&values(0), &values(1)]);
        }
        assert!(found > 0, "{} is not in the catalog", of.name);
    }
}
