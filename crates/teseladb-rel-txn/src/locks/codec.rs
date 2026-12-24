//! The locks of a transaction as bytes, for whoever goes on with them: the end of a prepared one, or those that read for it.

use teseladb_rel_core::Oid;
use teseladb_types::{DecodeError, Decoder, Encoder};

use super::Object;

/// Puts some locks.
pub fn put(e: &mut Encoder, locks: &[(Object, u8)]) {
    e.var(locks.len() as u64);
    for (object, mode) in locks {
        match *object {
            Object::Relation { database, relation } => {
                e.u8(0).u8(*mode).u32(database.0).u32(relation.0);
            }
            Object::Advisory { database, high, low, kind } => {
                e.u8(1).u8(*mode).u32(database.0).u32(high).u32(low).u32(u32::from(kind));
            }
            // The end of a transaction is in its record.
            Object::Transaction { .. } | Object::Virtual { .. } => {
                e.u8(2).u8(*mode);
            }
        }
    }
}

/// Reads those that [`put`] left.
///
/// # Errors
///
/// They are not whole.
pub fn read(d: &mut Decoder<'_>) -> Result<Vec<(Object, u8)>, DecodeError> {
    let mut locks = Vec::new();
    for _ in 0..d.var()? {
        let offset = d.position();
        let (tag, mode) = (d.u8()?, d.u8()?);
        let object = match tag {
            0 => Object::Relation { database: Oid(d.u32()?), relation: Oid(d.u32()?) },
            1 => {
                let (database, high, low) = (Oid(d.u32()?), d.u32()?, d.u32()?);
                let kind = d.u32()?;
                let kind = u16::try_from(kind).map_err(|_| DecodeError::InvalidValue { offset })?;
                Object::Advisory { database, high, low, kind }
            }
            2 => continue,
            _ => return Err(DecodeError::InvalidValue { offset }),
        };
        locks.push((object, mode));
    }
    Ok(locks)
}
