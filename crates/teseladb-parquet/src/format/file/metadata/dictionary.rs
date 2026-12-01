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

//! Decoding a column chunk's dictionary page directly into an Arrow array,
//! independent of the row-by-row [`ArrayReader`] machinery.
//!
//! This is useful for callers that want the *set* of distinct values stored
//! in a dictionary-encoded column chunk without reading any data pages, e.g.
//! to prune a row group when the query predicate's literals are known not to
//! be in the dictionary.
//!
//! [`ArrayReader`]: crate::format::arrow::array_reader::ArrayReader

use crate::bytes::Bytes;
use crate::format::arrow::{ByteArrayDecoderPlain, OffsetBuffer};
use crate::format::basic::{Encoding, PageType, Type as PhysicalType};
use crate::format::column::page::Page;
use crate::format::compression::{CodecOptions, create_codec};
use crate::format::errors::{ParquetError, Result};
use crate::format::file::metadata::ParquetMetaData;
use crate::format::file::serialized_reader::{
    SerializedPageReaderContext, decode_page, read_page_header_len_from_bytes, verify_page_size,
};
use teseladb_columns::array::ArrayRef;
use teseladb_columns::schema::DataType as ArrowType;

/// Decodes the dictionary page of a column chunk into an [`ArrayRef`].
///
/// `buffer` must contain the entire dictionary page, byte-for-byte, i.e. the
/// range `[dictionary_page_offset, data_page_offset)` of the column chunk.
///
/// Only `BYTE_ARRAY` columns are currently supported; other physical types
/// return an error. The returned array never contains nulls: dictionary
/// pages only store the distinct non-null values, with nulls represented via
/// definition levels in the data pages.
/// The returned array has `Binary` values, regardless of the column's logical type.
///
/// Note this only decodes whatever dictionary page is present -- it does
/// **not** verify that the entire column chunk is dictionary-encoded (i.e.
/// that every value in the chunk is drawn from this dictionary). Callers
/// that need that guarantee (for example, to use the dictionary as an exact
/// membership index) must check that themselves, e.g. via
/// [`crate::format::file::metadata::ColumnChunkMetaData::page_encoding_stats_mask`].
pub(crate) fn decode_dictionary_page(
    buffer: Bytes,
    parquet_meta_data: &ParquetMetaData,
    row_group_idx: usize,
    column_idx: usize,
) -> Result<ArrayRef> {
    let column_metadata = parquet_meta_data.row_group(row_group_idx).column(column_idx);
    let column_descriptor = column_metadata.column_descr();

    if column_descriptor.physical_type() != PhysicalType::BYTE_ARRAY {
        return Err(ParquetError::General(format!(
            "decode_dictionary_page only supports BYTE_ARRAY columns, got {}",
            column_descriptor.physical_type()
        )));
    }

    // Dictionary pages are subject to the same modular encryption as data
    // pages: both the page header and the page body may be ciphertext, so
    // we must route through the same crypto-aware header/data path that
    // `SerializedPageReader` uses rather than parsing the header directly.
    let page_context = SerializedPageReaderContext { read_stats: true };

    let (consumed, header) =
        read_page_header_len_from_bytes(&page_context, buffer.as_ref(), 0, true)?;
    if header.r#type != PageType::DICTIONARY_PAGE {
        return Err(ParquetError::General(format!(
            "Expected a dictionary page, found {:?}",
            header.r#type
        )));
    }

    // `compressed_page_size` comes from the (possibly maliciously crafted)
    // file header; `verify_page_size` bounds-checks it against what we
    // actually fetched before we slice, instead of trusting it blindly.
    let remaining = (buffer.len() - consumed) as u64;
    verify_page_size(header.compressed_page_size, header.uncompressed_page_size, remaining)?;
    let compressed_size = header.compressed_page_size as usize;
    let page_buf = buffer.slice(consumed..consumed + compressed_size);
    let page_buf = page_context.decrypt_page_data(page_buf, 0, true)?;

    let mut decompressor = create_codec(column_metadata.compression(), &CodecOptions::default())?;
    let page =
        decode_page(header, page_buf, column_descriptor.physical_type(), decompressor.as_mut())?;
    let Page::DictionaryPage { buf, num_values, encoding, .. } = page else {
        return Err(ParquetError::General("Expected a dictionary page".to_string()));
    };
    let num_values = num_values as usize;

    // The dictionary page is always PLAIN-encoded, regardless of what the
    // data pages' encoding is (RLE_DICTIONARY/PLAIN_DICTIONARY only describe
    // how *data* pages reference the dictionary by index).
    if encoding != Encoding::PLAIN {
        return Err(ParquetError::General(format!(
            "Dictionary page encoding must be PLAIN, got {encoding:?}"
        )));
    }
    // The page header is outside the page's CRC: every PLAIN byte array takes at least its 4-byte
    // length, so a count its bytes cannot hold is refused before anything is reserved for it.
    if num_values > buf.len() / 4 {
        return Err(ParquetError::General(format!(
            "a dictionary page of {} bytes declares {num_values} values, more than it can hold",
            buf.len()
        )));
    }
    let mut decoder = ByteArrayDecoderPlain::new(buf, num_values, Some(num_values), false);
    let mut offsets = OffsetBuffer::<i32>::with_capacity(num_values);
    decoder.read(&mut offsets, usize::MAX)?;
    if offsets.len() != num_values {
        return Err(ParquetError::General(format!(
            "Expected {num_values} dictionary values, decoded {}",
            offsets.len()
        )));
    }

    Ok(offsets.into_array(None, ArrowType::Binary))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::format::arrow::ArrowWriter;
    use crate::format::basic::Encoding;
    use crate::format::file::metadata::ParquetMetaDataReader;
    use crate::format::file::properties::WriterProperties;
    use crate::format::file::reader::{ChunkReader, FileReader, SerializedFileReader};
    use crate::format::parquet_thrift::{ThriftCompactOutputProtocol, WriteThrift};
    use std::rc::Rc;
    use teseladb_columns::array::{Array, BinaryArray, RecordBatch, StringArray};
    use teseladb_columns::schema::{Field, Schema};

    fn write_dictionary_encoded_strings(values: &[&str]) -> Bytes {
        let schema = Rc::new(Schema::new(vec![Field::new("s", ArrowType::Utf8, false)]));
        let array = Rc::new(StringArray::from_iter_values(values.iter().copied()));
        let batch = RecordBatch::try_new(schema.clone(), vec![array]).unwrap();

        let props = WriterProperties::builder().set_dictionary_enabled(true).build();
        let mut buf = Vec::new();
        {
            let mut writer = ArrowWriter::try_new(&mut buf, schema, Some(props)).unwrap();
            writer.write(&batch).unwrap();
            writer.close().unwrap();
        }
        Bytes::from(buf)
    }

    #[test]
    fn decode_dictionary_page_round_trips_strings() {
        let distinct_values = ["alpha", "beta", "gamma"];
        // Repeat so the column is worth dictionary-encoding but the
        // dictionary itself only contains the distinct values.
        let values: Vec<&str> = distinct_values.iter().copied().cycle().take(30).collect();
        let data = write_dictionary_encoded_strings(&values);

        let reader = SerializedFileReader::new(data.clone()).unwrap();
        let metadata = reader.metadata();
        let column_metadata = metadata.row_group(0).column(0);

        assert!(
            column_metadata.dictionary_page_offset().is_some(),
            "expected the column chunk to be dictionary-encoded"
        );

        let start = column_metadata.dictionary_page_offset().unwrap() as u64;
        let end = column_metadata.data_page_offset() as u64;
        let buffer = data.get_bytes(start, (end - start) as usize).unwrap();

        let array = decode_dictionary_page(buffer, metadata, 0, 0).unwrap();
        let array = array.as_any().downcast_ref::<BinaryArray>().unwrap();
        let decoded: Vec<&[u8]> = array.iter().map(|v| v.unwrap()).collect();
        assert_eq!(decoded, distinct_values.map(str::as_bytes));
    }

    #[test]
    fn decode_dictionary_page_errors_on_truncated_buffer() {
        let distinct_values = ["alpha", "beta", "gamma"];
        let values: Vec<&str> = distinct_values.iter().copied().cycle().take(30).collect();
        let data = write_dictionary_encoded_strings(&values);

        let reader = SerializedFileReader::new(data.clone()).unwrap();
        let metadata = reader.metadata();
        let column_metadata = metadata.row_group(0).column(0);

        let start = column_metadata.dictionary_page_offset().unwrap() as u64;
        let end = column_metadata.data_page_offset() as u64;
        let buffer = data.get_bytes(start, (end - start) as usize).unwrap();

        // Simulate a truncated/malformed file: the page header's declared
        // `compressed_page_size` no longer fits in what was actually
        // fetched. This must return an error rather than panic while
        // slicing (`Bytes::slice` panics on out-of-bounds ranges).
        let truncated = buffer.slice(..buffer.len() - 1);
        let err = decode_dictionary_page(truncated, metadata, 0, 0).unwrap_err();
        assert!(matches!(err, ParquetError::EOF(_)), "unexpected error: {err}");
    }

    fn dictionary_page_with_header_change(
        data: &Bytes,
        change: impl FnOnce(&mut crate::format::file::metadata::thrift::PageHeader),
    ) -> (Bytes, ParquetMetaData) {
        let reader = SerializedFileReader::new(data.clone()).unwrap();
        let metadata = reader.metadata().clone();
        let column = metadata.row_group(0).column(0);
        let start = column.dictionary_page_offset().unwrap() as u64;
        let end = column.data_page_offset() as u64;
        let buffer = data.get_bytes(start, (end - start) as usize).unwrap();
        let context = SerializedPageReaderContext { read_stats: true };
        let (header_len, mut header) =
            read_page_header_len_from_bytes(&context, &buffer, 0, true).unwrap();
        change(&mut header);
        let mut changed = Vec::new();
        header.write_thrift(&mut ThriftCompactOutputProtocol::new(&mut changed)).unwrap();
        changed.extend_from_slice(&buffer[header_len..]);
        (Bytes::from(changed), metadata)
    }

    /// 025 FR-062: a count of values its bytes cannot hold is refused before the offsets are
    /// reserved (two billion values would be 8 GiB of offsets).
    #[test]
    fn decode_dictionary_page_refuses_a_count_its_bytes_cannot_hold_before_reserving() {
        let data = write_dictionary_encoded_strings(&["alpha", "beta", "alpha"]);
        let (buffer, metadata) = dictionary_page_with_header_change(&data, |header| {
            header.dictionary_page_header.as_mut().unwrap().num_values = i32::MAX;
        });
        let err = decode_dictionary_page(buffer, &metadata, 0, 0).unwrap_err();
        assert!(err.to_string().contains("more than it can hold"), "{err}");
    }

    #[test]
    fn decode_dictionary_page_rejects_missing_values() {
        let data = write_dictionary_encoded_strings(&["alpha", "beta", "alpha"]);
        let (buffer, metadata) = dictionary_page_with_header_change(&data, |header| {
            header.dictionary_page_header.as_mut().unwrap().num_values += 1;
        });
        let err = decode_dictionary_page(buffer, &metadata, 0, 0).unwrap_err();
        assert!(err.to_string().contains("dictionary values"), "{err}");
    }

    #[test]
    fn decode_dictionary_page_rejects_non_plain_encoding() {
        let data = write_dictionary_encoded_strings(&["alpha", "beta", "alpha"]);
        let (buffer, metadata) = dictionary_page_with_header_change(&data, |header| {
            header.dictionary_page_header.as_mut().unwrap().encoding = Encoding::RLE_DICTIONARY;
        });
        let err = decode_dictionary_page(buffer, &metadata, 0, 0).unwrap_err();
        assert!(err.to_string().contains("PLAIN"), "{err}");
    }

    #[test]
    fn decode_dictionary_page_rejects_non_byte_array() {
        let schema = Rc::new(Schema::new(vec![Field::new("i", ArrowType::Int32, false)]));
        let array = Rc::new(teseladb_columns::array::Int32Array::from(vec![1, 2, 3]));
        let batch = RecordBatch::try_new(schema.clone(), vec![array]).unwrap();
        let mut buf = Vec::new();
        {
            let mut writer = ArrowWriter::try_new(&mut buf, schema, None).unwrap();
            writer.write(&batch).unwrap();
            writer.close().unwrap();
        }
        let data = Bytes::from(buf);

        let reader = SerializedFileReader::new(data).unwrap();
        let metadata = reader.metadata();

        let err = decode_dictionary_page(Bytes::new(), metadata, 0, 0).unwrap_err();
        assert!(err.to_string().contains("BYTE_ARRAY"));
    }

    #[test]
    fn read_column_dictionary_round_trips_via_metadata_reader() {
        let distinct_values = ["alpha", "beta", "gamma"];
        let values: Vec<&str> = distinct_values.iter().copied().cycle().take(30).collect();
        let data = write_dictionary_encoded_strings(&values);

        let reader = SerializedFileReader::new(data.clone()).unwrap();
        let metadata = reader.metadata();

        let array =
            ParquetMetaDataReader::read_column_dictionary(&data, metadata, 0, 0).unwrap().unwrap();
        let array = array.as_any().downcast_ref::<BinaryArray>().unwrap();
        let decoded: Vec<&[u8]> = array.iter().map(|v| v.unwrap()).collect();
        assert_eq!(decoded, distinct_values.map(str::as_bytes));
    }

    #[test]
    fn read_column_dictionary_returns_none_without_dictionary_page() {
        use crate::format::file::metadata::ParquetMetaDataReader;

        let schema = Rc::new(Schema::new(vec![Field::new("s", ArrowType::Utf8, false)]));
        let array = Rc::new(StringArray::from_iter_values(["a", "b", "c"]));
        let batch = RecordBatch::try_new(schema.clone(), vec![array]).unwrap();

        let props = WriterProperties::builder().set_dictionary_enabled(false).build();
        let mut buf = Vec::new();
        {
            let mut writer = ArrowWriter::try_new(&mut buf, schema, Some(props)).unwrap();
            writer.write(&batch).unwrap();
            writer.close().unwrap();
        }
        let data = Bytes::from(buf);

        let reader = SerializedFileReader::new(data.clone()).unwrap();
        let metadata = reader.metadata();
        assert!(metadata.row_group(0).column(0).dictionary_page_offset().is_none());

        let result = ParquetMetaDataReader::read_column_dictionary(&data, metadata, 0, 0).unwrap();
        assert!(result.is_none());
    }
}
