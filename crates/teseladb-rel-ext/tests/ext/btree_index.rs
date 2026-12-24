//! `btree_gin` and `btree_gist` against what the operators of the reference answer (`vectors/btree_index.sql`): the scan of an
//! index gives the rows that meet each one, and none is left out of a page.

use std::cmp::Ordering;

use teseladb_rel_core::ids::pg_collation::C_COLLATION_OID;
use teseladb_rel_core::ids::{pg_enum, pg_type};
use teseladb_rel_core::index_support::{
    GinConsistent, GinPartial, GinQuery, GinValue, GistEntry, PLACEHOLDER,
};
use teseladb_rel_core::{
    Datum, Extension, FnCall, FnInfo, FnState, HashMap, Oid, Row, functions, states,
};
use teseladb_rel_ext::{btree_gin, btree_gist};

use crate::common::Library;
use crate::gist::{Class, distance, gives, penalty, same, split, stored, union};

const VECTORS: &str = include_str!("vectors/btree_index.tsv");
/// The strategy of the operators that give an order.
const DISTANCE: &str = "15";

/// A type: its identifier, how the functions of `btree_gin` call it, the function that sorts its keys there, and how the
/// functions of `btree_gist` that compress its keys and that ask them start.
struct Type {
    oid: Oid,
    gin: &'static str,
    order: &'static str,
    gist: [&'static str; 2],
}

fn type_of(name: &str) -> Type {
    let (oid, gin, order, gist) = match name {
        "smallint" => (pg_type::INT2OID, "int2", "btint2cmp", ["gbt_int2"; 2]),
        "integer" => (pg_type::INT4OID, "int4", "btint4cmp", ["gbt_int4"; 2]),
        "bigint" => (pg_type::INT8OID, "int8", "btint8cmp", ["gbt_int8"; 2]),
        "real" => (pg_type::FLOAT4OID, "float4", "btfloat4cmp", ["gbt_float4"; 2]),
        "double precision" => (pg_type::FLOAT8OID, "float8", "btfloat8cmp", ["gbt_float8"; 2]),
        "money" => (pg_type::MONEYOID, "money", "cash_cmp", ["gbt_cash"; 2]),
        "oid" => (pg_type::OIDOID, "oid", "btoidcmp", ["gbt_oid"; 2]),
        "boolean" => (pg_type::BOOLOID, "bool", "btboolcmp", ["gbt_bool"; 2]),
        "timestamp without time zone" => {
            (pg_type::TIMESTAMPOID, "timestamp", "timestamp_cmp", ["gbt_ts"; 2])
        }
        "timestamp with time zone" => {
            (pg_type::TIMESTAMPTZOID, "timestamptz", "timestamp_cmp", ["gbt_tstz", "gbt_ts"])
        }
        "date" => (pg_type::DATEOID, "date", "date_cmp", ["gbt_date"; 2]),
        "time without time zone" => (pg_type::TIMEOID, "time", "time_cmp", ["gbt_time"; 2]),
        "time with time zone" => {
            (pg_type::TIMETZOID, "timetz", "timetz_cmp", ["gbt_timetz", "gbt_time"])
        }
        "interval" => (pg_type::INTERVALOID, "interval", "interval_cmp", ["gbt_intv"; 2]),
        "macaddr" => (pg_type::MACADDROID, "macaddr", "macaddr_cmp", ["gbt_macad"; 2]),
        "macaddr8" => (pg_type::MACADDR8OID, "macaddr8", "macaddr8_cmp", ["gbt_macad8"; 2]),
        "inet" => (pg_type::INETOID, "inet", "network_cmp", ["gbt_inet"; 2]),
        "cidr" => (pg_type::CIDROID, "cidr", "network_cmp", ["gbt_inet"; 2]),
        "text" => (pg_type::TEXTOID, "text", "bttextcmp", ["gbt_text"; 2]),
        "character" => (pg_type::BPCHAROID, "bpchar", "bpcharcmp", ["gbt_bpchar", "gbt_text"]),
        "name" => (pg_type::NAMEOID, "name", "btnamecmp", [""; 2]),
        "char" => (pg_type::CHAROID, "char", "btcharcmp", [""; 2]),
        "bytea" => (pg_type::BYTEAOID, "bytea", "byteacmp", ["gbt_bytea"; 2]),
        "bit" => (pg_type::BITOID, "bit", "bitcmp", ["gbt_bit"; 2]),
        "bit varying" => (pg_type::VARBITOID, "varbit", "bitcmp", ["gbt_bit"; 2]),
        "numeric" => (pg_type::NUMERICOID, "numeric", "gin_numeric_cmp", ["gbt_numeric"; 2]),
        "uuid" => (pg_type::UUIDOID, "uuid", "uuid_cmp", ["gbt_uuid"; 2]),
        "anyenum" => (Oid(0), "anyenum", "gin_enum_cmp", ["gbt_enum"; 2]),
        other => panic!("{other}"),
    };
    Type { oid, gin, order, gist }
}

/// The library, the values of each type and the type that has the enumerated ones.
struct Given {
    library: Library,
    values: HashMap<String, Vec<Datum>>,
    mood: Oid,
}

impl Given {
    fn new(extension: &'static Extension) -> Given {
        let mut library = Library::new(extension);
        library.kit.session.guc.set("timezone", "Europe/Madrid");
        let mood = mood(&mut library);
        let mut given = Given { library, values: HashMap::default(), mood };
        for line in VECTORS.lines().filter_map(|l| l.strip_prefix("type\t")) {
            let (name, items) = line.split_once('\t').unwrap();
            let values = items.split('|').map(|item| given.value(name, item)).collect();
            given.values.insert(name.to_owned(), values);
        }
        given
    }

    fn value(&mut self, name: &str, text: &str) -> Datum {
        let oid = match type_of(name).oid {
            Oid(0) => self.mood,
            oid => oid,
        };
        self.library.read(oid, text)
    }

    /// Calls a comparison of the server or of the library.
    fn compare(&mut self, name: &str, a: &Datum, b: &Datum) -> Ordering {
        let args = [Some(a.clone()), Some(b.clone())];
        let s = &mut self.library.kit.session;
        let own = btree_gin::EXTENSION.functions.iter().find(|(own, _)| *own == name);
        let function = s.functions().get(name).or(own.map(|(_, f)| *f)).unwrap();
        let mut state = FnState::default();
        let info = info();
        let mut call =
            FnCall { args: &args, collation: C_COLLATION_OID, info: &info, state: &mut state };
        function(s, &mut call).unwrap().unwrap().as_i32().unwrap().cmp(&0)
    }
}

/// What a function of the server called directly knows of itself.
fn info() -> FnInfo {
    FnInfo {
        oid: Oid::INVALID,
        name: "".into(),
        source: "".into(),
        language: Oid::INVALID,
        strict: true,
        returns_set: false,
        arg_types: Vec::new(),
        result_type: Oid::INVALID,
        variadic: false,
        function: None,
    }
}

/// An enumerated type whose values were not made in their order.
fn mood(library: &mut Library) -> Oid {
    let oid = library.add_type(
        pg_type::OIDOID,
        &[
            (pg_type::TYPNAME, "btree_mood".into()),
            (pg_type::TYPTYPE, pg_type::TYPTYPE_ENUM.into()),
            (pg_type::TYPINPUT, functions::F_ENUM_IN.into()),
            (pg_type::TYPOUTPUT, functions::F_ENUM_OUT.into()),
        ],
    );
    let s = &mut library.kit.session;
    for (value, place, label) in [
        (70002, 1.0f32, "low"),
        (70004, 2.0, "high"),
        (70005, 0.5, "lowest"),
        (70007, 1.5, "middle"),
    ] {
        let row = Row(vec![
            Some(Oid(value).into()),
            Some(oid.into()),
            Some(place.into()),
            Some(label.into()),
        ]);
        s.catalog().insert(s, pg_enum::ENUM_RELATION_ID, row).unwrap();
    }
    oid
}

/// The lines of a method: the strategy, the type of the index, that on the right, the function of the operator, the value on
/// the right and the answers.
fn lines(method: &str) -> impl Iterator<Item = [&'static str; 6]> {
    let own = format!("{method}\t");
    VECTORS.lines().filter_map(move |line| {
        let line = line.strip_prefix(own.as_str())?;
        Some(line.split('\t').collect::<Vec<_>>().try_into().unwrap())
    })
}

/// The rows that a scan of a GIN index gives, as the answers of the operator are written.
fn scan(given: &mut Given, kind: &Type, rows: &[Datum], number: i16, query: &Datum) -> String {
    let name = |function: &str| format!("gin_{function}_{}", kind.gin);
    let mut keys = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let args = [Some(row.clone()), Some(PLACEHOLDER)];
        let l = &mut given.library;
        let value = name("extract_value");
        let made = l.support(&value, &args, C_COLLATION_OID, &None, GinValue::default());
        keys.push((made.unwrap().1.keys.remove(0).unwrap(), i));
    }
    keys.sort_by(|a, b| given.compare(kind.order, &a.0, &b.0));
    let mut args = vec![Some(query.clone()), Some(PLACEHOLDER), Some(number.into())];
    args.resize(7, Some(PLACEHOLDER));
    let l = &mut given.library;
    let asked =
        l.support(&name("extract_query"), &args, C_COLLATION_OID, &None, GinQuery::default());
    let asked = asked.unwrap().1;
    let start = asked.keys[0].clone().unwrap();
    let mut found = vec![b'0'; rows.len()];
    for (key, i) in keys {
        let order = given.compare(kind.order, &key, &start);
        if order.is_lt() || order.is_gt() && !asked.partial[0] {
            continue;
        }
        if asked.partial[0] {
            let args = [Some(start.clone()), Some(key), Some(number.into()), Some(PLACEHOLDER)];
            let data = GinPartial { extra: asked.extra[0].clone() };
            let prefix = name("compare_prefix");
            let (meets, _) =
                given.library.support(&prefix, &args, C_COLLATION_OID, &None, data).unwrap();
            match meets.unwrap().as_i32().unwrap() {
                0 => {}
                1.. => break,
                _ => continue,
            }
        }
        found[i] = b'1';
    }
    String::from_utf8(found).unwrap()
}

#[test]
fn a_gin_index_gives_the_rows_that_meet_each_operator() {
    let mut given = Given::new(&btree_gin::EXTENSION);
    let mut count = 0;
    for [strategy, left, right, operator, query, expected] in lines("gin") {
        let rows = given.values[left].clone();
        let value = given.value(right, query);
        let found = scan(&mut given, &type_of(left), &rows, strategy.parse().unwrap(), &value);
        assert_eq!(found, expected, "{operator} {query}");
        count += 1;
    }
    assert!(count > 1000, "{count}");
    let data = GinConsistent { recheck: true, ..GinConsistent::default() };
    let args = vec![Some(PLACEHOLDER); 8];
    let l = &mut given.library;
    let (meets, data) =
        l.support("gin_btree_consistent", &args, Oid::INVALID, &None, data).unwrap();
    assert!(meets.unwrap().as_bool().unwrap() && !data.recheck);
    for number in [0i16, 6, 0x31] {
        let args = [Some(1i32.into()), Some(PLACEHOLDER), Some(number.into()), Some(PLACEHOLDER)];
        let data = GinQuery::default();
        let error = l.support("gin_extract_query_int4", &args, Oid::INVALID, &None, data);
        let message = format!("unrecognized strategy number: {number}");
        assert_eq!(error.err().unwrap().message, message);
    }
}

/// The class that makes the keys of a type and the one that asks them.
fn classes(kind: &Type) -> [Class<'static>; 2] {
    let is_variable = ["gbt_text", "gbt_bytea", "gbt_bit", "gbt_numeric"].contains(&kind.gist[1]);
    let decompress = if is_variable { "gbt_var_decompress" } else { "gbt_decompress" };
    kind.gist.map(|prefix| Class { prefix, decompress, options: &None })
}

/// The class whose own functions answer: `timetz`, `timestamptz` and `bpchar` have theirs, and share the others.
fn asking(kind: &Type) -> Class<'static> {
    classes(kind)[0]
}

#[test]
fn a_gist_index_gives_the_rows_that_meet_each_operator() {
    let mut given = Given::new(&btree_gist::EXTENSION);
    let (mut count, mut left_out) = (0, 0);
    for [strategy, left, right, operator, query, expected] in lines("gist") {
        let kind = type_of(left);
        let [own, shared] = classes(&kind);
        let rows = given.values[left].clone();
        let value = given.value(right, query);
        let l = &mut given.library;
        let keys: Vec<Datum> = rows.iter().map(|row| stored(l, own, row, true)).collect();
        if strategy == DISTANCE {
            check_distances(l, &kind, operator, &rows, &keys, (&value, expected));
            continue;
        }
        let asked = (strategy.parse().unwrap(), &value);
        let mut meets = Vec::new();
        for (key, expected) in keys.iter().zip(expected.bytes()) {
            let (found, recheck) = gives(l, asking(&kind), asked, key, true).unwrap();
            let expected = expected == b'1';
            let right = found == expected || recheck && found;
            assert!(right, "{operator} {query} {key:?}");
            meets.push(found);
        }
        for size in [1, 2, 3, keys.len()] {
            for (keys, meets) in keys.chunks(size).zip(meets.chunks(size)) {
                let page = union(l, shared, keys);
                let found = gives(l, asking(&kind), asked, &page, false).unwrap().0;
                assert!(found || !meets.contains(&true), "{operator} {query} {keys:?}");
                left_out += usize::from(!found);
            }
        }
        count += 1;
    }
    assert!(count > 1000 && left_out > 1000, "{count} {left_out}");
}

/// The operator of the distance gives what the reference does, and that of the index, the same order.
fn check_distances(
    l: &mut Library,
    kind: &Type,
    function: &str,
    rows: &[Datum],
    keys: &[Datum],
    (query, expected): (&Datum, &str),
) {
    let result = match function {
        "ts_dist" | "tstz_dist" | "time_dist" => pg_type::INTERVALOID,
        "date_dist" => pg_type::INT4OID,
        _ => kind.oid,
    };
    let [own, shared] = classes(kind);
    for (i, expected) in expected.split('|').enumerate() {
        let args = [Some(rows[i].clone()), Some(query.clone())];
        match l.call(function, &args, &[]) {
            Ok(value) => assert_eq!(l.write(result, &value.unwrap()), expected, "{args:?}"),
            Err(error) => assert_eq!(format!("!{}", error.message), expected, "{args:?}"),
        }
        let Ok(of_row) = distance(l, own, (15, query), &keys[i], true) else {
            assert_eq!(expected, "!cannot subtract infinite dates");
            continue;
        };
        if let Ok(number) = expected.parse::<f64>() {
            // The distance of `real` has the digits of a `real`.
            let close = (of_row - number).abs() <= number.abs() * 1e-6;
            assert!(of_row == number || close, "{of_row} {expected}");
        }
        // A page is never farther than its rows.
        let page = union(l, shared, &keys[i..keys.len().min(i + 3)]);
        if let Ok(of_page) = distance(l, own, (15, query), &page, false) {
            assert!(of_page <= of_row, "{function} {of_page} {of_row}");
        }
    }
}

#[test]
fn a_page_is_split_in_two_and_grows_where_it_costs_least() {
    let mut given = Given::new(&btree_gist::EXTENSION);
    let mut names: Vec<String> = given.values.keys().cloned().collect();
    names.sort();
    for name in names {
        let kind = type_of(&name);
        if kind.gist[0].is_empty() {
            continue;
        }
        let [own, shared] = classes(&kind);
        let rows = given.values[&name].clone();
        let l = &mut given.library;
        let keys: Vec<Datum> = rows.iter().rev().map(|row| stored(l, own, row, true)).collect();
        for entries in [&keys[..], &keys[..2], &vec![keys[1].clone(); 9]] {
            let halves = split(l, shared, entries);
            assert_eq!(halves.left.len(), entries.len() / 2);
            for (side, key) in [(&halves.left, halves.left_key), (&halves.right, halves.right_key)]
            {
                let key = key.unwrap();
                for i in side {
                    let row = &rows[rows.len() - 1 - if entries == keys { *i } else { 1 }];
                    if entries.len() == 2 {
                        continue;
                    }
                    assert!(gives(l, own, (3, row), &key, false).unwrap().0, "{name} {row:?}");
                }
            }
        }
        // The page of the last numbers has only `NaN`, and that is any size for the reference.
        let keys = if name == "numeric" { keys[2..7].to_vec() } else { keys };
        // A page that already has the key costs nothing, and one that has not costs something. There is no difference between
        // infinite dates, and that of enumerated values is of their identifiers.
        if ["date", "anyenum"].contains(&name.as_str()) {
            continue;
        }
        let page = union(l, shared, &keys);
        for key in &keys {
            assert_eq!(penalty(l, shared, &page, key), 0.0, "{name}");
        }
        let one = union(l, shared, &keys[..1]);
        let last = keys.last().unwrap();
        assert!(penalty(l, shared, &one, last) > 0.0, "{name}");
        let other = union(l, shared, std::slice::from_ref(last));
        assert!(same(l, shared, &page, &page) && !same(l, shared, &one, &other), "{name}");
    }
}

#[test]
fn a_key_gives_its_value_again() {
    let mut given = Given::new(&btree_gist::EXTENSION);
    for (name, function) in [
        ("integer", "gbt_int4_fetch"),
        ("boolean", "gbt_bool_fetch"),
        ("anyenum", "gbt_enum_fetch"),
        ("interval", "gbt_intv_fetch"),
        ("macaddr", "gbt_macad_fetch"),
        ("uuid", "gbt_uuid_fetch"),
        ("double precision", "gbt_float8_fetch"),
        ("text", "gbt_var_fetch"),
        ("bit varying", "gbt_var_fetch"),
        ("numeric", "gbt_var_fetch"),
    ] {
        for row in given.values[name].clone() {
            let kind = type_of(name);
            let l = &mut given.library;
            let entry = GistEntry { key: stored(l, asking(&kind), &row, true), leaf: true };
            let args = [Some(PLACEHOLDER)];
            let (_, entry) = l.support(function, &args, Oid::INVALID, &None, entry).unwrap();
            // As text, because `NaN` is not equal to itself.
            assert_eq!(format!("{row:?}"), format!("{:?}", entry.key), "{name}");
        }
    }
}

#[test]
fn the_types_of_the_keys_are_neither_read_nor_written() {
    let mut library = Library::new(&btree_gist::EXTENSION);
    let args = [Some(Datum::text("x")), Some(pg_type::INT4OID.into()), Some((-1i32).into())];
    let error = library.call("gbtreekey_in", &args, &[]).unwrap_err();
    assert_eq!(error.code, states::FEATURE_NOT_SUPPORTED);
    assert_eq!(error.message, "cannot accept a value of type integer");
    let error = library.call("gbtreekey_out", &args[..1], &[]).unwrap_err();
    assert_eq!(error.message, "cannot display a value of type gbtreekey?");
    for (comparison, expected) in [(0i32, 0i16), (1, 1), (3, 3), (5, 5), (6, 0)] {
        let args = [Some(comparison.into())];
        let found = library.call("gist_translate_cmptype_btree", &args, &[]).unwrap();
        assert_eq!(found.unwrap().as_i16().unwrap(), expected);
    }
}
