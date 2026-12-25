//! The native SQL on a node (025): the scheduling group its statements run in, the driver of their operators, the
//! node's queue of statements and what they count. Nothing here starts before the node's first statement (FR-083).

pub mod admission;
pub mod bi;
pub mod cursor;
pub mod driver;
pub mod flight;
pub(crate) mod flight_auth;
mod flight_engine;
pub mod flight_info;
pub mod group;
pub mod horizon;
pub mod http;
pub mod listener;
pub mod mark;
pub mod memory;
pub mod metrics;
pub mod models;
pub mod peers;
pub mod pieces;
pub mod ports;
pub mod replica;
pub mod scan;
pub mod server_files;
pub mod server_programs;
pub mod spill;
pub mod statement;
pub mod temp_files;
