//! The Parquet format of the archive (025 FR-062): the metadata of a file, its encodings, the statistics of its
//! row groups, its page index and its Bloom filters, and a reader and a writer that ask for byte ranges and do no
//! I/O of their own.
//!
//! What a file shares is shared within one thread: a file is read or written by the thread that holds it.
#![forbid(unsafe_code)]
#![cfg_attr(coverage, feature(coverage_attribute))]

pub mod base64;
pub mod bytes;
pub mod crypt;
pub mod format;
pub mod reader;
pub mod writer;
