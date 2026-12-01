//! The heap measure of values, types and statistics (025 T043, T212): each scalar kind and each data type owns
//! what the original counts for it — nothing for fixed-width values, the capacity of what it allocates, and a
//! shared allocation counted once however many times it is reached.

use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_columns::array::types::Int32Type;
use teseladb_columns::array::{
    Array, FixedSizeListArray, Int32Array, Int32Builder, LargeListArray, LargeListViewArray,
    ListArray, ListViewArray, MapBuilder, StringBuilder, StructArray,
};
use teseladb_columns::datatypes::{
    DataType, Field, FieldRef, Fields, IntervalUnit, TimeUnit, UnionFields, UnionMode, i256,
};
use teseladb_sqlplan::common::heap_size::{DFHeapSize, DFHeapSizeCtx};
use teseladb_sqlplan::common::{HashMap, ScalarValue};

const RC_COUNTS: usize = 2 * size_of::<usize>();

fn size<T: DFHeapSize + ?Sized>(v: &T) -> usize {
    v.heap_size(&mut DFHeapSizeCtx::default())
}

/// What an `Rc` of an array owns: its counts, the array's struct and the array's buffers.
fn rc_array<T: Array>(array: &T) -> usize {
    RC_COUNTS + size_of::<T>() + array.get_array_memory_size()
}

fn field(name: &str, data_type: DataType) -> FieldRef {
    Rc::new(Field::new(name, data_type, true))
}

/// What an `Rc` of a field of a fixed-width type with no metadata owns.
fn rc_field(f: &FieldRef) -> usize {
    RC_COUNTS + size_of::<Field>() + f.name().capacity()
}

#[test]
fn fixed_width_scalars_own_nothing_on_the_heap() {
    use ScalarValue as S;
    let values = [
        S::Null,
        S::Boolean(Some(true)),
        S::Float32(Some(1.0)),
        S::Float64(Some(2.0)),
        S::Decimal32(Some(1), 5, 2),
        S::Decimal64(Some(1), 10, 2),
        S::Decimal128(Some(1), 20, 2),
        S::Decimal256(Some(i256::from_i128(7)), 40, 2),
        S::Int8(Some(1)),
        S::Int16(Some(1)),
        S::Int32(Some(1)),
        S::Int64(Some(1)),
        S::UInt8(Some(1)),
        S::UInt16(Some(1)),
        S::UInt32(Some(1)),
        S::UInt64(Some(1)),
        S::Date32(Some(1)),
        S::Date64(Some(1)),
        S::Time32Second(Some(1)),
        S::Time32Millisecond(Some(1)),
        S::Time64Microsecond(Some(1)),
        S::Time64Nanosecond(Some(1)),
        S::TimestampSecond(Some(1), None),
        S::TimestampMillisecond(Some(1), None),
        S::TimestampMicrosecond(Some(1), None),
        S::TimestampNanosecond(Some(1), None),
        S::IntervalYearMonth(Some(1)),
        S::new_interval_dt(1, 2),
        S::new_interval_mdn(1, 2, 3),
        S::DurationSecond(Some(1)),
        S::DurationMillisecond(Some(1)),
        S::DurationMicrosecond(Some(1)),
        S::DurationNanosecond(Some(1)),
        S::Utf8(None),
        S::Binary(None),
    ];
    for v in values {
        assert_eq!(size(&v), 0, "{v:?}");
    }
}

#[test]
fn a_time_zone_counts_its_shared_text_once() {
    let tz: Rc<str> = Rc::from("Europe/Madrid");
    let expected = RC_COUNTS + tz.len();
    for v in [
        ScalarValue::TimestampSecond(Some(1), Some(Rc::clone(&tz))),
        ScalarValue::TimestampMillisecond(Some(1), Some(Rc::clone(&tz))),
        ScalarValue::TimestampMicrosecond(Some(1), Some(Rc::clone(&tz))),
        ScalarValue::TimestampNanosecond(Some(1), Some(Rc::clone(&tz))),
    ] {
        assert_eq!(size(&v), expected, "{v:?}");
    }
    let mut ctx = DFHeapSizeCtx::default();
    let a = ScalarValue::TimestampSecond(Some(1), Some(Rc::clone(&tz)));
    let b = ScalarValue::TimestampNanosecond(Some(2), Some(Rc::clone(&tz)));
    assert_eq!(a.heap_size(&mut ctx) + b.heap_size(&mut ctx), expected);
}

#[test]
fn texts_and_bytes_own_their_capacity() {
    let text = || {
        let mut s = String::with_capacity(40);
        s.push_str("hello");
        s
    };
    let bytes = || {
        let mut b = Vec::with_capacity(24);
        b.extend_from_slice(&[1, 2, 3]);
        b
    };
    use ScalarValue as S;
    for v in [S::Utf8(Some(text())), S::LargeUtf8(Some(text())), S::Utf8View(Some(text()))] {
        assert_eq!(size(&v), 40, "{v:?}");
    }
    for v in [
        S::Binary(Some(bytes())),
        S::LargeBinary(Some(bytes())),
        S::BinaryView(Some(bytes())),
        S::FixedSizeBinary(3, Some(bytes())),
    ] {
        assert_eq!(size(&v), 24, "{v:?}");
    }
}

#[test]
fn nested_scalars_own_their_shared_array_once() {
    let list = Rc::new(ListArray::from_iter_primitive::<Int32Type, _, _>(vec![Some(vec![
        Some(1),
        Some(2),
    ])]));
    let large =
        Rc::new(LargeListArray::from_iter_primitive::<Int32Type, _, _>(vec![Some(vec![Some(3)])]));
    let fixed = Rc::new(FixedSizeListArray::new(
        field("item", DataType::Int32),
        2,
        Rc::new(Int32Array::from(vec![1, 2])),
        None,
    ));
    let view = Rc::new(ListViewArray::from_iter_primitive::<Int32Type, _, _>(vec![Some(vec![
        Some(4),
        None,
    ])]));
    let large_view = Rc::new(LargeListViewArray::from_iter_primitive::<Int32Type, _, _>(vec![
        Some(vec![Some(5)]),
    ]));
    let structs = Rc::new(StructArray::from(vec![(
        field("a", DataType::Int32),
        Rc::new(Int32Array::from(vec![1, 2, 3])) as _,
    )]));
    let mut builder = MapBuilder::new(None, StringBuilder::new(), Int32Builder::new());
    builder.keys().append_value("key");
    builder.values().append_value(1);
    builder.append(true).expect("a map entry");
    let map = Rc::new(builder.finish());

    assert_eq!(size(&ScalarValue::List(Rc::clone(&list))), rc_array(list.as_ref()));
    assert_eq!(size(&ScalarValue::LargeList(Rc::clone(&large))), rc_array(large.as_ref()));
    assert_eq!(size(&ScalarValue::FixedSizeList(Rc::clone(&fixed))), rc_array(fixed.as_ref()));
    assert_eq!(size(&ScalarValue::ListView(Rc::clone(&view))), rc_array(view.as_ref()));
    assert_eq!(
        size(&ScalarValue::LargeListView(Rc::clone(&large_view))),
        rc_array(large_view.as_ref())
    );
    assert_eq!(size(&ScalarValue::Struct(Rc::clone(&structs))), rc_array(structs.as_ref()));
    assert_eq!(size(&ScalarValue::Map(Rc::clone(&map))), rc_array(map.as_ref()));

    // Two values over the same array, measured together, count it once.
    let mut ctx = DFHeapSizeCtx::default();
    let twice = ScalarValue::List(Rc::clone(&list)).heap_size(&mut ctx)
        + ScalarValue::List(Rc::clone(&list)).heap_size(&mut ctx);
    assert_eq!(twice, rc_array(list.as_ref()));
}

#[test]
fn dictionary_union_and_run_end_values_own_their_boxes_and_fields() {
    let text = String::from("dictionary value");
    let dictionary = ScalarValue::Dictionary(
        Box::new(DataType::Int32),
        Box::new(ScalarValue::Utf8(Some(text.clone()))),
    );
    assert_eq!(
        size(&dictionary),
        size_of::<DataType>() + size_of::<ScalarValue>() + text.capacity()
    );

    let a = field("a", DataType::Int32);
    let b = field("bb", DataType::Int64);
    let fields =
        UnionFields::try_new(vec![0, 1], vec![Rc::clone(&a), Rc::clone(&b)]).expect("union");
    let fields_size = rc_field(&a) + rc_field(&b);
    let union = ScalarValue::Union(
        Some((0, Box::new(ScalarValue::Int32(Some(1))))),
        fields.clone(),
        UnionMode::Sparse,
    );
    assert_eq!(size(&union), size_of::<ScalarValue>() + fields_size);
    let null_union = ScalarValue::Union(None, fields, UnionMode::Dense);
    assert_eq!(size(&null_union), fields_size);

    let run_ends = field("run_ends", DataType::Int32);
    let values = field("values", DataType::Int64);
    let run_end = ScalarValue::RunEndEncoded(
        Rc::clone(&run_ends),
        Rc::clone(&values),
        Box::new(ScalarValue::Int64(Some(9))),
    );
    assert_eq!(size(&run_end), rc_field(&run_ends) + rc_field(&values) + size_of::<ScalarValue>());
}

#[test]
fn fixed_width_types_own_nothing_and_nested_types_own_their_fields() {
    let zero = [
        DataType::Null,
        DataType::Boolean,
        DataType::Int8,
        DataType::Int16,
        DataType::Int32,
        DataType::Int64,
        DataType::UInt8,
        DataType::UInt16,
        DataType::UInt32,
        DataType::UInt64,
        DataType::Float32,
        DataType::Float64,
        DataType::Timestamp(TimeUnit::Second, None),
        DataType::Date32,
        DataType::Date64,
        DataType::Time32(TimeUnit::Millisecond),
        DataType::Time64(TimeUnit::Nanosecond),
        DataType::Duration(TimeUnit::Microsecond),
        DataType::Interval(IntervalUnit::MonthDayNano),
        DataType::Binary,
        DataType::FixedSizeBinary(16),
        DataType::LargeBinary,
        DataType::BinaryView,
        DataType::Utf8,
        DataType::LargeUtf8,
        DataType::Utf8View,
        DataType::Decimal32(9, 2),
        DataType::Decimal64(18, 2),
        DataType::Decimal128(38, 2),
        DataType::Decimal256(76, 2),
    ];
    for t in zero {
        assert_eq!(size(&t), 0, "{t}");
    }

    let tz: Rc<str> = Rc::from("UTC");
    assert_eq!(size(&DataType::Timestamp(TimeUnit::Nanosecond, Some(tz))), RC_COUNTS + 3);

    let item = field("item", DataType::Int32);
    let one = rc_field(&item);
    for t in [
        DataType::List(Rc::clone(&item)),
        DataType::ListView(Rc::clone(&item)),
        DataType::LargeList(Rc::clone(&item)),
        DataType::LargeListView(Rc::clone(&item)),
        DataType::FixedSizeList(Rc::clone(&item), 3),
        DataType::Map(Rc::clone(&item), false),
    ] {
        assert_eq!(size(&t), one, "{t}");
    }

    let other = field("other", DataType::Utf8);
    let both = one + rc_field(&other);
    let structs = DataType::Struct(Fields::from(vec![Rc::clone(&item), Rc::clone(&other)]));
    assert_eq!(size(&structs), both);
    // The same field twice is one allocation.
    let repeated = DataType::Struct(Fields::from(vec![Rc::clone(&item), Rc::clone(&item)]));
    assert_eq!(size(&repeated), one);

    let union = DataType::Union(
        UnionFields::try_new(vec![0, 5], vec![Rc::clone(&item), Rc::clone(&other)]).expect("union"),
        UnionMode::Dense,
    );
    assert_eq!(size(&union), both);

    let dictionary = DataType::Dictionary(Box::new(DataType::Int8), Box::new(DataType::Utf8));
    assert_eq!(size(&dictionary), 2 * size_of::<DataType>());

    let run_end = DataType::RunEndEncoded(Rc::clone(&item), Rc::clone(&other));
    assert_eq!(size(&run_end), both);
}

#[test]
fn a_field_owns_its_name_its_type_and_its_metadata() {
    let plain = Field::new("name", DataType::Utf8, false);
    assert_eq!(size(&plain), plain.name().capacity());

    let metadata = BTreeMap::from([(String::from("k"), String::from("value"))]);
    let with = plain.clone().with_metadata(metadata);
    let map_size = size_of::<(String, String)>() + 1 + 5;
    assert_eq!(
        size(&with),
        plain.name().capacity() + RC_COUNTS + size_of::<BTreeMap<String, String>>() + map_size
    );
}

/// A value of one byte that owns nothing, to measure a map of entries of one byte.
#[derive(PartialEq, Eq, Hash)]
struct Unit;

impl DFHeapSize for Unit {
    fn heap_size(&self, _: &mut DFHeapSizeCtx) -> usize {
        0
    }
}

/// The buckets hashbrown's table holds for a capacity: at least 14, 7 or 3 entries by the entry's size, the
/// next power of two from four, and above 14 the capacity over its load factor of 7/8.
fn buckets(capacity: usize, entry: usize) -> usize {
    if capacity >= 15 {
        return (capacity * 8 / 7).next_power_of_two();
    }
    let least = match entry {
        0..=1 => 14,
        2..=3 => 7,
        _ => 3,
    };
    match least.max(capacity) {
        c if c < 4 => 4,
        c if c < 8 => 8,
        _ => 16,
    }
}

fn table_size<K, V>(map: &HashMap<K, V>) -> usize {
    16 + buckets(map.capacity(), size_of::<(K, V)>()) * (size_of::<(K, V)>() + 1)
}

#[test]
fn a_hash_map_owns_its_table_by_capacity_and_its_entries() {
    let mut small: HashMap<u8, Unit> = <HashMap<_, _>>::default();
    small.insert(1, Unit);
    assert_eq!(size_of::<(u8, Unit)>(), 1);
    assert_eq!(size(&small), table_size(&small));

    let mut pair: HashMap<u8, u8> = <HashMap<_, _>>::default();
    pair.insert(1, 2);
    assert_eq!(size(&pair), table_size(&pair));

    for wanted in [1, 5, 10, 40] {
        let mut wide: HashMap<u64, u64> = <HashMap<_, _>>::default();
        wide.reserve(wanted);
        wide.insert(1, 1);
        assert_eq!(size(&wide), table_size(&wide), "{wanted}");
    }

    let mut texts: HashMap<String, String> = <HashMap<_, _>>::default();
    let key = String::from("key");
    let value = String::from("a value");
    let contents = key.capacity() + value.capacity();
    texts.insert(key, value);
    assert_eq!(size(&texts), table_size(&texts) + contents);
}

#[test]
fn a_tree_map_owns_its_entries_and_a_triple_its_three_parts() {
    let map = BTreeMap::from([(1u32, String::from("one")), (2, String::from("two!"))]);
    assert_eq!(size(&map), 2 * size_of::<(u32, String)>() + 3 + 4);

    let triple = (String::from("ab"), 7i64, String::from("cde"));
    assert_eq!(size(&triple), 5);
}
