//! Cancellation (025 FR-025, FR-069): each connection gets a key of 64 random bits, sent in `BackendKeyData`. A
//! client cancels the statement of a connection by opening another one and sending that key; the node compares it
//! in constant time and cuts the statement as a `killOp` does. The bits come from the server, which has the
//! generator: this crate holds no randomness.

use teseladb_crypto::ct;

use crate::messages::Backend;

/// The key of a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CancelKey {
    /// The first field of `BackendKeyData`.
    pub process_id: i32,
    /// The second field.
    pub secret_key: i32,
}

impl CancelKey {
    /// The key made of 64 random bits.
    pub fn from_random(bits: u64) -> CancelKey {
        let bytes = bits.to_be_bytes();
        CancelKey {
            process_id: i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            secret_key: i32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        }
    }

    /// Whether a cancellation names this key, compared in constant time: how much of a wrong key is right says
    /// nothing through the time it takes.
    pub fn matches(&self, process_id: i32, secret_key: i32) -> bool {
        let mut mine = [0u8; 8];
        mine[..4].copy_from_slice(&self.process_id.to_be_bytes());
        mine[4..].copy_from_slice(&self.secret_key.to_be_bytes());
        let mut theirs = [0u8; 8];
        theirs[..4].copy_from_slice(&process_id.to_be_bytes());
        theirs[4..].copy_from_slice(&secret_key.to_be_bytes());
        ct::ct_eq(&mine, &theirs)
    }

    /// The message that gives the key to the client.
    pub fn backend_key_data(&self) -> Backend {
        Backend::BackendKeyData { process_id: self.process_id, secret_key: self.secret_key }
    }
}
