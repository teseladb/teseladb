//! `int2vector` and `oidvector`: arrays of one dimension from 0 without nulls.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};

use crate::hash::layout;
use crate::support::Arg;
use crate::wire::{Message, bad_binary};

/// A vector of these values.
pub fn build<T: Into<Datum>>(element: Oid, values: Vec<T>) -> SqlResult<Datum> {
    let mut array = Array::vector(element, values.into_iter().map(|v| Some(v.into())).collect());
    (array.lengths, array.lower) = (vec![array.values.len() as i32], vec![0]);
    array.to_datum(layout(element)?)
}

/// An array of one dimension from 1 without nulls.
pub fn array<T: Into<Datum>>(element: Oid, values: Vec<T>) -> SqlResult<Datum> {
    let values = values.into_iter().map(|v| Some(v.into())).collect();
    Array::vector(element, values).to_datum(layout(element)?)
}

/// The same with nulls.
pub fn nullable(element: Oid, values: Vec<Option<Datum>>) -> SqlResult<Datum> {
    Array::vector(element, values).to_datum(layout(element)?)
}

/// Takes apart an array of any type.
pub fn open(s: &mut Session, value: &Datum) -> SqlResult<Array> {
    let element = value.as_bytes()?.get(8..12).and_then(|b| b.try_into().ok());
    let element = element.map(|b| Oid(u32::from_le_bytes(b))).ok_or_else(|| {
        SqlError::new(states::DATA_CORRUPTED, "an array does not have its header")
    })?;
    Array::from_datum(value, s.type_info(element)?.layout)
}

/// The values of a vector. An array that was changed to the type without looking at it can be of another shape, or empty,
/// which has no dimension.
pub fn values<T: for<'a> Arg<'a>>(value: &Datum, element: Oid) -> SqlResult<Vec<T>> {
    let array = Array::from_datum(value, layout(element)?)?;
    let name = if element == teseladb_rel_core::ids::pg_type::INT2OID { "int2" } else { "oid" };
    if array.element != element || array.lengths.len() != 1 || array.values.contains(&None) {
        return Err(SqlError::new(
            states::DATATYPE_MISMATCH,
            format!("array is not a valid {name}vector"),
        ));
    }
    array.values.iter().flatten().map(|v| T::read(v)).collect()
}

/// A number with its bytes in the protocol.
pub trait Wire: Into<Datum> + for<'a> Arg<'a> {
    /// Reads it.
    fn receive(m: &mut Message<'_>) -> SqlResult<Self>;
    /// Its bytes.
    fn send(self) -> Vec<u8>;
}

impl Wire for i16 {
    fn receive(m: &mut Message<'_>) -> SqlResult<Self> {
        m.i16()
    }
    fn send(self) -> Vec<u8> {
        self.to_be_bytes().to_vec()
    }
}

impl Wire for Oid {
    fn receive(m: &mut Message<'_>) -> SqlResult<Self> {
        m.u32().map(Oid)
    }
    fn send(self) -> Vec<u8> {
        self.0.to_be_bytes().to_vec()
    }
}

/// Reads a vector in the binary format of an array.
pub fn receive<T: Wire>(message: &[u8], element: Oid, name: &str) -> SqlResult<Datum> {
    let bad = || bad_binary(format!("invalid {name} data"));
    Message::whole(message, |m| {
        let (dims, nulls, of) = (m.i32()?, m.i32()?, m.u32()?);
        if dims != 1 || nulls != 0 || of != element.0 {
            return Err(bad());
        }
        let (count, lower) = (m.i32()?, m.i32()?);
        if lower != 0 || count < 0 {
            return Err(bad());
        }
        let mut values = Vec::new();
        for _ in 0..count {
            let length = usize::try_from(m.i32()?).map_err(|_| bad())?;
            values.push(Message::whole(m.take(length)?, T::receive)?);
        }
        build(element, values)
    })
}

/// Writes a vector in the binary format of an array, also when it is not a valid vector.
pub fn send<T: Wire>(value: &Datum, element: Oid) -> SqlResult<Vec<u8>> {
    let array = Array::from_datum(value, layout(element)?)?;
    let has_nulls = i32::from(array.values.contains(&None));
    let mut out = Vec::new();
    for n in [array.lengths.len() as i32, has_nulls, array.element.0 as i32] {
        out.extend_from_slice(&n.to_be_bytes());
    }
    for (length, lower) in array.lengths.iter().zip(&array.lower) {
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(&lower.to_be_bytes());
    }
    for value in &array.values {
        let Some(value) = value else {
            out.extend_from_slice(&(-1i32).to_be_bytes());
            continue;
        };
        let bytes = T::read(value)?.send();
        out.extend_from_slice(&(bytes.len() as i32).to_be_bytes());
        out.extend_from_slice(&bytes);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_core::ids::pg_type::{INT2OID, OIDOID};

    #[test]
    fn a_vector_crosses_the_protocol() {
        let vector = build(OIDOID, vec![Oid(23), Oid(25)]).unwrap();
        let sent = send::<Oid>(&vector, OIDOID).unwrap();
        assert_eq!(receive::<Oid>(&sent, OIDOID, "oidvector").unwrap(), vector);
        assert!(receive::<Oid>(&sent[..20], OIDOID, "oidvector").is_err());
        assert_eq!(values::<Oid>(&build::<Oid>(OIDOID, vec![]).unwrap(), OIDOID).unwrap(), []);
    }
    #[test]
    fn an_array_of_another_shape_is_not_a_vector_but_it_is_sent() {
        for (element, name) in [(OIDOID, "oid"), (INT2OID, "int2")] {
            let empty = Array::vector(element, vec![]);
            let empty = Array { lengths: vec![], lower: vec![], ..empty };
            let empty = empty.to_datum(layout(element).unwrap()).unwrap();
            let read = if element == OIDOID {
                values::<Oid>(&empty, element).map(|_| ())
            } else {
                values::<i16>(&empty, element).map(|_| ())
            };
            let error = read.unwrap_err();
            assert_eq!(error.code, states::DATATYPE_MISMATCH);
            assert_eq!(error.message, format!("array is not a valid {name}vector"));
        }
        let from_one = array(OIDOID, vec![Oid(7)]).unwrap();
        let sent =
            [0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 26, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 4, 0, 0, 0, 7];
        assert_eq!(send::<Oid>(&from_one, OIDOID).unwrap(), sent);
    }
}
