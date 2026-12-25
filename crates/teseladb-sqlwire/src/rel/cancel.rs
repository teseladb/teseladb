//! The key that cancels a statement from another connection (036, research.md). The first field names the session in the
//! whole cluster, so any node knows which one to send the request to; the rest is random.

use teseladb_crypto::ct;

/// The bytes of a key of version 3.2.
pub const LONG_KEY: usize = 32;
/// The bytes of a key of version 3.0.
pub const SHORT_KEY: usize = 4;
/// The most bytes a request may bring.
pub const MAX_KEY: usize = 256;
const NODE_BITS: u32 = 10;
const NUMBER_BITS: u32 = 31 - NODE_BITS;

/// What `pg_backend_pid()` gives: a number of the session on its node, and the node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BackendId(pub i32);

impl BackendId {
    /// The session `number` of a node. Both go round: the node that receives a request asks every node it may be.
    pub fn new(node: u64, number: u64) -> BackendId {
        let node = node & ((1 << NODE_BITS) - 1);
        // A number is never 0, so no identifier is.
        let number = number % ((1 << NUMBER_BITS) - 1) + 1;
        BackendId(((node << NUMBER_BITS) | number) as i32)
    }

    /// How many times the numbers of the nodes went round before that of this one. Two sessions that are there at once
    /// have the same identifier only if this tells them apart.
    pub fn round(node: u64) -> u64 {
        node >> NODE_BITS
    }

    /// Whether the session may be of this node.
    pub fn may_be_of(self, node: u64) -> bool {
        self.0 > 0 && (self.0 as u32 >> NUMBER_BITS) == (node & ((1 << NODE_BITS) - 1)) as u32
    }
}

/// The key of a connection.
#[derive(Clone, PartialEq, Eq)]
pub struct CancelKey {
    /// The session.
    pub backend: BackendId,
    /// The random bytes.
    pub secret: Vec<u8>,
}

impl std::fmt::Debug for CancelKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CancelKey({}, …)", self.backend.0)
    }
}

impl CancelKey {
    /// The key of a session: as long as its version of the protocol takes.
    pub fn new(backend: BackendId, protocol: u32, random: [u8; LONG_KEY]) -> CancelKey {
        let length = if protocol >= super::PROTOCOL_3_2 { LONG_KEY } else { SHORT_KEY };
        CancelKey { backend, secret: random[..length].to_vec() }
    }

    /// Whether a request names this key, in the same time whatever it brings.
    pub fn matches(&self, request: &CancelKey) -> bool {
        self.backend == request.backend && ct::ct_eq(&self.secret, &request.secret)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_identifier_says_its_node_and_is_positive() {
        for (node, number) in [(1, 0), (3, 7), (1023, u64::MAX), (1025, 5)] {
            let id = BackendId::new(node, number);
            assert!(id.0 > 0 && id.may_be_of(node), "{node} {number}");
            assert!(!id.may_be_of(node + 1));
            assert_eq!(BackendId::round(node), node / 1024);
        }
        assert!(!BackendId(-5).may_be_of(1));
    }

    #[test]
    fn a_key_is_long_only_for_the_version_that_takes_it() {
        let id = BackendId::new(1, 1);
        let long = CancelKey::new(id, super::super::PROTOCOL_3_2, [9; 32]);
        let short = CancelKey::new(id, super::super::PROTOCOL_3_0, [9; 32]);
        assert_eq!((long.secret.len(), short.secret.len()), (32, 4));
        assert!(long.matches(&long.clone()) && !long.matches(&short));
        assert_eq!(format!("{long:?}"), format!("CancelKey({}, …)", id.0));
    }
}
