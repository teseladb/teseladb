//! The paths the code that computes over columns reaches them by.
//!
//! The original has a crate over its column crates that gives them one set of paths: the arrays with their
//! builders and their data, the types with the schema, the kernels by name, the error, the batch and the tools.
//! The plan and the functions are written against those paths, and this crate gives the same ones from its root.

use std::any::TypeId;
use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayData, ArrayDataBuilder, ArrayDataRef, ArrayIter, ArrayRef, AsArray, BooleanArray,
    BufferSpec, ByteView, Capacities, DataTypeLayout, DynComparator, Int32Array, Int32Builder,
    MAX_INLINE_VIEW_LEN, MutableArrayData, StringArray, as_primitive_array, layout,
    make_comparator,
};
use teseladb_columns::compute::kernels;
use teseladb_columns::compute::{
    CastOptions, SortOptions, and, cast, concat, date_part, filter, interleave, lexsort_to_indices,
    not, nullif, partition, rank, sort, sum, take,
};
use teseladb_columns::datatypes::{
    ArrowNativeType, ArrowNativeTypeOp, ArrowNumericType, ArrowPrimitiveType,
    DECIMAL128_MAX_PRECISION, DataType, Field, FieldRef, Fields, Int32Type, IntervalUnit, Schema,
    SchemaBuilder, SchemaRef, TimeUnit, ToByteSlice, UnionFields, UnionMode, i256,
};
use teseladb_columns::error::{ArrowError, Result};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_columns::util::display::{ArrayFormatter, FormatOptions};
use teseladb_columns::util::pretty::pretty_format_batches;
use teseladb_columns::util::{bit_chunk_iterator, bit_iterator, bit_mask, bit_util};

fn same<A: 'static, B: 'static>() -> bool {
    TypeId::of::<A>() == TypeId::of::<B>()
}

#[test]
fn a_type_is_the_same_one_by_either_of_its_paths() {
    assert!(same::<ArrayData, teseladb_columns::data::ArrayData>());
    assert!(same::<ArrayDataBuilder, teseladb_columns::data::ArrayDataBuilder>());
    assert!(same::<ArrayDataRef, Rc<teseladb_columns::data::ArrayData>>());
    assert!(same::<BufferSpec, teseladb_columns::data::BufferSpec>());
    assert!(same::<ByteView, teseladb_columns::data::ByteView>());
    assert!(same::<DataTypeLayout, teseladb_columns::data::DataTypeLayout>());
    assert!(same::<Capacities, teseladb_columns::data::transform::Capacities>());
    assert!(same::<
        MutableArrayData<'static>,
        teseladb_columns::data::transform::MutableArrayData<'static>,
    >());
    assert!(same::<DynComparator, teseladb_columns::compute::cmp::DynComparator>());
    assert!(same::<Int32Builder, teseladb_columns::array::builder::Int32Builder>());
    assert!(same::<
        ArrayIter<&'static Int32Array>,
        teseladb_columns::array::iterator::ArrayIter<&'static Int32Array>,
    >());
    assert!(same::<DataType, teseladb_columns::schema::DataType>());
    assert!(same::<Field, teseladb_columns::schema::Field>());
    assert!(same::<FieldRef, Rc<teseladb_columns::schema::Field>>());
    assert!(same::<Fields, teseladb_columns::schema::Fields>());
    assert!(same::<Schema, teseladb_columns::schema::Schema>());
    assert!(same::<SchemaRef, Rc<teseladb_columns::schema::Schema>>());
    assert!(same::<SchemaBuilder, teseladb_columns::schema::SchemaBuilder>());
    assert!(same::<
        (IntervalUnit, TimeUnit),
        (teseladb_columns::schema::IntervalUnit, teseladb_columns::schema::TimeUnit),
    >());
    assert!(same::<
        (UnionFields, UnionMode),
        (teseladb_columns::schema::UnionFields, teseladb_columns::schema::UnionMode),
    >());
    assert!(same::<Int32Type, teseladb_columns::array::types::Int32Type>());
    assert!(same::<i256, teseladb_columns::buffer::i256>());
    assert!(same::<ArrowError, teseladb_columns::schema::ArrowError>());
    assert!(same::<Result<u8>, std::result::Result<u8, teseladb_columns::schema::ArrowError>>());
    assert!(same::<
        (RecordBatch, RecordBatchOptions),
        (teseladb_columns::array::RecordBatch, teseladb_columns::array::RecordBatchOptions),
    >());
    assert!(same::<
        (CastOptions<'static>, SortOptions),
        (
            teseladb_columns::compute::cast::CastOptions<'static>,
            teseladb_columns::schema::SortOptions
        ),
    >());
    assert!(same::<
        FormatOptions<'static>,
        teseladb_columns::compute::cast::display::FormatOptions<'static>,
    >());
    assert_eq!((MAX_INLINE_VIEW_LEN, DECIMAL128_MAX_PRECISION), (12, 38));
}

/// What the traits of the types give is reached by the paths of the types.
fn width<T: ArrowPrimitiveType + ArrowNumericType>() -> usize
where
    T::Native: ArrowNativeType + ArrowNativeTypeOp + ToByteSlice,
{
    T::Native::ZERO.to_byte_slice().len()
}

macro_rules! width_of_an_integer {
    ($t:ty) => {
        std::mem::size_of::<<$t as ArrowPrimitiveType>::Native>()
    };
}

#[test]
fn the_arrays_come_with_their_builders_their_casts_and_their_data() {
    let mut builder = Int32Builder::new();
    builder.append_value(7);
    builder.append_null();
    let numbers: ArrayRef = Rc::new(builder.finish());
    assert_eq!(as_primitive_array::<Int32Type>(&numbers).value(0), 7);
    assert_eq!(numbers.as_primitive::<Int32Type>().iter().collect::<Vec<_>>(), [Some(7), None]);
    assert_eq!(numbers.to_data().len(), 2);
    assert_eq!(layout(&DataType::Int32).buffers.len(), 1);
    let wide = teseladb_columns::array::downcast_integer! {
        numbers.data_type() => (width_of_an_integer),
        _ => 0,
    };
    assert_eq!(wide, 4, "the macros over arrays are reached by the path of the arrays");
    let batch =
        teseladb_columns::array::record_batch!(("n", Int32, [1, 2, 3])).expect("one column");
    assert_eq!((batch.num_rows(), batch.num_columns()), (3, 1));
    assert_eq!(width::<Int32Type>(), 4);
    let compare = make_comparator(&numbers, &numbers, SortOptions::default()).expect("one type");
    assert!(compare(1, 0).is_lt(), "a null goes first by default");
}

#[test]
fn the_kernels_are_reached_by_their_names() {
    let numbers = Int32Array::from(vec![Some(3), None, Some(1), Some(2)]);
    let odd = BooleanArray::from(vec![true, false, true, false]);
    assert_eq!(sum(&numbers), Some(6));
    assert_eq!(filter(&numbers, &odd).expect("one length").len(), 2);
    assert_eq!(nullif(&numbers, &odd).expect("one length").null_count(), 3);
    assert_eq!(and(&odd, &not(&odd).expect("a mask")).expect("one length").true_count(), 0);
    let sorted = sort(&numbers, None).expect("a type with an order");
    assert_eq!(
        sorted.as_primitive::<Int32Type>().iter().collect::<Vec<_>>(),
        [None, Some(1), Some(2), Some(3)]
    );
    assert_eq!(rank(&numbers, None).expect("a type with an order"), [4, 1, 2, 3]);
    assert_eq!(
        partition(&[Rc::new(numbers.clone()) as ArrayRef]).expect("a column").ranges().len(),
        4
    );
    let places = lexsort_to_indices(
        &[teseladb_columns::compute::SortColumn {
            values: Rc::new(numbers.clone()),
            options: None,
        }],
        None,
    )
    .expect("a column");
    assert_eq!(take(&numbers, &places, None).expect("places inside").len(), 4);
    assert_eq!(concat(&[&numbers, &numbers]).expect("one type").len(), 8);
    assert_eq!(interleave(&[&numbers], &[(0, 3), (0, 0)]).expect("places inside").len(), 2);
    let texts = cast(&numbers, &DataType::Utf8).expect("a number has a text");
    assert_eq!(texts.as_string::<i32>().value(0), "3");
    let days = teseladb_columns::array::Date32Array::from(vec![0]);
    assert_eq!(
        date_part(&days, teseladb_columns::compute::DatePart::Year).expect("a date").len(),
        1
    );
}

#[test]
fn the_kernels_are_reached_by_their_families_too() {
    let numbers = Int32Array::from(vec![1, 2, 3]);
    let texts = StringArray::from(vec!["tesela", "nodo", "lote"]);
    assert_eq!(kernels::cmp::eq(&numbers, &numbers).expect("one type").true_count(), 3);
    assert_eq!(kernels::numeric::add(&numbers, &numbers).expect("one type").len(), 3);
    assert_eq!(kernels::length::length(&texts).expect("a text").len(), 3);
    assert_eq!(kernels::substring::substring(&texts, 0, Some(2)).expect("a text").len(), 3);
    assert_eq!(
        kernels::concat_elements::concat_elements_utf8(&texts, &texts)
            .expect("one length")
            .value(1),
        "nodonodo"
    );
    let pattern = StringArray::new_scalar("%o%");
    assert_eq!(kernels::comparison::like(&texts, &pattern).expect("a text").true_count(), 2);
    let mask = BooleanArray::from(vec![true, false, true]);
    assert_eq!(kernels::zip::zip(&mask, &numbers, &numbers).expect("one length").len(), 3);
    assert_eq!(kernels::cast::cast(&numbers, &DataType::Int64).expect("a wider number").len(), 3);
    assert_eq!(<Int32Type as kernels::cast_utils::Parser>::parse("12"), Some(12));
    assert_eq!(kernels::aggregate::max(&numbers), Some(3));
    assert_eq!(kernels::bitwise::bitwise_and(&numbers, &numbers).expect("one length").value(2), 3);
    assert_eq!(kernels::temporal::DatePart::Year.to_string(), "Year");
}

#[test]
fn the_batch_the_error_and_the_tools_have_their_own_paths() {
    let schema: SchemaRef = Rc::new(Schema::new(vec![Field::new("n", DataType::Int32, true)]));
    let column: ArrayRef = Rc::new(Int32Array::from(vec![1, 2]));
    let batch = RecordBatch::try_new(Rc::clone(&schema), vec![Rc::clone(&column)])
        .expect("a column of the schema");
    let drawn = pretty_format_batches(&[batch]).expect("a batch").to_string();
    assert!(drawn.contains("| n |"), "{drawn}");
    let formatter =
        ArrayFormatter::try_new(column.as_ref(), &FormatOptions::default()).expect("a number");
    assert_eq!(formatter.value(1).to_string(), "2");
    let refused: Result<RecordBatch> = RecordBatch::try_new(schema, vec![]);
    assert!(matches!(refused, Err(ArrowError::InvalidArgumentError(_))));
    assert_eq!(bit_util::ceil(9, 8), 2);
    assert!(bit_util::get_bit(&[0b0000_0100], 2));
    assert_eq!(
        bit_iterator::BitIndexIterator::new(&[0b0000_0101], 0, 8).collect::<Vec<_>>(),
        [0, 2]
    );
    assert_eq!(bit_chunk_iterator::BitChunks::new(&[0xFF; 8], 0, 64).iter().next(), Some(u64::MAX));
    let mut target = [0_u8; 1];
    assert_eq!(
        bit_mask::set_bits(&mut target, &[0b0000_0110], 0, 0, 8),
        6,
        "the bits left unset are counted"
    );
    assert_eq!(
        teseladb_columns::temporal_conversions::date32_to_datetime(1).map(|d| d.to_string()),
        Some("1970-01-02 00:00:00".into())
    );
    let room = teseladb_columns::buffer::MutableBuffer::new(1);
    assert_eq!(
        room.as_ptr().addr() % teseladb_columns::alloc::ALIGNMENT,
        0,
        "a buffer starts where the alignment says"
    );
}
