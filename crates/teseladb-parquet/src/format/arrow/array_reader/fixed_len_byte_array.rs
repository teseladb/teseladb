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

use crate::bytes::Bytes;
use crate::format::arrow::array_reader::{ArrayReader, read_records, skip_records};
use crate::format::arrow::buffer::bit_util::{iter_set_bits_rev, sign_extend_be};
use crate::format::arrow::buffer::offset_buffer::OffsetBuffer;
use crate::format::arrow::decoder::{DeltaByteArrayDecoder, DictIndexDecoder};
use crate::format::arrow::record_reader::GenericRecordReader;
use crate::format::arrow::record_reader::buffer::ValuesBuffer;
use crate::format::arrow::schema::parquet_to_arrow_field;
use crate::format::basic::{Encoding, Type};
use crate::format::column::page::PageIterator;
use crate::format::column::reader::decoder::{
    ColumnValueDecoder, normalize_fixed_len_byte_array_payload,
};
use crate::format::errors::{ParquetError, Result};
use crate::format::schema::types::ColumnDescPtr;
use std::ops::Range;
use std::rc::Rc;
use teseladb_columns::array::{
    ArrayRef, Decimal32Array, Decimal64Array, Decimal128Array, Decimal256Array,
    FixedSizeBinaryArray, IntervalDayTimeArray, IntervalYearMonthArray, OffsetSizeTrait,
};
use teseladb_columns::buffer::{Buffer, IntervalDayTime, i256};
use teseladb_columns::data::ArrayDataBuilder;
use teseladb_columns::schema::{DataType as ArrowType, IntervalUnit};

/// Returns an [`ArrayReader`] that decodes the provided fixed length byte array column
pub fn make_fixed_len_byte_array_reader(
    pages: Box<dyn PageIterator>,
    column_desc: ColumnDescPtr,
    arrow_type: Option<ArrowType>,
    batch_size: usize,
    padding_threshold: Option<i16>,
) -> Result<Box<dyn ArrayReader>> {
    // Check if Arrow type is specified, else create it from Parquet type
    let data_type = match arrow_type {
        Some(t) => t,
        None => parquet_to_arrow_field(column_desc.as_ref())?.data_type().clone(),
    };

    let byte_length = match column_desc.physical_type() {
        Type::FIXED_LEN_BYTE_ARRAY => column_desc.type_length() as usize,
        t => {
            return Err(general_err!(
                "invalid physical type for fixed length byte array reader - {}",
                t
            ));
        }
    };
    match &data_type {
        ArrowType::FixedSizeBinary(_) => {}
        ArrowType::Decimal32(_, _) => {
            if byte_length > 4 {
                return Err(general_err!(
                    "decimal 32 type too large, must be less then 4 bytes, got {}",
                    byte_length
                ));
            }
        }
        ArrowType::Decimal64(_, _) => {
            if byte_length > 8 {
                return Err(general_err!(
                    "decimal 64 type too large, must be less then 8 bytes, got {}",
                    byte_length
                ));
            }
        }
        ArrowType::Decimal128(_, _) => {
            if byte_length > 16 {
                return Err(general_err!(
                    "decimal 128 type too large, must be less than 16 bytes, got {}",
                    byte_length
                ));
            }
        }
        ArrowType::Decimal256(_, _) => {
            if byte_length > 32 {
                return Err(general_err!(
                    "decimal 256 type too large, must be less than 32 bytes, got {}",
                    byte_length
                ));
            }
        }
        ArrowType::Interval(_) => {
            if byte_length != 12 {
                // https://github.com/apache/parquet-format/blob/master/LogicalTypes.md#interval
                return Err(general_err!(
                    "interval type must consist of 12 bytes got {}",
                    byte_length
                ));
            }
        }
        _ => {
            return Err(general_err!(
                "invalid data type for fixed length byte array reader - {}",
                data_type
            ));
        }
    }

    Ok(Box::new(FixedLenByteArrayReader::new(
        pages,
        column_desc,
        data_type,
        byte_length,
        batch_size,
        padding_threshold,
    )))
}

struct FixedLenByteArrayReader {
    data_type: ArrowType,
    byte_length: usize,
    pages: Box<dyn PageIterator>,
    def_levels_buffer: Option<Vec<i16>>,
    rep_levels_buffer: Option<Vec<i16>>,
    record_reader: GenericRecordReader<FixedLenByteArrayBuffer, ValueDecoder>,
}

impl FixedLenByteArrayReader {
    fn new(
        pages: Box<dyn PageIterator>,
        column_desc: ColumnDescPtr,
        data_type: ArrowType,
        byte_length: usize,
        batch_size: usize,
        padding_threshold: Option<i16>,
    ) -> Self {
        let mut record_reader = GenericRecordReader::new(column_desc, batch_size);
        if let Some(threshold) = padding_threshold {
            record_reader.set_padding_threshold(threshold);
        }
        Self {
            data_type,
            byte_length,
            pages,
            def_levels_buffer: None,
            rep_levels_buffer: None,
            record_reader,
        }
    }
}

impl ArrayReader for FixedLenByteArrayReader {
    fn get_data_type(&self) -> &ArrowType {
        &self.data_type
    }

    fn read_records(&mut self, batch_size: usize) -> Result<usize> {
        read_records(&mut self.record_reader, self.pages.as_mut(), batch_size)
    }

    fn consume_batch(&mut self) -> Result<ArrayRef> {
        let len = self.record_reader.values_written();

        let record_data = self.record_reader.consume_record_data();
        debug_assert_eq!(
            record_data.buffer.len(),
            len * self.byte_length,
            "fixed-len byte array buffer size mismatch: {} bytes for {} elements of size {}",
            record_data.buffer.len(),
            len,
            self.byte_length,
        );
        let null_bit_buffer = self.record_reader.consume_compact_bitmap();

        let array_data = ArrayDataBuilder::new(ArrowType::FixedSizeBinary(self.byte_length as i32))
            .len(len)
            .add_buffer(Buffer::from_vec(record_data.buffer))
            .null_bit_buffer(null_bit_buffer);

        let binary = FixedSizeBinaryArray::from(array_data.build()?);

        // TODO: An improvement might be to do this conversion on read
        // Note the conversions below apply to all elements regardless of null slots as the
        // conversion lambdas are all infallible. This improves performance by avoiding a branch in
        // the inner loop (see docs for `PrimitiveArray::from_unary`).
        let array: ArrayRef = match &self.data_type {
            ArrowType::Decimal32(p, s) => {
                let f = |b: &[u8]| i32::from_be_bytes(sign_extend_be(b));
                Rc::new(Decimal32Array::from_unary(&binary, f).with_precision_and_scale(*p, *s)?)
                    as ArrayRef
            }
            ArrowType::Decimal64(p, s) => {
                let f = |b: &[u8]| i64::from_be_bytes(sign_extend_be(b));
                Rc::new(Decimal64Array::from_unary(&binary, f).with_precision_and_scale(*p, *s)?)
                    as ArrayRef
            }
            ArrowType::Decimal128(p, s) => {
                let f = |b: &[u8]| i128::from_be_bytes(sign_extend_be(b));
                Rc::new(Decimal128Array::from_unary(&binary, f).with_precision_and_scale(*p, *s)?)
                    as ArrayRef
            }
            ArrowType::Decimal256(p, s) => {
                let f = |b: &[u8]| i256::from_be_bytes(sign_extend_be(b));
                Rc::new(Decimal256Array::from_unary(&binary, f).with_precision_and_scale(*p, *s)?)
                    as ArrayRef
            }
            ArrowType::Interval(unit) => {
                // An interval is stored as 3x 32-bit unsigned integers storing months, days,
                // and milliseconds
                match unit {
                    IntervalUnit::YearMonth => {
                        let f = |b: &[u8]| i32::from_le_bytes(b[0..4].try_into().unwrap());
                        Rc::new(IntervalYearMonthArray::from_unary(&binary, f)) as ArrayRef
                    }
                    IntervalUnit::DayTime => {
                        let f = |b: &[u8]| {
                            IntervalDayTime::new(
                                i32::from_le_bytes(b[4..8].try_into().unwrap()),
                                i32::from_le_bytes(b[8..12].try_into().unwrap()),
                            )
                        };
                        Rc::new(IntervalDayTimeArray::from_unary(&binary, f)) as ArrayRef
                    }
                    IntervalUnit::MonthDayNano => {
                        return Err(nyi_err!("MonthDayNano intervals not supported"));
                    }
                }
            }
            _ => Rc::new(binary) as ArrayRef,
        };

        self.def_levels_buffer = self.record_reader.consume_def_levels();
        self.rep_levels_buffer = self.record_reader.consume_rep_levels();
        self.record_reader.reset();

        Ok(array)
    }

    fn skip_records(&mut self, num_records: usize) -> Result<usize> {
        skip_records(&mut self.record_reader, self.pages.as_mut(), num_records)
    }

    fn get_def_levels(&self) -> Option<&[i16]> {
        self.def_levels_buffer.as_deref()
    }

    fn get_rep_levels(&self) -> Option<&[i16]> {
        self.rep_levels_buffer.as_deref()
    }

    fn max_def_level(&self) -> i16 {
        self.record_reader.max_def_level()
    }
}

#[derive(Default)]
pub(super) struct FixedLenByteArrayBuffer {
    buffer: Vec<u8>,
    /// The length of each element in bytes
    byte_length: Option<usize>,
    /// Preserved value-count hint used to allocate `buffer` once `byte_length`
    /// becomes known on the first decode.
    values_capacity: Option<usize>,
}

#[inline]
fn move_values<F>(
    buffer: &mut Vec<u8>,
    byte_length: usize,
    values_range: Range<usize>,
    valid_mask: &[u8],
    mut op: F,
) where
    F: FnMut(&mut Vec<u8>, usize, usize, usize),
{
    for (value_pos, level_pos) in values_range.rev().zip(iter_set_bits_rev(valid_mask)) {
        debug_assert!(level_pos >= value_pos);
        if level_pos <= value_pos {
            break;
        }

        let level_pos_bytes = level_pos * byte_length;
        let value_pos_bytes = value_pos * byte_length;

        op(buffer, level_pos_bytes, value_pos_bytes, byte_length)
    }
}

impl ValuesBuffer for FixedLenByteArrayBuffer {
    fn with_capacity(capacity: usize) -> Self {
        // `byte_length` is not known initially, so preserve the value-count
        // hint so the first decode can allocate the initial byte capacity.
        Self { buffer: Vec::new(), byte_length: None, values_capacity: Some(capacity) }
    }

    fn reserve_exact(&mut self, additional: usize) {
        match self.byte_length {
            Some(byte_length) => self.buffer.reserve_exact(additional.saturating_mul(byte_length)),
            None => {
                let capacity = self.values_capacity.get_or_insert(0);
                *capacity = (*capacity).max(additional);
            }
        }
    }

    fn pad_nulls(
        &mut self,
        read_offset: usize,
        values_read: usize,
        levels_read: usize,
        valid_mask: &[u8],
    ) -> Result<()> {
        let byte_length = self.byte_length.unwrap_or_default();

        if self.buffer.len() != (read_offset + values_read) * byte_length {
            return Err(general_err!(
                "found inconsistent buffer length while padding nulls: expected {} bytes, got {}",
                (read_offset + values_read) * byte_length,
                self.buffer.len()
            ));
        }
        self.buffer.resize((read_offset + levels_read) * byte_length, 0);

        let values_range = read_offset..read_offset + values_read;
        // Move the bytes from value_pos to level_pos. For values of `byte_length` <= 4,
        // the simple loop is preferred as the compiler can eliminate the loop via unrolling.
        // For `byte_length > 4`, we instead copy from non-overlapping slices. This allows
        // the loop to be vectorized, yielding much better performance.
        const VEC_CUTOFF: usize = 4;
        if byte_length > VEC_CUTOFF {
            let op = |buffer: &mut Vec<u8>, level_pos_bytes, value_pos_bytes, byte_length| {
                let split = buffer.split_at_mut(level_pos_bytes);
                let dst = &mut split.1[..byte_length];
                let src = &split.0[value_pos_bytes..value_pos_bytes + byte_length];
                dst.copy_from_slice(src);
            };
            move_values(&mut self.buffer, byte_length, values_range, valid_mask, op);
        } else {
            let op = |buffer: &mut Vec<u8>, level_pos_bytes, value_pos_bytes, byte_length| {
                for i in 0..byte_length {
                    buffer[level_pos_bytes + i] = buffer[value_pos_bytes + i]
                }
            };
            move_values(&mut self.buffer, byte_length, values_range, valid_mask, op);
        }
        Ok(())
    }
}

pub(super) struct ValueDecoder {
    byte_length: usize,
    dict_page: Option<Bytes>,
    decoder: Option<Decoder>,
}

impl ValueDecoder {
    pub(super) fn read_offsets<I: OffsetSizeTrait>(
        &mut self,
        out: &mut OffsetBuffer<I>,
        num_values: usize,
    ) -> Result<usize> {
        let start = out.values.len();
        let read = self.read_values(&mut out.values, num_values)?;
        out.offsets.reserve(read);
        for value in 1..=read {
            out.offsets.push(
                I::from_usize(start + value * self.byte_length)
                    .ok_or_else(|| general_err!("index overflow decoding fixed byte array"))?,
            );
        }
        Ok(read)
    }

    fn read_values(&mut self, out: &mut Vec<u8>, num_values: usize) -> Result<usize> {
        if self.byte_length == 0 {
            return Ok(num_values);
        }

        match self.decoder.as_mut().unwrap() {
            Decoder::Plain { offset, buf } => {
                let to_read =
                    (num_values * self.byte_length).min(buf.len() - *offset) / self.byte_length;
                let end_offset = *offset + to_read * self.byte_length;
                out.extend_from_slice(&buf.as_ref()[*offset..end_offset]);
                *offset = end_offset;
                Ok(to_read)
            }
            Decoder::Dict { decoder } => {
                let dict = self.dict_page.as_ref().unwrap();
                if dict.is_empty() {
                    return Ok(0);
                }

                decoder.read(num_values, |keys| {
                    out.reserve(keys.len() * self.byte_length);
                    for key in keys {
                        let offset = *key as usize * self.byte_length;
                        out.extend_from_slice(&dict.as_ref()[offset..offset + self.byte_length]);
                    }
                    Ok(())
                })
            }
            Decoder::Delta { decoder } => {
                let to_read = num_values.min(decoder.remaining());
                out.reserve(to_read * self.byte_length);

                decoder.read(to_read, |slice| {
                    if slice.len() != self.byte_length {
                        return Err(general_err!(
                            "encountered array with incorrect length, got {} expected {}",
                            slice.len(),
                            self.byte_length
                        ));
                    }
                    out.extend_from_slice(slice);
                    Ok(())
                })
            }
            Decoder::ByteStreamSplit { buf, offset } => {
                let total_values = buf.len() / self.byte_length;
                let to_read = num_values.min(total_values - *offset);
                read_byte_stream_split(out, buf, *offset, to_read, self.byte_length);
                *offset += to_read;
                Ok(to_read)
            }
        }
    }
}

impl ColumnValueDecoder for ValueDecoder {
    type Buffer = FixedLenByteArrayBuffer;

    fn new(col: &ColumnDescPtr) -> Self {
        Self { byte_length: col.type_length() as usize, dict_page: None, decoder: None }
    }

    fn set_dict(
        &mut self,
        buf: Bytes,
        num_values: u32,
        encoding: Encoding,
        _is_sorted: bool,
    ) -> Result<()> {
        if !matches!(
            encoding,
            Encoding::PLAIN | Encoding::RLE_DICTIONARY | Encoding::PLAIN_DICTIONARY
        ) {
            return Err(nyi_err!("Invalid/Unsupported encoding type for dictionary: {}", encoding));
        }
        let buf = normalize_fixed_len_byte_array_payload(
            buf,
            num_values as usize,
            self.byte_length,
            "dictionary page",
        )?;

        self.dict_page = Some(buf);
        Ok(())
    }

    fn set_data(
        &mut self,
        encoding: Encoding,
        data: Bytes,
        num_levels: usize,
        num_values: Option<usize>,
    ) -> Result<()> {
        self.decoder = Some(match encoding {
            Encoding::PLAIN => Decoder::Plain { buf: data, offset: 0 },
            Encoding::RLE_DICTIONARY | Encoding::PLAIN_DICTIONARY => {
                Decoder::Dict { decoder: DictIndexDecoder::new(data, num_levels, num_values)? }
            }
            Encoding::DELTA_BYTE_ARRAY => {
                Decoder::Delta { decoder: DeltaByteArrayDecoder::new(data)? }
            }
            Encoding::BYTE_STREAM_SPLIT => Decoder::ByteStreamSplit { buf: data, offset: 0 },
            _ => {
                return Err(general_err!(
                    "unsupported encoding for fixed length byte array: {}",
                    encoding
                ));
            }
        });
        Ok(())
    }

    fn read(&mut self, out: &mut Self::Buffer, num_values: usize) -> Result<usize> {
        match out.byte_length {
            Some(x) => assert_eq!(x, self.byte_length),
            None => {
                out.byte_length = Some(self.byte_length);
                if out.buffer.is_empty()
                    && let Some(values_capacity) = out.values_capacity.take()
                {
                    // now that the byte length per output element is known,
                    // allocate the actual needed space.
                    let byte_capacity = values_capacity.saturating_mul(self.byte_length);
                    out.buffer = Vec::with_capacity(byte_capacity);
                }
            }
        }

        self.read_values(&mut out.buffer, num_values)
    }

    fn skip_values(&mut self, num_values: usize) -> Result<usize> {
        if self.byte_length == 0 {
            return Ok(num_values);
        }

        match self.decoder.as_mut().unwrap() {
            Decoder::Plain { offset, buf } => {
                let to_read = num_values.min((buf.len() - *offset) / self.byte_length);
                *offset += to_read * self.byte_length;
                Ok(to_read)
            }
            Decoder::Dict { decoder } => decoder.skip(num_values),
            Decoder::Delta { decoder } => decoder.skip(num_values),
            Decoder::ByteStreamSplit { offset, buf } => {
                let total_values = buf.len() / self.byte_length;
                let to_read = num_values.min(total_values - *offset);
                *offset += to_read;
                Ok(to_read)
            }
        }
    }
}

// `src` is an array laid out like a NxM matrix where N == `data_width` and
// M == total_values_in_src. Each "row" of the matrix is a stream of bytes, with stream `i`
// containing the `ith` byte for each value. Each "column" is a single value.
// This will reassemble `num_values` values by reading columns of the matrix starting at
// `offset`. Values will be appended to `dst`.
fn read_byte_stream_split(
    dst: &mut Vec<u8>,
    src: &Bytes,
    offset: usize,
    num_values: usize,
    data_width: usize,
) {
    let stride = src.len() / data_width;
    let idx = dst.len();
    dst.resize(idx + num_values * data_width, 0u8);
    let dst_slc = &mut dst[idx..idx + num_values * data_width];
    for j in 0..data_width {
        let src_slc = &src[offset + j * stride..offset + j * stride + num_values];
        for i in 0..num_values {
            dst_slc[i * data_width + j] = src_slc[i];
        }
    }
}

enum Decoder {
    Plain { buf: Bytes, offset: usize },
    Dict { decoder: DictIndexDecoder },
    Delta { decoder: DeltaByteArrayDecoder },
    ByteStreamSplit { buf: Bytes, offset: usize },
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::bytes::Bytes;
    use crate::format::arrow::ArrowWriter;
    use crate::format::arrow::arrow_reader::ParquetRecordBatchReader;
    use std::rc::Rc;
    use teseladb_columns::array::{Array, ListArray};
    use teseladb_columns::array::{Decimal256Array, RecordBatch};
    use teseladb_columns::datatypes::Field;
    use teseladb_columns::error::Result as ArrowResult;

    #[test]
    fn test_pending_reservation_tracks_max_capacity() {
        let mut buffer = FixedLenByteArrayBuffer::with_capacity(0);

        buffer.reserve_exact(8);
        buffer.reserve_exact(4);
        assert_eq!(buffer.values_capacity, Some(8));

        buffer.reserve_exact(12);
        assert_eq!(buffer.values_capacity, Some(12));
    }

    #[test]
    fn test_decimal_list() {
        let decimals = Decimal256Array::from_iter_values(
            [1, 2, 3, 4, 5, 6, 7, 8].into_iter().map(i256::from_i128),
        );

        // [[], [1], [2, 3], null, [4], null, [6, 7, 8]]
        let data = ArrayDataBuilder::new(ArrowType::List(Rc::new(Field::new_list_field(
            decimals.data_type().clone(),
            false,
        ))))
        .len(7)
        .add_buffer(Buffer::from_iter([0_i32, 0, 1, 3, 3, 4, 5, 8]))
        .null_bit_buffer(Some(Buffer::from(&[0b01010111])))
        .child_data(vec![decimals.into_data()])
        .build()
        .unwrap();

        let written =
            RecordBatch::try_from_iter([("list", Rc::new(ListArray::from(data)) as ArrayRef)])
                .unwrap();

        let mut buffer = Vec::with_capacity(1024);
        let mut writer = ArrowWriter::try_new(&mut buffer, written.schema(), None).unwrap();
        writer.write(&written).unwrap();
        writer.close().unwrap();

        let read = ParquetRecordBatchReader::try_new(Bytes::from(buffer), 3)
            .unwrap()
            .collect::<ArrowResult<Vec<_>>>()
            .unwrap();

        assert_eq!(&written.slice(0, 3), &read[0]);
        assert_eq!(&written.slice(3, 3), &read[1]);
        assert_eq!(&written.slice(6, 1), &read[2]);
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod edge_tests {
    use super::*;
    use crate::format::arrow::array_reader::test_util::{EmptyPageIterator, encode_byte_array};
    use crate::format::basic::Encoding;
    use crate::format::column::reader::decoder::ColumnValueDecoder;
    use crate::format::data_type::{ByteArray, FixedLenByteArray, FixedLenByteArrayType};
    use crate::format::schema::types::{ColumnDescriptor, ColumnPath, Type as SchemaType};
    use crate::format::util::InMemoryPageIterator;
    use crate::format::util::test_common::page_util::{DataPageBuilder, DataPageBuilderImpl};
    use teseladb_columns::array::{Array, Decimal32Array, Decimal64Array};

    fn flba_column(length: i32, max_def_level: i16) -> ColumnDescPtr {
        let t = SchemaType::primitive_type_builder("c", Type::FIXED_LEN_BYTE_ARRAY)
            .with_length(length)
            .build()
            .unwrap();
        Rc::new(ColumnDescriptor::new(Rc::new(t), max_def_level, 0, ColumnPath::new(vec![])))
    }

    fn reader_error(length: i32, arrow_type: ArrowType) -> String {
        match make_fixed_len_byte_array_reader(
            Box::<EmptyPageIterator>::default(),
            flba_column(length, 0),
            Some(arrow_type),
            8,
            None,
        ) {
            Ok(_) => panic!("a reader of {length} bytes was made"),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn decimals_wider_than_their_type_are_refused() {
        assert!(reader_error(5, ArrowType::Decimal32(9, 0)).contains("decimal 32 type too large"));
        assert!(reader_error(9, ArrowType::Decimal64(18, 0)).contains("decimal 64 type too large"));
        assert!(
            reader_error(17, ArrowType::Decimal128(38, 0)).contains("decimal 128 type too large")
        );
        assert!(
            reader_error(33, ArrowType::Decimal256(76, 0)).contains("decimal 256 type too large")
        );
        assert!(
            reader_error(11, ArrowType::Interval(IntervalUnit::DayTime))
                .contains("interval type must consist of 12 bytes")
        );
    }

    fn read_decimals(length: i32, arrow_type: ArrowType, values: &[Vec<u8>]) -> ArrayRef {
        let desc = flba_column(length, 1);
        let values: Vec<FixedLenByteArray> = values.iter().cloned().map(Into::into).collect();
        let mut pb = DataPageBuilderImpl::new(desc.clone(), values.len() as u32 + 1, true);
        let mut def_levels = vec![1; values.len()];
        def_levels.push(0);
        pb.add_def_levels(1, &def_levels);
        pb.add_values::<FixedLenByteArrayType>(Encoding::PLAIN, &values);
        let pages = InMemoryPageIterator::new(vec![vec![pb.consume()]]);
        let mut reader =
            make_fixed_len_byte_array_reader(Box::new(pages), desc, Some(arrow_type), 8, None)
                .unwrap();
        assert_eq!(reader.max_def_level(), 1);
        reader.next_batch(8).unwrap()
    }

    #[test]
    fn narrow_decimals_are_sign_extended() {
        let a =
            read_decimals(3, ArrowType::Decimal32(6, 1), &[vec![0xff, 0xff, 0xfe], vec![0, 1, 0]]);
        let a = a.as_any().downcast_ref::<Decimal32Array>().unwrap();
        assert_eq!(a.value(0), -2);
        assert_eq!(a.value(1), 256);
        assert!(a.is_null(2));

        let b =
            read_decimals(6, ArrowType::Decimal64(14, 2), &[vec![0xff; 6], vec![0, 0, 0, 0, 1, 0]]);
        let b = b.as_any().downcast_ref::<Decimal64Array>().unwrap();
        assert_eq!(b.value(0), -1);
        assert_eq!(b.value(1), 256);
        assert!(b.is_null(2));
    }

    #[test]
    fn padding_nulls_checks_the_buffer_length() {
        let mut buffer = FixedLenByteArrayBuffer {
            buffer: vec![1, 2, 3],
            byte_length: Some(2),
            values_capacity: None,
        };
        let err = buffer.pad_nulls(0, 1, 2, &[0b11]).unwrap_err();
        assert!(err.to_string().contains("inconsistent buffer length"), "{err}");
    }

    #[test]
    fn values_of_no_bytes_are_counted_without_reading() {
        let mut decoder = ValueDecoder { byte_length: 0, dict_page: None, decoder: None };
        let mut out = FixedLenByteArrayBuffer::default();
        assert_eq!(decoder.read(&mut out, 5).unwrap(), 5);
        assert_eq!(decoder.skip_values(4).unwrap(), 4);
        assert!(out.buffer.is_empty());
    }

    #[test]
    fn a_buffer_that_already_holds_bytes_keeps_them() {
        let mut decoder = ValueDecoder::new(&flba_column(2, 0));
        decoder.set_data(Encoding::PLAIN, Bytes::from(vec![1, 2, 3, 4]), 2, None).unwrap();
        let mut out = FixedLenByteArrayBuffer {
            buffer: vec![9, 9],
            byte_length: None,
            values_capacity: Some(4),
        };
        assert_eq!(decoder.read(&mut out, 2).unwrap(), 2);
        assert_eq!(out.buffer, vec![9, 9, 1, 2, 3, 4]);
        assert_eq!(out.values_capacity, Some(4));
    }

    #[test]
    fn a_dictionary_in_an_unsupported_encoding_is_refused() {
        let mut decoder = ValueDecoder::new(&flba_column(2, 0));
        let err = decoder
            .set_dict(Bytes::from(vec![1, 2]), 1, Encoding::DELTA_BINARY_PACKED, false)
            .unwrap_err();
        assert!(err.to_string().contains("Unsupported encoding type for dictionary"), "{err}");
    }

    #[test]
    fn a_delta_value_of_the_wrong_width_is_refused() {
        let data = encode_byte_array(
            Encoding::DELTA_BYTE_ARRAY,
            &[ByteArray::from(vec![1u8, 2]), ByteArray::from(vec![3u8, 4, 5])],
        );
        let mut decoder = ValueDecoder::new(&flba_column(2, 0));
        decoder.set_data(Encoding::DELTA_BYTE_ARRAY, data, 2, None).unwrap();
        let mut out = FixedLenByteArrayBuffer::default();
        let err = decoder.read(&mut out, 2).unwrap_err();
        assert!(err.to_string().contains("incorrect length, got 3 expected 2"), "{err}");
    }
}
