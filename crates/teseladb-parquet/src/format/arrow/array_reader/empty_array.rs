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
use crate::format::errors::Result;
use std::rc::Rc;
use teseladb_columns::array::{ArrayRef, StructArray};
use teseladb_columns::data::ArrayDataBuilder;
use teseladb_columns::schema::{DataType as ArrowType, Fields};

/// Returns an [`ArrayReader`] that yields [`StructArray`] with no columns
/// but with row counts that correspond to the amount of data in the file
///
/// This is useful for when projection eliminates all columns within a collection
pub fn make_empty_array_reader(row_count: usize) -> Box<dyn ArrayReader> {
    Box::new(EmptyArrayReader::new(row_count))
}

struct EmptyArrayReader {
    data_type: ArrowType,
    remaining_rows: usize,
    need_consume_records: usize,
}

impl EmptyArrayReader {
    pub fn new(row_count: usize) -> Self {
        Self {
            data_type: ArrowType::Struct(Fields::empty()),
            remaining_rows: row_count,
            need_consume_records: 0,
        }
    }
}

impl ArrayReader for EmptyArrayReader {
    fn get_data_type(&self) -> &ArrowType {
        &self.data_type
    }

    fn read_records(&mut self, batch_size: usize) -> Result<usize> {
        let len = self.remaining_rows.min(batch_size);
        self.remaining_rows -= len;
        self.need_consume_records += len;
        Ok(len)
    }

    fn consume_batch(&mut self) -> Result<ArrayRef> {
        let data = ArrayDataBuilder::new(self.data_type.clone())
            .len(self.need_consume_records)
            .build()
            .unwrap();
        self.need_consume_records = 0;
        Ok(Rc::new(StructArray::from(data)))
    }

    fn skip_records(&mut self, num_records: usize) -> Result<usize> {
        let skipped = self.remaining_rows.min(num_records);
        self.remaining_rows -= skipped;
        Ok(skipped)
    }

    fn get_def_levels(&self) -> Option<&[i16]> {
        None
    }

    fn get_rep_levels(&self) -> Option<&[i16]> {
        None
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use teseladb_columns::array::Array;

    /// The reader of a projection without columns counts rows only: skips and reads take from the rows left,
    /// a batch is a struct of no columns with the rows read, and it has no levels.
    #[test]
    fn a_reader_without_columns_counts_rows_and_has_no_levels() {
        let mut reader = make_empty_array_reader(10);
        assert_eq!(reader.get_data_type(), &ArrowType::Struct(Fields::empty()));
        assert_eq!(reader.skip_records(3).unwrap(), 3);
        assert_eq!(reader.read_records(5).unwrap(), 5);
        assert_eq!(reader.consume_batch().unwrap().len(), 5);
        assert_eq!(reader.skip_records(10).unwrap(), 2, "only two rows were left");
        assert_eq!(reader.read_records(4).unwrap(), 0);
        assert!(reader.get_def_levels().is_none() && reader.get_rep_levels().is_none());
    }

    /// A reader that is not backed by a column of the schema has no definition level to give.
    #[test]
    #[should_panic(expected = "does not track definition levels")]
    fn a_reader_without_columns_has_no_definition_level() {
        let _ = make_empty_array_reader(1).max_def_level();
    }
}
