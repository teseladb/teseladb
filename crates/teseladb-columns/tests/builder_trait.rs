//! Builders of dictionaries, runs and structs through the builder trait (025 T043, T212): each one counts its
//! slots, builds a copy without resetting, builds keeping its dictionary values, builds and resets, and comes back
//! from `Any` as itself — as the original's builders do.

use std::any::Any;

use teseladb_columns::array::builder::{
    ArrayBuilder, BinaryRunBuilder, FixedSizeBinaryDictionaryBuilder, Int32Builder,
    PrimitiveDictionaryBuilder, PrimitiveRunBuilder, StringDictionaryBuilder, StringRunBuilder,
    StructBuilder,
};
use teseladb_columns::array::{Array, ArrayRef};
use teseladb_columns::datatypes::{DataType, Field, Int8Type, Int16Type, Int32Type, Int64Type};

/// Fills `builder` with three rows twice and checks what the trait gives.
fn exercise<B: ArrayBuilder>(mut builder: B, fill: impl Fn(&mut B)) {
    assert!(builder.is_empty());
    fill(&mut builder);
    assert_eq!(builder.len(), 3);
    let copy: ArrayRef = builder.finish_cloned();
    assert_eq!(copy.len(), 3, "a copy keeps the builder's rows");
    assert_eq!(builder.len(), 3);
    let kept = builder.finish_preserve_values();
    assert_eq!(kept.data_type(), copy.data_type());
    assert_eq!(builder.len(), 0);
    fill(&mut builder);
    assert_eq!(builder.finish().len(), 3);
    assert!(builder.as_any().downcast_ref::<B>().is_some());
    assert!(builder.as_any_mut().downcast_mut::<B>().is_some());
    let boxed: Box<dyn Any> = Box::new(builder).into_box_any();
    assert!(boxed.downcast::<B>().is_ok());
}

#[test]
fn dictionary_builders_build_through_the_trait() {
    exercise(PrimitiveDictionaryBuilder::<Int8Type, Int32Type>::default(), |b| {
        b.append_value(7);
        b.append_null();
        b.append_value(7);
    });
    exercise(FixedSizeBinaryDictionaryBuilder::<Int16Type>::new(2), |b| {
        b.append(b"ab").expect("two bytes");
        b.append_null();
        b.append(b"cd").expect("two bytes");
    });
    exercise(StringDictionaryBuilder::<Int32Type>::new(), |b| {
        b.append_value("x");
        b.append_value("y");
        b.append_null();
    });
}

#[test]
fn run_builders_build_through_the_trait() {
    exercise(PrimitiveRunBuilder::<Int32Type, Int64Type>::new(), |b| {
        b.append_value(5);
        b.append_value(5);
        b.append_null();
    });
    exercise(StringRunBuilder::<Int16Type>::new(), |b| {
        b.append_value("a");
        b.append_null();
        b.append_value("b");
    });
    exercise(BinaryRunBuilder::<Int64Type>::new(), |b| {
        b.append_value(b"a");
        b.append_value(b"a");
        b.append_value(b"c");
    });
}

#[test]
fn a_struct_builder_builds_through_the_trait() {
    let fields = vec![Field::new("a", DataType::Int32, true)];
    exercise(StructBuilder::from_fields(fields, 3), |b| {
        for value in [Some(1), None, Some(3)] {
            b.field_builder::<Int32Builder>(0).expect("an integer field").append_option(value);
            b.append(value.is_some());
        }
    });
}
