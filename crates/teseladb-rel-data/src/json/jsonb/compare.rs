//! The order of the documents, whether one contains another, and their hashes.

use std::cmp::Ordering;

use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_types::collation::locale;
use teseladb_rel_types::hash::{hash_bytes, hash_bytes_extended, hash_u32_extended};
use teseladb_rel_types::numeric::{self, compare as compare_numbers};

use super::container::{ARRAY_RANK, Container, Item, OBJECT_RANK, Token, Walk};

/// `DEFAULT_COLLATION_OID`: the strings are ordered with it.
const DEFAULT_COLLATION: Oid = Oid(100);

/// The kind of a step, as the kinds of values go in order.
fn rank(token: &Option<Token<'_>>) -> u8 {
    match token {
        Some(Token::ArrayStart(..)) => ARRAY_RANK,
        Some(Token::ObjectStart(_)) => OBJECT_RANK,
        Some(Token::Key(_)) => Item::String(&[]).rank(),
        Some(Token::Item(item)) => item.rank(),
        Some(Token::ArrayEnd | Token::ObjectEnd) | None => 0,
    }
}

/// The order of two documents.
pub fn compare(s: &mut Session, a: Container<'_>, b: Container<'_>) -> SqlResult<Ordering> {
    let (mut a, mut b) = (Walk::new(a), Walk::new(b));
    loop {
        let (x, y) = (a.next(false), b.next(false));
        let order = match (&x, &y) {
            (None, None) => return Ok(Ordering::Equal),
            (Some(Token::ArrayStart(n, alone)), Some(Token::ArrayStart(m, other))) => {
                // The length counts more than being a value alone, so an empty array goes before a null.
                n.cmp(m).then(other.cmp(alone))
            }
            (Some(Token::ObjectStart(n)), Some(Token::ObjectStart(m))) => n.cmp(m),
            (Some(Token::Key(x)), Some(Token::Key(y))) => strings(s, x, y)?,
            (Some(Token::Item(x)), Some(Token::Item(y))) => match (x, y) {
                (Item::String(x), Item::String(y)) => strings(s, x, y)?,
                (Item::Numeric(_), Item::Numeric(_)) => {
                    compare_numbers(&x.numeric()?, &y.numeric()?)
                }
                (Item::Bool(x), Item::Bool(y)) => x.cmp(y),
                _ => x.rank().cmp(&y.rank()),
            },
            _ => rank(&x).cmp(&rank(&y)),
        };
        if order.is_ne() {
            return Ok(order);
        }
    }
}

fn strings(s: &mut Session, a: &[u8], b: &[u8]) -> SqlResult<Ordering> {
    if a == b {
        return Ok(Ordering::Equal);
    }
    Ok(locale(s, DEFAULT_COLLATION)?.compare(a, b))
}

/// Whether two values alone are the same.
pub fn equal_items(a: &Item<'_>, b: &Item<'_>) -> SqlResult<bool> {
    Ok(match (a, b) {
        (Item::Numeric(x), Item::Numeric(y)) => {
            x == y || compare_numbers(&a.numeric()?, &b.numeric()?).is_eq()
        }
        (Item::Container(_), _) => false,
        _ => a == b,
    })
}

/// Whether a document has all that another has.
pub fn contains(s: &mut Session, a: Container<'_>, b: Container<'_>) -> SqlResult<bool> {
    s.check_stack()?;
    if a.is_object() != b.is_object() {
        return Ok(false);
    }
    if a.is_object() {
        if a.len() < b.len() {
            return Ok(false);
        }
        for (key, wanted) in b.pairs() {
            let found = match (a.find(key), wanted) {
                (Some(Item::Container(x)), Item::Container(y)) => contains(s, x, y)?,
                (Some(x), y) => equal_items(&x, &y)?,
                (None, _) => false,
            };
            if !found {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    // An array contains a value alone, but a value alone does not contain an array.
    if a.is_scalar() && !b.is_scalar() {
        return Ok(false);
    }
    for wanted in b.elements() {
        let mut found = false;
        for item in a.elements() {
            found = match (item, wanted) {
                (Item::Container(x), Item::Container(y)) => contains(s, x, y)?,
                (x, y) => equal_items(&x, &y)?,
            };
            if found {
                break;
            }
        }
        if !found {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Adds the hash of a value alone to another.
pub fn hash_item(item: &Item<'_>, hash: u32) -> SqlResult<u32> {
    let own = match item {
        Item::String(text) => hash_bytes(text),
        Item::Numeric(_) => numeric::hash(&item.numeric()?),
        Item::Bool(true) => 2,
        Item::Bool(false) => 4,
        _ => 1,
    };
    Ok(hash.rotate_left(1) ^ own)
}

/// The same with a seed, in 64 bits.
pub(super) fn hash_item_extended(item: &Item<'_>, hash: u64, seed: u64) -> SqlResult<u64> {
    let own = match item {
        Item::String(text) => hash_bytes_extended(text, seed),
        Item::Numeric(_) => numeric::hash_extended(&item.numeric()?, seed),
        Item::Bool(v) if seed != 0 => hash_u32_extended(u32::from(*v), seed),
        Item::Bool(true) => 2,
        Item::Bool(false) => 4,
        _ => seed.wrapping_add(1),
    };
    // Each half turns on its own, so that the low one is the hash without a seed.
    let turned = ((hash << 1) & 0xffff_fffe_ffff_fffe) | ((hash >> 31) & 0x1_0000_0001);
    Ok(turned ^ own)
}
