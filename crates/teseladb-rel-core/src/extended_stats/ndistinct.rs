//! Translated from statistics/mvdistinct.c of the reference (see NOTICE): how many different values some columns have
//! together.

use crate::bytes::ByteReader;
use crate::{Datum, SqlError, SqlResult};

use super::columns;

/// What marks the bytes of these statistics.
const MAGIC: u32 = 0xA352_BFA4;
const BASIC: u32 = 1;
const HEADER: usize = 12;
/// The bytes of an item of two columns.
const LEAST_ITEM: usize = 16;

/// How many different values some columns have together.
#[derive(Clone, Debug, PartialEq)]
pub struct DistinctItem {
    /// The number.
    pub distinct: f64,
    /// The columns, and the expressions as -1, -2 and so on.
    pub columns: Vec<i16>,
}

/// The value of `pg_ndistinct`: an item for each two or more of the columns.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Distinct(pub Vec<DistinctItem>);

impl Distinct {
    /// `statext_ndistinct_serialize`.
    pub fn to_datum(&self) -> Datum {
        let mut out = Vec::new();
        for number in [MAGIC, BASIC, self.0.len() as u32] {
            out.extend(number.to_le_bytes());
        }
        for item in &self.0 {
            out.extend(item.distinct.to_le_bytes());
            out.extend((item.columns.len() as i32).to_le_bytes());
            item.columns.iter().for_each(|c| out.extend(c.to_le_bytes()));
        }
        out.into()
    }

    /// `statext_ndistinct_deserialize`.
    pub fn from_datum(value: &Datum) -> SqlResult<Distinct> {
        let bytes = value.as_bytes()?;
        let size = |least: usize| {
            let text =
                format!("invalid MVNDistinct size {} (expected at least {least})", bytes.len());
            SqlError::internal(text)
        };
        if bytes.len() < HEADER {
            return Err(size(HEADER));
        }
        let mut r = ByteReader::new(bytes);
        let (magic, kind, count) = (r.u32()?, r.u32()?, r.u32()? as usize);
        let wrong = match (magic, kind, count) {
            (MAGIC, BASIC, 0) => "invalid zero-length item array in MVNDistinct".into(),
            (MAGIC, BASIC, _) => String::new(),
            (MAGIC, ..) => format!("invalid ndistinct type {kind} (expected {BASIC})"),
            _ => format!("invalid ndistinct magic {magic:08x} (expected {MAGIC:08x})"),
        };
        if !wrong.is_empty() {
            return Err(SqlError::internal(wrong));
        }
        let least = HEADER.saturating_add(count.saturating_mul(LEAST_ITEM));
        if bytes.len() < least {
            return Err(size(least));
        }
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            let distinct = r.f64()?;
            let count = r.u32()? as usize;
            items.push(DistinctItem { distinct, columns: columns(&mut r, count)? });
        }
        Ok(Distinct(items))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_that_are_not_of_these_statistics_are_refused() {
        let good = Distinct(vec![DistinctItem { distinct: 5.0, columns: vec![1, -1] }]);
        let datum = good.to_datum();
        assert_eq!(Distinct::from_datum(&datum).unwrap(), good);
        let bytes = datum.as_bytes().unwrap();
        for end in 0..bytes.len() {
            assert!(Distinct::from_datum(&Datum::bytes(&bytes[..end])).is_err());
        }
        for place in 0..12 {
            let mut bytes = bytes.to_vec();
            bytes[place] ^= 0x81;
            assert!(Distinct::from_datum(&bytes.into()).is_err());
        }
    }
}
