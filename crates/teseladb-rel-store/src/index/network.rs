//! What the classes of operators of the network addresses share.

use std::cmp::Ordering;

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_types::inet::Inet;

/// The strategies of the classes.
pub mod strategy {
    /// `&&`.
    pub const OVERLAP: u16 = 3;
    /// `=`.
    pub const EQUAL: u16 = 18;
    /// `<>`.
    pub const NOT_EQUAL: u16 = 19;
    /// `<`.
    pub const LESS: u16 = 20;
    /// `<=`.
    pub const LESS_EQUAL: u16 = 21;
    /// `>`.
    pub const GREATER: u16 = 22;
    /// `>=`.
    pub const GREATER_EQUAL: u16 = 23;
    /// `<<`.
    pub const SUB: u16 = 24;
    /// `<<=`.
    pub const SUB_EQUAL: u16 = 25;
    /// `>>`.
    pub const SUPER: u16 = 26;
    /// `>>=`.
    pub const SUPER_EQUAL: u16 = 27;
}

/// `bitncmp`: the order of the first bits of two addresses.
pub fn order(a: &Inet, b: &Inet, bits: u8) -> Ordering {
    let first = |v: &Inet| {
        let unused = u32::from(u128::BITS as u8 - bits);
        u128::from_be_bytes(v.address).checked_shr(unused).unwrap_or(0)
    };
    first(a).cmp(&first(b))
}

/// Whether two values in an order meet a strategy that compares them.
pub fn meets(strategy: u16, order: Ordering) -> SqlResult<bool> {
    Ok(match strategy {
        strategy::EQUAL => order.is_eq(),
        strategy::NOT_EQUAL => order.is_ne(),
        strategy::LESS => order.is_lt(),
        strategy::LESS_EQUAL => order.is_le(),
        strategy::GREATER => order.is_gt(),
        strategy::GREATER_EQUAL => order.is_ge(),
        _ => return Err(SqlError::internal(format!("unrecognized strategy number: {strategy}"))),
    })
}
