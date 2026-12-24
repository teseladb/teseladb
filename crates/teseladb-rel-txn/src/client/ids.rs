//! The identifier a transaction has in the ranges and its number in SQL are two faces of one: the ranges spread the
//! records by the first half and the second one is the number.

use teseladb_range::intents::TxnId;

const HALF: u32 = 64;

/// Spreads a number over 64 bits; each number has its own result (the finaliser of `splitmix64`).
fn mix(x: u64) -> u64 {
    let x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// The identifier of the transaction of a number.
pub fn txn_id(xid: u64) -> TxnId {
    TxnId((u128::from(mix(xid)) << HALF) | u128::from(xid))
}

/// The identifier under which a session holds what outlives its transactions: the `nth` it has had. It is none of a
/// number.
pub fn holder_id(session: u64, nth: u32) -> TxnId {
    let high = (!mix(session)).wrapping_add(u64::from(nth));
    TxnId((u128::from(high) << HALF) | u128::from(session))
}

/// The session of one of those.
pub fn session_of(txn: TxnId) -> Option<u64> {
    let session = txn.0 as u64;
    let nth = ((txn.0 >> HALF) as u64).wrapping_sub(!mix(session));
    (nth <= u64::from(u32::MAX)).then_some(session)
}

/// The number of a transaction of SQL; `None` for one of another kind.
pub fn xid_of(txn: TxnId) -> Option<u64> {
    let xid = txn.0 as u64;
    (xid != 0 && txn_id(xid) == txn).then_some(xid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_and_its_identifier_go_together() {
        for xid in [1, 3, 742, u64::MAX] {
            assert_eq!(xid_of(txn_id(xid)), Some(xid));
        }
        assert_eq!(xid_of(TxnId(0)), None);
        assert_eq!(xid_of(TxnId(5)), None);
        assert_ne!(txn_id(3).0 >> 120, txn_id(4).0 >> 120);
    }
}
