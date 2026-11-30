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

//! APIs for reading parquet data.
//!
//! Provides access to file and row group readers and writers, record API, metadata, etc.
//!
//! # See Also:
//! * [`SerializedFileReader`] and [`SerializedFileWriter`] for reading / writing parquet
//! * [`metadata`]: for working with metadata such as schema
//! * [`statistics`]: for working with statistics in metadata
//!
//! [`SerializedFileReader`]: serialized_reader::SerializedFileReader
//! [`SerializedFileWriter`]: writer::SerializedFileWriter
//!
//! # Example of writing a new file
//!
//! ```rust,no_run
//! use std::{fs, path::Path, rc::Rc};
//!
//! use teseladb_parquet::format::{
//!     file::{
//!         properties::WriterProperties,
//!         writer::SerializedFileWriter,
//!     },
//!     schema::parser::parse_message_type,
//! };
//!
//! let path = Path::new("/path/to/sample.parquet");
//!
//! let message_type = "
//!   message schema {
//!     REQUIRED INT32 b;
//!   }
//! ";
//! let schema = Rc::new(parse_message_type(message_type).unwrap());
//! let file = fs::File::create(&path).unwrap();
//! let mut writer = SerializedFileWriter::new(file, schema, Default::default()).unwrap();
//! let mut row_group_writer = writer.next_row_group().unwrap();
//! while let Some(mut col_writer) = row_group_writer.next_column().unwrap() {
//!     // ... write values to a column writer
//!     col_writer.close().unwrap()
//! }
//! row_group_writer.close().unwrap();
//! writer.close().unwrap();
//!
//! let bytes = fs::read(&path).unwrap();
//! assert_eq!(&bytes[0..4], &[b'P', b'A', b'R', b'1']);
//! ```
//! # Example of reading an existing file
//!
//! ```rust,no_run
//! use teseladb_parquet::format::file::reader::{FileReader, SerializedFileReader};
//! use std::path::Path;
//! use teseladb_parquet::bytes::Bytes;
//!
//! let path = Path::new("/path/to/sample.parquet");
//! if let Ok(file) = std::fs::read(path).map(Bytes::from) {
//!     let reader = SerializedFileReader::new(file).unwrap();
//!
//!     let parquet_metadata = reader.metadata();
//!     assert_eq!(parquet_metadata.num_row_groups(), 1);
//!
//!     let row_group_reader = reader.get_row_group(0).unwrap();
//!     assert_eq!(row_group_reader.num_columns(), 1);
//! }
//! ```
//! # Example of reading multiple files
//!
//! ```rust,no_run
//! use teseladb_parquet::bytes::Bytes;
//! use teseladb_parquet::format::file::reader::{FileReader, SerializedFileReader};
//!
//! let paths = vec![
//!     "/path/to/sample.parquet/part-1.snappy.parquet",
//!     "/path/to/sample.parquet/part-2.snappy.parquet"
//! ];
//! // Create a reader for each file and add up the rows their footers count (the row iterator of the original is
//! // not brought: the node reads the files' columns as Arrow batches).
//! let rows: i64 = paths
//!     .iter()
//!     .map(|p| SerializedFileReader::new(Bytes::from(std::fs::read(p).unwrap())).unwrap())
//!     .map(|r| r.metadata().file_metadata().num_rows())
//!     .sum();
//! println!("{rows}");
//! ```
pub mod metadata;
pub mod page_index;
pub mod properties;
pub mod reader;
pub mod serialized_reader;
pub mod statistics;
pub mod writer;

/// The length of the parquet footer in bytes
pub const FOOTER_SIZE: usize = 8;

/// The most bytes one value may declare (025 FR-062): a byte array or a binary field of the metadata that
/// declares more is refused before anything is reserved for it.
pub const MAX_VALUE_BYTES: usize = 16 << 20;

/// The bytes of a page of small values (025 FR-062, contracts/archive.md): 8 MiB.
pub const SMALL_VALUES_PAGE_BYTES: usize = 8 << 20;

/// The most bytes a page may declare, compressed or not (025 FR-062): a file that declares more is refused
/// before anything is reserved for the page, and the writer refuses to write such a page.
///
/// A page of small values stays under [`SMALL_VALUES_PAGE_BYTES`]. A value cannot be cut across pages, so a page
/// also holds whole the values that pass the writer's page budget: a document of the archive may take up to
/// [`MAX_VALUE_BYTES`], and the writer cuts the values of a column with nulls by levels, which may put two such
/// values in one page (`SubBatchStrategy::Levels`). Each value takes its 4-byte length besides. Below this bound
/// every document the node stores can be archived and read back.
pub const MAX_PAGE_BYTES: usize = SMALL_VALUES_PAGE_BYTES + 2 * (MAX_VALUE_BYTES + 4);
const PARQUET_MAGIC: [u8; 4] = *b"PAR1";
