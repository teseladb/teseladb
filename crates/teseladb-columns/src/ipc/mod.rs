//! The exchange format of columns (025 FR-074): the stream of the format's specification, version 5, that the
//! clients of the Arrow media type of `POST /v1/sql` and of Flight SQL read without converting anything.
//!
//! A stream is the schema, then for each batch the dictionaries its columns use and the batch, then the end marker.
//! Each message is the continuation marker, the length of its metadata, the metadata (written with this module's
//! own encoder, [`flatbuf`]) and the body: the buffers of every array, each at a multiple of 8 bytes. Bodies are not
//! compressed.
//!
//! [`StreamWriter`] writes a stream into a byte vector; [`StreamReader`] takes bytes as they arrive and gives the
//! schema and each batch, checking every length and building each array through the full validation of
//! [`ArrayData::try_new`](crate::data::ArrayData::try_new), so damaged bytes give an error.

mod flatbuf;
mod format;
mod reader;
mod writer;

pub use reader::{StreamItem, StreamReader, schema_of_message};
pub use writer::{EncodedMessage, StreamWriter, batch_messages, schema_message};

/// The marker before every message.
pub const CONTINUATION: u32 = 0xFFFF_FFFF;
/// The marker of the end of a stream: the continuation and a length of zero.
pub const END_OF_STREAM: [u8; 8] = [0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0];
/// The media type of a stream.
pub const MEDIA_TYPE: &str = "application/vnd.apache.arrow.stream";
/// The alignment of metadata and buffers.
pub(crate) const ALIGNMENT: usize = 8;
