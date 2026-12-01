//! The bytes the states of variable length of an aggregation are weighed at when it decides what to spill (025
//! FR-027, FR-034).
//!
//! A state of fixed width (a sum, a count) is weighed by its type. A state of variable length grows with the values
//! the aggregate takes in, so it is weighed by those values: by the bytes of every value taken in when the state
//! collects them (a list: `array_agg`, the set of a `DISTINCT`), and, when it keeps one value per group (`min`, `max`
//! of strings), by the smaller of the bytes taken in and the groups times the widest value taken in. Both are upper
//! bounds of what the state holds and are made of the values alone, summed or maxed value by value, so they do not
//! depend on the slices the budget cut: the same input spills at the same rows under any budget.

use teseladb_columns::array::{Array, AsArray, OffsetSizeTrait};
use teseladb_columns::datatypes::{DataType, FieldRef};

/// The bytes one value is weighed at when its type is none of those measured (a dictionary, a union).
const OTHER_VALUE_BYTES: usize = 64;

/// How the state of an aggregate is weighed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StateWeight {
    /// Every state field has a fixed width: weighed by its type alone.
    Fixed,
    /// A state field is a string or a binary value, one per group.
    Scalar,
    /// A state field is nested (a list, a struct): it collects the values taken in.
    Nested,
}

/// How a state made of `fields` is weighed.
pub(crate) fn state_weight(fields: &[FieldRef]) -> StateWeight {
    if fields.iter().any(|field| field.data_type().is_nested()) {
        StateWeight::Nested
    } else if fields.iter().any(|field| is_variable(field.data_type())) {
        StateWeight::Scalar
    } else {
        StateWeight::Fixed
    }
}

/// Whether values of `data_type` are strings or binaries.
pub(crate) fn is_variable(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::Utf8
            | DataType::LargeUtf8
            | DataType::Utf8View
            | DataType::Binary
            | DataType::LargeBinary
            | DataType::BinaryView
    )
}

/// The bytes of variable length taken in by the states of one partition.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TakenBytes {
    /// The bytes of the values taken in by states that collect them.
    pub(crate) nested: usize,
    /// The bytes of the values taken in by states that keep one value per group, and the widest of those values.
    pub(crate) scalar: usize,
    pub(crate) widest: usize,
}

impl TakenBytes {
    /// Takes in `values`, the arguments (or the states) of an aggregate weighed as `weight`.
    pub(crate) fn take_in(
        &mut self,
        weight: StateWeight,
        values: &[teseladb_columns::array::ArrayRef],
    ) {
        match weight {
            StateWeight::Fixed => {}
            StateWeight::Nested => {
                self.nested +=
                    values.iter().map(|value| value_bytes(value.as_ref())).sum::<usize>();
            }
            StateWeight::Scalar => {
                for value in values.iter().filter(|value| is_variable(value.data_type())) {
                    self.scalar += value_bytes(value.as_ref());
                    self.widest = self.widest.max(widest_value(value.as_ref()));
                }
            }
        }
    }

    /// The weight of the states of `groups` groups with `scalar_fields` string or binary state fields each.
    pub(crate) fn weight(&self, groups: usize, scalar_fields: usize) -> usize {
        let one_per_group = groups.saturating_mul(scalar_fields).saturating_mul(self.widest);
        self.nested.saturating_add(self.scalar.min(one_per_group))
    }
}

/// The bytes of the values between two offsets, and of the offsets of the values.
fn span<O: OffsetSizeTrait>(offsets: &[O]) -> usize {
    match (offsets.first(), offsets.last()) {
        (Some(first), Some(last)) => {
            (last.as_usize() - first.as_usize()) + (offsets.len() - 1) * std::mem::size_of::<O>()
        }
        _ => 0,
    }
}

/// The bytes of the values of a view array: 16 per view, and the bytes of each value longer than a view holds.
fn view_bytes(views: &[u128]) -> usize {
    views
        .iter()
        .map(|view| {
            // The low 32 bits of a view are the length of its value.
            let len = (*view as u32) as usize;
            16 + if len > 12 { len } else { 0 }
        })
        .sum()
}

/// The bytes of the values of `array`, counted value by value: the bytes of a slice of rows are the sum of those of
/// its parts, whatever the cuts.
pub(crate) fn value_bytes(array: &dyn Array) -> usize {
    let len = array.len();
    if let Some(width) = array.data_type().primitive_width() {
        return width * len;
    }
    match array.data_type() {
        DataType::Null => 0,
        DataType::Boolean => len,
        DataType::Utf8 => array.as_string_opt::<i32>().map_or(0, |a| span(a.value_offsets())),
        DataType::LargeUtf8 => array.as_string_opt::<i64>().map_or(0, |a| span(a.value_offsets())),
        DataType::Binary => array.as_binary_opt::<i32>().map_or(0, |a| span(a.value_offsets())),
        DataType::LargeBinary => {
            array.as_binary_opt::<i64>().map_or(0, |a| span(a.value_offsets()))
        }
        DataType::Utf8View => array.as_string_view_opt().map_or(0, |a| view_bytes(a.views())),
        DataType::BinaryView => array.as_binary_view_opt().map_or(0, |a| view_bytes(a.views())),
        DataType::List(_) => array.as_list_opt::<i32>().map_or(0, |a| {
            let offsets = a.value_offsets();
            span_of_children(offsets, a.values().as_ref())
        }),
        DataType::LargeList(_) => array.as_list_opt::<i64>().map_or(0, |a| {
            let offsets = a.value_offsets();
            span_of_children(offsets, a.values().as_ref())
        }),
        DataType::Map(_, _) => array.as_map_opt().map_or(0, |a| {
            let offsets = a.value_offsets();
            span_of_children(offsets, a.entries())
        }),
        DataType::FixedSizeList(_, _) => {
            array.as_fixed_size_list_opt().map_or(0, |a| value_bytes(a.values().as_ref()))
        }
        DataType::Struct(_) => array
            .as_struct_opt()
            .map_or(0, |a| a.columns().iter().map(|column| value_bytes(column.as_ref())).sum()),
        _ => OTHER_VALUE_BYTES * len,
    }
}

/// The bytes of the offsets of a list and of the child values between its first and last offset.
fn span_of_children<O: OffsetSizeTrait>(offsets: &[O], values: &dyn Array) -> usize {
    let (Some(first), Some(last)) = (offsets.first(), offsets.last()) else { return 0 };
    let (first, last) = (first.as_usize(), last.as_usize());
    (offsets.len() - 1) * std::mem::size_of::<O>()
        + value_bytes(values.slice(first, last - first).as_ref())
}

/// The bytes of the widest string or binary value of `array`, with its offset.
pub(crate) fn widest_value(array: &dyn Array) -> usize {
    fn widest<O: OffsetSizeTrait>(offsets: &[O]) -> usize {
        offsets
            .windows(2)
            .map(|pair| pair[1].as_usize() - pair[0].as_usize())
            .max()
            .map_or(0, |len| len + std::mem::size_of::<O>())
    }
    fn widest_view(views: &[u128]) -> usize {
        views.iter().map(|view| (*view as u32) as usize).max().map_or(0, |len| len + 16)
    }
    match array.data_type() {
        DataType::Utf8 => array.as_string_opt::<i32>().map_or(0, |a| widest(a.value_offsets())),
        DataType::LargeUtf8 => {
            array.as_string_opt::<i64>().map_or(0, |a| widest(a.value_offsets()))
        }
        DataType::Binary => array.as_binary_opt::<i32>().map_or(0, |a| widest(a.value_offsets())),
        DataType::LargeBinary => {
            array.as_binary_opt::<i64>().map_or(0, |a| widest(a.value_offsets()))
        }
        DataType::Utf8View => array.as_string_view_opt().map_or(0, |a| widest_view(a.views())),
        DataType::BinaryView => array.as_binary_view_opt().map_or(0, |a| widest_view(a.views())),
        _ => 0,
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::array::{Array, ArrayRef, Int64Array, ListArray, StringArray};
    use teseladb_columns::datatypes::Int64Type;

    use super::{StateWeight, TakenBytes, value_bytes, widest_value};

    fn strings() -> ArrayRef {
        Rc::new(StringArray::from(vec!["a", "bbbb", "", "cc", "dddddddd", "e"]))
    }

    #[test]
    fn the_bytes_of_a_slice_are_the_sum_of_those_of_its_parts_whatever_the_cut() {
        let all = strings();
        let whole = value_bytes(all.as_ref());
        assert_eq!(whole, 16 + 6 * 4);
        for cut in 0..=all.len() {
            let left = value_bytes(all.slice(0, cut).as_ref());
            let right = value_bytes(all.slice(cut, all.len() - cut).as_ref());
            assert_eq!(left + right, whole, "cut at {cut}");
        }
        let lists: ArrayRef = Rc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(vec![
            Some(vec![Some(1), Some(2)]),
            None,
            Some(vec![Some(3)]),
        ]));
        let whole = value_bytes(lists.as_ref());
        assert_eq!(whole, 3 * 4 + 3 * 8);
        let parts =
            value_bytes(lists.slice(0, 1).as_ref()) + value_bytes(lists.slice(1, 2).as_ref());
        assert_eq!(parts, whole);
        let numbers: ArrayRef = Rc::new(Int64Array::from_iter_values(0..10));
        assert_eq!(value_bytes(numbers.as_ref()), 80);
    }

    #[test]
    fn a_state_of_one_value_per_group_weighs_at_most_the_groups_times_the_widest_value() {
        let mut taken = TakenBytes::default();
        assert_eq!(widest_value(strings().as_ref()), 8 + 4);
        for _ in 0..100 {
            taken.take_in(StateWeight::Scalar, &[strings()]);
        }
        // 100 × 40 bytes taken in, but 3 groups keep at most one value of 12 bytes each.
        assert_eq!(taken.weight(3, 1), 36);
        assert_eq!(taken.weight(1_000, 1), 4_000);
        let mut collected = TakenBytes::default();
        for _ in 0..100 {
            collected.take_in(StateWeight::Nested, &[strings()]);
        }
        assert_eq!(collected.weight(3, 0), 4_000);
    }

    #[test]
    fn every_string_and_binary_layout_is_weighed_by_its_bytes_and_offsets() {
        use teseladb_columns::array::{
            BinaryArray, BinaryViewArray, LargeBinaryArray, LargeStringArray, StringViewArray,
        };
        // A value of 2 bytes and one of 15, longer than a view holds inline.
        let short = "ab";
        let long = "cdefghijklmnopq";
        let cases: [(ArrayRef, usize, usize); 6] = [
            (Rc::new(StringArray::from(vec![short, long])), 17 + 2 * 4, 15 + 4),
            (Rc::new(LargeStringArray::from(vec![short, long])), 17 + 2 * 8, 15 + 8),
            (
                Rc::new(BinaryArray::from(vec![short.as_bytes(), long.as_bytes()])),
                17 + 2 * 4,
                15 + 4,
            ),
            (
                Rc::new(LargeBinaryArray::from(vec![short.as_bytes(), long.as_bytes()])),
                17 + 2 * 8,
                15 + 8,
            ),
            (Rc::new(StringViewArray::from(vec![short, long])), 16 + 16 + 15, 15 + 16),
            (
                Rc::new(BinaryViewArray::from(vec![short.as_bytes(), long.as_bytes()])),
                16 + 16 + 15,
                15 + 16,
            ),
        ];
        for (array, bytes, widest) in cases {
            assert_eq!(value_bytes(array.as_ref()), bytes, "{}", array.data_type());
            assert_eq!(widest_value(array.as_ref()), widest, "{}", array.data_type());
        }
    }

    #[test]
    fn nested_and_other_layouts_are_weighed_by_their_values() {
        use teseladb_columns::array::{
            BooleanArray, DictionaryArray, FixedSizeListArray, LargeListArray, NullArray,
        };
        use teseladb_columns::datatypes::Int32Type;

        let large_lists: ArrayRef =
            Rc::new(LargeListArray::from_iter_primitive::<Int64Type, _, _>(vec![
                Some(vec![Some(1), Some(2)]),
                Some(vec![Some(3)]),
            ]));
        // Two offsets of 8 bytes and three values of 8 bytes.
        assert_eq!(value_bytes(large_lists.as_ref()), 2 * 8 + 3 * 8);

        let fixed_lists: ArrayRef =
            Rc::new(FixedSizeListArray::from_iter_primitive::<Int64Type, _, _>(
                vec![Some(vec![Some(1), Some(2)]), Some(vec![Some(3), Some(4)])],
                2,
            ));
        assert_eq!(value_bytes(fixed_lists.as_ref()), 4 * 8);

        assert_eq!(value_bytes(&NullArray::new(3)), 0);
        assert_eq!(value_bytes(&BooleanArray::from(vec![true, false, true])), 3);

        let dictionary: DictionaryArray<Int32Type> = vec!["x", "y", "x"].into_iter().collect();
        assert_eq!(value_bytes(&dictionary), 3 * super::OTHER_VALUE_BYTES);
        assert_eq!(widest_value(&dictionary), 0);
    }

    #[test]
    fn a_state_is_weighed_by_its_most_variable_field() {
        use teseladb_columns::datatypes::{DataType, Field};
        let field = |data_type: DataType| Rc::new(Field::new("s", data_type, true));
        let list = DataType::List(Rc::new(Field::new("item", DataType::Int64, true)));
        assert_eq!(
            super::state_weight(&[field(DataType::Int64), field(DataType::Utf8)]),
            StateWeight::Scalar
        );
        assert_eq!(super::state_weight(&[field(DataType::Utf8), field(list)]), StateWeight::Nested);
        assert_eq!(super::state_weight(&[field(DataType::Int64)]), StateWeight::Fixed);

        let mut taken = TakenBytes::default();
        taken.take_in(StateWeight::Fixed, &[strings()]);
        let numbers: ArrayRef = Rc::new(Int64Array::from_iter_values(0..4));
        taken.take_in(StateWeight::Scalar, &[numbers]);
        assert_eq!(taken, TakenBytes::default());
    }
}
