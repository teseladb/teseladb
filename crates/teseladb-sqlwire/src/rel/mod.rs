//! The protocol of the relational layer (036 FR-001, FR-002): versions 3.0 and 3.2, without I/O. [`start`] takes a
//! connection to its first statement, [`frame`] cuts what the client sends into messages, [`message`] reads their fields
//! and [`out`] writes what the client receives. The statements are of `teseladb-rel-session`.

pub mod auth;
pub mod cancel;
pub mod client;
pub mod frame;
pub mod hba;
pub mod message;
pub mod out;
pub mod password;
pub mod start;

/// The version 3.0 of the protocol.
pub const PROTOCOL_3_0: u32 = 3 << 16;
/// The version 3.2, the latest.
pub const PROTOCOL_3_2: u32 = (3 << 16) | 2;
/// The most bytes of the packet that starts a connection, without its length.
pub const MAX_START: usize = 10_000;
/// The most bytes of a message that carries no data.
pub const SMALL_MESSAGE: usize = 10_000;
/// The most bytes of a message with data.
pub const LARGE_MESSAGE: usize = 0x3fff_ffff - 1;
/// The most bytes of the answer to a request of authentication.
pub const AUTH_MESSAGE: usize = 65_535;

/// The types of the messages of the client.
#[allow(missing_docs)]
pub mod tag {
    pub const BIND: u8 = b'B';
    pub const CLOSE: u8 = b'C';
    pub const DESCRIBE: u8 = b'D';
    pub const EXECUTE: u8 = b'E';
    pub const FUNCTION_CALL: u8 = b'F';
    pub const FLUSH: u8 = b'H';
    pub const PARSE: u8 = b'P';
    pub const QUERY: u8 = b'Q';
    pub const SYNC: u8 = b'S';
    pub const TERMINATE: u8 = b'X';
    pub const COPY_FAIL: u8 = b'f';
    pub const AUTH: u8 = b'p';
    pub const COPY_DONE: u8 = b'c';
    pub const COPY_DATA: u8 = b'd';
}
