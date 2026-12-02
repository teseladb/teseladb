// Licensed to the Apache Software Foundation (ASF) under one
// or more contributor license agreements.  See the NOTICE file
// distributed with this work for additional information
// regarding copyright ownership.  The ASF licenses this file
// to you under the Apache License, Version 2.0 (the
// "License"); you may not use this file except in compliance
// with the License.  You may obtain a copy of the License at
//
//   http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing,
// software distributed under the License is distributed on an
// "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY
// KIND, either express or implied.  See the License for the
// specific language governing permissions and limitations
// under the License.

use crate::format::arrow::array_reader::ArrayReader;
use crate::format::arrow::record_reader::definition_levels::build_filtered_validity_bitmap;
use crate::format::errors::{ParquetError, Result};
use std::rc::Rc;
use teseladb_columns::array::{Array, ArrayRef, StructArray, builder::BooleanBufferBuilder};
use teseladb_columns::buffer::NullBuffer;
use teseladb_columns::schema::{DataType as ArrowType, DataType};

/// Implementation of struct array reader.
pub struct StructArrayReader {
    children: Vec<Box<dyn ArrayReader>>,
    data_type: ArrowType,
    struct_def_level: i16,
    struct_rep_level: i16,
    nullable: bool,
    /// When set, entries with def < threshold are excluded from child
    /// arrays. Set when this struct is inside a list (to the parent
    /// list's def_level).
    padding_threshold: Option<i16>,
}

impl StructArrayReader {
    /// Construct struct array reader.
    pub fn new(
        data_type: ArrowType,
        children: Vec<Box<dyn ArrayReader>>,
        def_level: i16,
        rep_level: i16,
        nullable: bool,
        padding_threshold: Option<i16>,
    ) -> Self {
        Self {
            data_type,
            children,
            struct_def_level: def_level,
            struct_rep_level: rep_level,
            nullable,
            padding_threshold,
        }
    }
}

impl ArrayReader for StructArrayReader {
    /// Returns data type.
    /// This must be a struct.
    fn get_data_type(&self) -> &ArrowType {
        &self.data_type
    }

    fn read_records(&mut self, batch_size: usize) -> Result<usize> {
        let mut read = None;
        for child in &mut self.children {
            let child_read = child.read_records(batch_size)?;
            match read {
                Some(expected) => {
                    if expected != child_read {
                        return Err(general_err!(
                            "StructArrayReader out of sync in read_records, expected {} read, got {}",
                            expected,
                            child_read
                        ));
                    }
                }
                None => read = Some(child_read),
            }
        }
        Ok(read.unwrap_or(0))
    }

    fn consume_batch(&mut self) -> Result<ArrayRef> {
        // Never without children: the builder makes no reader for a struct whose children are all left out.
        let children_arrays = self
            .children
            .iter_mut()
            .map(|reader| reader.consume_batch())
            .collect::<Result<Vec<_>>>()?;

        let DataType::Struct(fields) = &self.data_type else {
            return Err(general_err!(
                "Internal: StructArrayReader must have struct data type, got {:?}",
                self.data_type
            ));
        };
        let fields = fields.clone();

        let item_count = children_arrays.first().map(|a| a.len()).unwrap_or(0);

        if !children_arrays.windows(2).all(|w| w[0].len() == w[1].len()) {
            return Err(general_err!("Not all children array length are the same!"));
        }

        // Build struct null bitmap if the struct is nullable.
        // We iterate def/rep levels and select entries that correspond to
        // struct rows: skip parent-level padding (d < threshold) and
        // inner-list continuations (r > struct_rep_level).
        let nulls = if self.nullable {
            let def_levels = self.children[0]
                .get_def_levels()
                .ok_or_else(|| general_err!("child def levels are None"))?;
            let rep_levels = self.children[0].get_rep_levels();

            let mut bitmap = BooleanBufferBuilder::new(item_count);
            build_filtered_validity_bitmap(
                def_levels,
                rep_levels.map(|r| (r, self.struct_rep_level)),
                self.padding_threshold,
                self.struct_def_level,
                &mut bitmap,
            );
            if bitmap.len() != item_count {
                return Err(general_err!(
                    "Failed to decode level data for struct array: \
                     expected {} validity bits but got {}",
                    item_count,
                    bitmap.len()
                ));
            }
            Some(NullBuffer::from(bitmap))
        } else {
            None
        };

        {
            Ok(Rc::new(StructArray::try_new_with_length(
                fields,
                children_arrays,
                nulls,
                item_count,
            )?))
        }
    }

    fn skip_records(&mut self, num_records: usize) -> Result<usize> {
        let mut skipped = None;
        for child in &mut self.children {
            let child_skipped = child.skip_records(num_records)?;
            match skipped {
                Some(expected) => {
                    if expected != child_skipped {
                        return Err(general_err!(
                            "StructArrayReader out of sync, expected {} skipped, got {}",
                            expected,
                            child_skipped
                        ));
                    }
                }
                None => skipped = Some(child_skipped),
            }
        }
        Ok(skipped.unwrap_or(0))
    }

    fn get_def_levels(&self) -> Option<&[i16]> {
        // Children definition levels should describe the same
        // parent structure, so return first child's
        self.children.first()?.get_def_levels()
    }

    fn get_rep_levels(&self) -> Option<&[i16]> {
        // Children definition levels should describe the same
        // parent structure, so return first child's
        self.children.first()?.get_rep_levels()
    }

    fn max_def_level(&self) -> i16 {
        self.struct_def_level
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::format::arrow::array_reader::ListArrayReader;
    use crate::format::arrow::array_reader::test_util::make_int32_page_reader;
    use teseladb_columns::array::cast::AsArray;
    use teseladb_columns::array::{Array, ListArray};
    use teseladb_columns::buffer::Buffer;
    use teseladb_columns::datatypes::Field;
    use teseladb_columns::schema::Fields;

    #[test]
    fn test_struct_array_reader() {
        let array_reader_1 =
            make_int32_page_reader(&[4], &[0, 1, 2, 3, 1], &[0, 1, 1, 1, 1], 3, 1, None);

        let array_reader_2 =
            make_int32_page_reader(&[3], &[0, 1, 3, 1, 2], &[0, 1, 1, 1, 1], 3, 1, None);

        let struct_type = ArrowType::Struct(Fields::from(vec![
            Field::new("f1", ArrowType::Int32, true),
            Field::new("f2", ArrowType::Int32, true),
        ]));

        let mut struct_array_reader = StructArrayReader::new(
            struct_type,
            vec![array_reader_1, array_reader_2],
            1,
            1,
            true,
            None,
        );

        let struct_array = struct_array_reader.next_batch(5).unwrap();
        let struct_array = struct_array.as_struct();

        assert_eq!(5, struct_array.len());
        assert_eq!(
            vec![true, false, false, false, false],
            (0..5).map(|idx| struct_array.is_null(idx)).collect::<Vec<bool>>()
        );
        assert_eq!(Some(vec![0, 1, 2, 3, 1].as_slice()), struct_array_reader.get_def_levels());
        assert_eq!(Some(vec![0, 1, 1, 1, 1].as_slice()), struct_array_reader.get_rep_levels());
    }

    #[test]
    fn test_struct_array_reader_list() {
        use teseladb_columns::datatypes::Int32Type;
        // [
        //    {foo: [1, 2, null],
        //    {foo: []},
        //    {foo: null},
        //    null,
        // ]

        let expected_l = Rc::new(ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
            Some(vec![Some(1), Some(2), None]),
            Some(vec![]),
            None,
            None,
        ]));

        let validity = Buffer::from([0b00000111]);
        let struct_fields = vec![(
            Rc::new(Field::new("foo", expected_l.data_type().clone(), true)),
            expected_l.clone() as ArrayRef,
        )];
        let expected = StructArray::from((struct_fields, validity));

        let reader = make_int32_page_reader(
            &[1, 2],
            &[4, 4, 3, 2, 1, 0],
            &[0, 1, 1, 0, 0, 0],
            4,
            1,
            Some(3),
        );

        let list_reader =
            ListArrayReader::<i32>::new(reader, expected_l.data_type().clone(), 3, 1, true, None);

        let mut struct_reader = StructArrayReader::new(
            expected.data_type().clone(),
            vec![Box::new(list_reader)],
            1,
            0,
            true,
            None,
        );

        let actual = struct_reader.next_batch(1024).unwrap();
        let actual = actual.as_struct();
        assert_eq!(actual, &expected)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod edge_tests {
    use super::*;
    use crate::format::arrow::array_reader::test_util::make_int32_page_reader;
    use teseladb_columns::schema::{Field, Fields};

    fn struct_type() -> ArrowType {
        ArrowType::Struct(Fields::from(vec![
            Field::new("a", ArrowType::Int32, true),
            Field::new("b", ArrowType::Int32, true),
        ]))
    }

    fn column(values: &[i32], defs: &[i16]) -> Box<dyn ArrayReader> {
        make_int32_page_reader(values, defs, &[], 1, 0, None)
    }

    #[test]
    fn children_out_of_step_are_refused() {
        let mut r = StructArrayReader::new(
            struct_type(),
            vec![column(&[1, 2, 3], &[1, 1, 1]), column(&[1, 2], &[1, 1])],
            1,
            0,
            true,
            None,
        );
        let err = r.read_records(8).unwrap_err();
        assert!(err.to_string().contains("out of sync in read_records"), "{err}");

        let mut r = StructArrayReader::new(
            struct_type(),
            vec![column(&[1, 2, 3], &[1, 1, 1]), column(&[1, 2], &[1, 1])],
            1,
            0,
            true,
            None,
        );
        let err = r.skip_records(8).unwrap_err();
        assert!(err.to_string().contains("out of sync, expected 3 skipped"), "{err}");
    }

    #[test]
    fn a_struct_reports_its_definition_level() {
        let r = StructArrayReader::new(struct_type(), vec![column(&[1], &[1])], 1, 0, true, None);
        assert_eq!(r.max_def_level(), 1);
    }

    #[test]
    fn a_reader_of_another_type_is_refused() {
        let mut r =
            StructArrayReader::new(ArrowType::Int32, vec![column(&[1], &[1])], 1, 0, true, None);
        let err = r.next_batch(8).unwrap_err();
        assert!(err.to_string().contains("must have struct data type"), "{err}");
    }

    #[test]
    fn a_nullable_struct_needs_child_levels() {
        let fields =
            ArrowType::Struct(Fields::from(vec![Field::new("a", ArrowType::Int32, false)]));
        let child = make_int32_page_reader(&[1], &[0], &[], 0, 0, None);
        let mut r = StructArrayReader::new(fields, vec![child], 1, 0, true, None);
        let err = r.next_batch(8).unwrap_err();
        assert!(err.to_string().contains("child def levels are None"), "{err}");
    }

    #[test]
    fn validity_bits_must_match_the_children() {
        let fields = ArrowType::Struct(Fields::from(vec![Field::new("a", ArrowType::Int32, true)]));
        let child = make_int32_page_reader(&[1], &[0, 1], &[0, 0], 1, 1, None);
        let mut r = StructArrayReader::new(fields, vec![child], 1, 1, true, Some(1));
        let err = r.next_batch(8).unwrap_err();
        assert!(err.to_string().contains("expected 2 validity bits but got 1"), "{err}");
    }
}
