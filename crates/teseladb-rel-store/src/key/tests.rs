use teseladb_rel_core::ids::{pg_am, pg_type as t};
use teseladb_rel_testkit::{Kit, compare};

use super::*;

fn column(kit: &mut Kit, oid: Oid, option: i16) -> KeyColumn {
    KeyColumn::resolve(&mut kit.session, oid, Oid::INVALID, Oid::INVALID, option).unwrap()
}

fn key(kit: &mut Kit, column: &KeyColumn, value: Option<&Datum>) -> Vec<u8> {
    let mut out = Vec::new();
    column.encode(&mut kit.session, value, &mut out).unwrap();
    out
}

/// What a key gives back is equal to its value: it has the same key. Only of the values made of others is there nothing.
fn told(kit: &mut Kit, column: &KeyColumn, values: &[Datum]) {
    for value in values {
        let written = key(kit, column, Some(value));
        let bytes = [&written[..], &[7, 7]].concat();
        let mut rest = bytes.as_slice();
        match column.equal(&mut rest) {
            Ok(found) => {
                assert_eq!(key(kit, column, found.as_ref()), written, "{value:?}");
                assert_eq!(rest, [7, 7]);
            }
            Err(_) => assert!(matches!(column.codec, Codec::Array(..) | Codec::Range(..))),
        }
    }
}

/// The values, in order, have keys in order, also turned, and come back when the column says so.
fn sorted(kit: &mut Kit, oid: Oid, values: &[Datum]) {
    for option in 0..4 {
        let column = column(kit, oid, option);
        assert!(column.ordered(), "{oid}");
        let mut keys: Vec<Vec<u8>> = values.iter().map(|v| key(kit, &column, Some(v))).collect();
        if option & 1 != 0 {
            keys.reverse();
        }
        for (i, pair) in keys.windows(2).enumerate() {
            assert!(pair[0] < pair[1], "type {oid}, option {option}, value {i}: {values:?}");
        }
        let null = key(kit, &column, None);
        assert_eq!(null < keys[0], option & 2 != 0);
        assert_eq!(column.equal(&mut null.as_slice()).unwrap(), None);
        told(kit, &column, values);
        if !column.reversible() {
            continue;
        }
        for value in values {
            let mut bytes = key(kit, &column, Some(value));
            bytes.extend([7, 7]);
            let mut rest = bytes.as_slice();
            assert_eq!(column.decode(&mut rest).unwrap().as_ref(), Some(value));
            assert_eq!(rest, [7, 7]);
        }
    }
}

fn numeric(header: u16, weight: Option<i16>, digits: &[u16]) -> Datum {
    let mut out = header.to_le_bytes().to_vec();
    out.extend(weight.iter().flat_map(|w| w.to_le_bytes()));
    out.extend(digits.iter().flat_map(|d| d.to_le_bytes()));
    Datum::from(out)
}

fn packed(parts: &[&[u8]]) -> Datum {
    Datum::from(parts.concat())
}

#[test]
fn the_numbers_sort() {
    let mut kit = Kit::new(&[]);
    sorted(&mut kit, t::INT2OID, &[(-300i16).into(), 0i16.into(), 300i16.into()]);
    sorted(&mut kit, t::INT4OID, &[i32::MIN.into(), (-1).into(), 0.into(), i32::MAX.into()]);
    sorted(&mut kit, t::INT8OID, &[i64::MIN.into(), 5i64.into(), i64::MAX.into()]);
    sorted(&mut kit, t::OIDOID, &[Oid(0).into(), Oid(9).into(), Oid(u32::MAX).into()]);
    sorted(&mut kit, t::BOOLOID, &[false.into(), true.into()]);
    sorted(&mut kit, t::CHAROID, &[1u8.into(), 200u8.into()]);
    // Without a sign: -1 is the last one.
    sorted(&mut kit, t::PG_LSNOID, &[0i64.into(), i64::MAX.into(), (-1i64).into()]);
    sorted(&mut kit, t::FLOAT4OID, &[(-1f32).into(), 0f32.into(), 2f32.into(), f32::NAN.into()]);
    let numerics = [
        numeric(0xF000, None, &[]),
        // -20000, -1.5, -1, 0, 0.0001, 1, 1.5, 10000, 20000 and a long one.
        numeric(0xA001, None, &[2]),
        numeric(0xA080, None, &[1, 5000]),
        numeric(0xA000, None, &[1]),
        numeric(0x8000, None, &[]),
        numeric(0x8000 | 4 << 7 | 0x7F, None, &[1]),
        numeric(0x8000, None, &[1]),
        numeric(0x8080, None, &[1, 5000]),
        numeric(0x8001, None, &[1]),
        numeric(0x8001, None, &[2]),
        numeric(0x0000, Some(200), &[1]),
        numeric(0xD000, None, &[]),
        numeric(0xC000, None, &[]),
    ];
    sorted(&mut kit, t::NUMERICOID, &numerics);
    let column = column(&mut kit, t::NUMERICOID, 0);
    let (one, scaled) = (numeric(0x8000, None, &[1]), numeric(0x8100, None, &[1]));
    assert_eq!(key(&mut kit, &column, Some(&one)), key(&mut kit, &column, Some(&scaled)));
    let written = key(&mut kit, &column, Some(&scaled));
    assert_eq!(column.equal(&mut written.as_slice()).unwrap(), Some(one));
    assert!(column.equal(&mut &written[..3]).is_err(), "cut short");
}

#[test]
fn the_texts_and_the_bytes_sort() {
    let mut kit = Kit::new(&[]);
    let texts = ["", "a", "a b", "ab", "b", "ñ"].map(Datum::from);
    sorted(&mut kit, t::TEXTOID, &texts);
    sorted(&mut kit, t::VARCHAROID, &texts);
    sorted(&mut kit, t::NAMEOID, &texts);
    sorted(&mut kit, t::BYTEAOID, &[&b""[..], b"\0", b"\0\x01", b"a\0"].map(Datum::bytes));
    let column = column(&mut kit, t::BPCHAROID, 0);
    let keys = ["ab", "ab  "].map(|v| key(&mut kit, &column, Some(&v.into())));
    assert_eq!(keys[0], keys[1]);
    assert_eq!(column.equal(&mut keys[1].as_slice()).unwrap(), Some("ab".into()));
    sorted(&mut kit, t::UUIDOID, &[Datum::bytes([0; 16]), Datum::bytes([9; 16])]);
    let short = Datum::bytes([1; 3]);
    let uuid = super::Codec::Raw(16);
    assert!(uuid.encode(&mut kit.session, &short, &mut Vec::new()).is_err());
}

#[test]
fn a_collation_asks_for_its_keys() {
    let mut kit = Kit::new(&[]);
    let resolve = |kit: &mut Kit| {
        KeyColumn::resolve(&mut kit.session, t::TEXTOID, Oid::INVALID, Oid(100), 0).unwrap()
    };
    let column = resolve(&mut kit);
    let mut out = Vec::new();
    assert!(column.encode(&mut kit.session, Some(&"a".into()), &mut out).is_err());
    *kit.session.slot::<SortKeys>() =
        SortKeys(|_, _, text| Ok(SortKey::Key(text.to_lowercase().into_bytes())));
    let texts = ["A", "a", "B", "b"].map(Datum::from);
    let keys = texts.each_ref().map(|v| key(&mut kit, &column, Some(v)));
    assert!(keys.is_sorted() && keys[0] != keys[1]);
    assert_eq!(column.decode(&mut keys[2].as_slice()).unwrap(), Some("B".into()));
    // Without the tie break, both are the same value.
    let loose = Codec::Text { collation: Oid(100), trim: false, deterministic: false };
    let keys = texts.each_ref().map(|v| {
        let mut out = Vec::new();
        loose.encode(&mut kit.session, v, &mut out).unwrap();
        out
    });
    assert!(keys[0] == keys[1] && keys[1] < keys[2] && !loose.reversible());
}

#[test]
fn the_times_the_addresses_and_the_bits_sort() {
    let mut kit = Kit::new(&[]);
    let interval = |time: i64, day: i32, month: i32| {
        packed(&[&time.to_le_bytes(), &day.to_le_bytes(), &month.to_le_bytes()])
    };
    let day = 86_400_000_000;
    let intervals = [interval(0, 0, -1), interval(-1, 0, 0), interval(0, 29, 0), interval(1, 0, 1)];
    sorted(&mut kit, t::INTERVALOID, &intervals);
    let column = column(&mut kit, t::INTERVALOID, 0);
    let month = key(&mut kit, &column, Some(&interval(0, 0, 1)));
    assert_eq!(month, key(&mut kit, &column, Some(&interval(day, 29, 0))));
    let long = interval(5, i32::MAX, i32::MAX);
    told(&mut kit, &column, &[long, interval(-5, i32::MIN, i32::MIN)]);
    told(&mut kit, &column, &[interval(i64::MIN, i32::MIN, i32::MIN), interval(i64::MAX, 7, 0)]);

    let timetz = |time: i64, zone: i32| packed(&[&time.to_le_bytes(), &zone.to_le_bytes()]);
    let hour = 3_600_000_000;
    let times = [timetz(0, 0), timetz(2 * hour, -3600), timetz(hour, 0), timetz(0, 3600)];
    sorted(&mut kit, t::TIMETZOID, &times);

    let address = |family: u8, bits: u8, bytes: &[u8]| packed(&[&[family, bits], bytes]);
    let addresses = [
        address(2, 8, &[10, 0, 0, 0]),
        address(2, 8, &[10, 5, 0, 0]),
        address(2, 16, &[10, 0, 0, 0]),
        address(2, 16, &[10, 1, 0, 0]),
        address(2, 32, &[10, 1, 0, 0]),
        address(2, 0, &[255; 4]),
        address(3, 0, &[0; 16]),
    ];
    // An address with no mask is before every other of its family.
    let order = [5, 0, 1, 2, 3, 4, 6].map(|i: usize| addresses[i].clone());
    sorted(&mut kit, t::INETOID, &order);

    let bits = |n: i32, bytes: &[u8]| packed(&[&n.to_le_bytes(), bytes]);
    sorted(&mut kit, t::VARBITOID, &[bits(0, &[]), bits(1, &[0]), bits(2, &[0]), bits(1, &[128])]);
    let tids = [(0, 1), (0, 300), (1 << 16, 1), (1 << 16 | 5, 1)].map(scalar::tid_datum);
    sorted(&mut kit, t::TIDOID, &tids);
}

#[test]
fn the_arrays_the_rows_and_the_ranges_sort() {
    let mut kit = Kit::new(&[]);
    let layout = ElementLayout::builtin(t::INT4OID).unwrap();
    let array = |values: &[Option<i32>]| {
        let values = values.iter().map(|v| v.map(Datum::from)).collect();
        Array::vector(t::INT4OID, values).to_datum(layout).unwrap()
    };
    let arrays = [
        array(&[]),
        array(&[Some(1)]),
        array(&[Some(1), Some(-5)]),
        array(&[Some(1), None]),
        array(&[Some(2)]),
        array(&[None]),
    ];
    sorted(&mut kit, t::INT4ARRAYOID, &arrays);

    let range = |lower: Option<(i32, bool)>, upper: Option<(i32, bool)>| {
        let mut out = t::INT4RANGEOID.0.to_le_bytes().to_vec();
        let mut flags = 0;
        for (bound, inclusive, infinite) in [(lower, 2u8, 8u8), (upper, 4, 16)] {
            match bound {
                Some((n, takes)) => {
                    out.extend(n.to_le_bytes());
                    flags |= if takes { inclusive } else { 0 };
                }
                None => flags |= infinite,
            }
        }
        out.push(flags);
        Datum::from(out)
    };
    let empty = packed(&[&t::INT4RANGEOID.0.to_le_bytes(), &[1]]);
    let ranges = [
        empty,
        range(None, Some((1, false))),
        range(None, None),
        range(Some((1, true)), Some((5, false))),
        range(Some((1, true)), Some((5, true))),
        range(Some((1, true)), None),
        range(Some((1, false)), Some((5, false))),
        range(Some((2, true)), Some((3, false))),
    ];
    sorted(&mut kit, t::INT4RANGEOID, &ranges);
}

#[test]
fn an_unknown_comparison_keeps_the_bytes_without_order() {
    let mut kit = Kit::new(&[]);
    let json = column(&mut kit, t::JSONBOID, 0);
    assert!(!json.ordered() && !json.reversible());
    let value = Datum::bytes(b"x");
    assert_eq!(key(&mut kit, &json, Some(&value)), [VALUE, b'x', 0, 1]);
    let s = &mut kit.session;
    assert_eq!(default_class(s, pg_am::GIN_AM_OID, t::INT4OID).unwrap(), None);
    assert!(default_compare(s, t::XIDOID).unwrap().is_none());
    // Those that are read as another type have its order.
    let same = [
        (t::REGPROCOID, t::OIDOID),
        (t::REGCLASSOID, t::OIDOID),
        (t::INT2VECTOROID, t::INT2ARRAYOID),
        (t::PG_NODE_TREEOID, t::TEXTOID),
        (t::VARCHAROID, t::TEXTOID),
    ];
    for (from, to) in same {
        let [from, to] = [from, to].map(|oid| compare_function(s, oid).unwrap());
        assert_eq!(from, to);
    }
    assert!(compare_function(s, t::POINTOID).is_err());
}

#[test]
fn types_of_a_family_share_their_keys() {
    let mut kit = Kit::new(&[]);
    let column = column(&mut kit, t::INT4OID, 0);
    assert!(column.takes(t::INT8OID) && column.takes(Oid::INVALID));
    assert!(!column.takes(t::TIMESTAMPOID) && !column.takes(t::NUMERICOID));
    let values = [Datum::from(7), 7i64.into(), 7i16.into()];
    let keys = values.each_ref().map(|v| key(&mut kit, &column, Some(v)));
    assert!(keys.iter().all(|k| *k == keys[0]));
    assert!(compare(&1.into(), &2.into()).is_lt());
}
