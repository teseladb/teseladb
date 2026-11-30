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

//! The Parquet format.
//!
//! Parquet is a columnar format: values are stored along columns instead of rows. A file is split in
//! row groups, each holding one chunk per column, and each chunk is a run of pages. The footer of the
//! file holds its metadata: the schema, and for every row group and column chunk where it lives, how it
//! is encoded and compressed and its statistics.
//!
//! The [`schema`] module gives the schema of a file, [`file::metadata`] its metadata, [`file`] the
//! reading and writing of files and [`column`] of the values of one column.
//!
//! Content-defined chunking (CDC) places the boundaries of data pages by content, so the same data in
//! two versions of a file gives the same bytes. It is enabled through [`WriterProperties`]:
//!
//! ```rust
//! # use teseladb_parquet::format::file::properties::{WriterProperties, CdcOptions};
//! let props = WriterProperties::builder()
//!     .set_content_defined_chunking(Some(CdcOptions::default()))
//!     .build();
//! ```
//!
//! [`WriterProperties`]: file::properties::WriterProperties

#[macro_use]
pub mod errors;
pub mod basic;

#[macro_use]
pub mod data_type;

use std::fmt::Debug;
use std::ops::Range;

// Keep these module declarations explicit: rustfmt does not discover modules declared by macros.
// See https://github.com/rust-lang/rustfmt/issues/3253
#[macro_use]
pub(crate) mod util;

pub use util::utf8;

pub mod arrow;
pub mod bloom_filter;
pub mod column;
mod compression;
mod encodings;

pub mod file;
pub mod record;
pub mod schema;

mod parquet_macros;
mod parquet_thrift;

/// What data is needed to read the next item from a decoder.
///
/// This is used to communicate between the decoder and the caller
/// to indicate what data is needed next, or what the result of decoding is.
#[derive(Debug)]
pub enum DecodeResult<T: Debug> {
    /// The ranges of data necessary to proceed
    NeedsData(Vec<Range<u64>>),
    /// The decoder produced an output item
    Data(T),
    /// The decoder finished processing
    Finished,
}

pub mod geospatial;
