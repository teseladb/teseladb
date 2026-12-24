//! Translated from statistics/dependencies.c of the reference (see NOTICE): how much the value of a column depends on those
//! of others.

use crate::bytes::ByteReader;
use crate::{Datum, SqlError, SqlResult};

use super::columns;

/// What marks the bytes of these statistics.
const MAGIC: u32 = 0xB454_9A2C;
const BASIC: u32 = 1;
const HEADER: usize = 12;
/// The bytes of a dependency on one column.
const LEAST_ITEM: usize = 14;

/// How much a column depends on others.
#[derive(Clone, Debug, PartialEq)]
pub struct Dependency {
    /// The part of the rows where the value of the column is the only one for those of the others.
    pub degree: f64,
    /// The other columns and, at the end, the one that depends on them.
    pub columns: Vec<i16>,
}

/// The value of `pg_dependencies`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dependencies(pub Vec<Dependency>);

impl Dependencies {
    /// `statext_dependencies_serialize`.
    pub fn to_datum(&self) -> Datum {
        let mut out = Vec::new();
        for number in [MAGIC, BASIC, self.0.len() as u32] {
            out.extend(number.to_le_bytes());
        }
        for dependency in &self.0 {
            out.extend(dependency.degree.to_le_bytes());
            out.extend((dependency.columns.len() as i16).to_le_bytes());
            dependency.columns.iter().for_each(|c| out.extend(c.to_le_bytes()));
        }
        out.into()
    }

    /// `statext_dependencies_deserialize`.
    pub fn from_datum(value: &Datum) -> SqlResult<Dependencies> {
        let bytes = value.as_bytes()?;
        if bytes.len() < HEADER {
            return Err(SqlError::internal(format!(
                "invalid MVDependencies size {} (expected at least {HEADER})",
                bytes.len()
            )));
        }
        let mut r = ByteReader::new(bytes);
        let (magic, kind, count) = (r.u32()?, r.u32()?, r.u32()? as usize);
        let least = HEADER.saturating_add(count.saturating_mul(LEAST_ITEM));
        let wrong = match (magic, kind, count) {
            (MAGIC, BASIC, 0) => "invalid zero-length item array in MVDependencies".into(),
            (MAGIC, BASIC, _) if bytes.len() < least => {
                format!("invalid dependencies size {} (expected at least {least})", bytes.len())
            }
            (MAGIC, BASIC, _) => String::new(),
            (MAGIC, ..) => format!("invalid dependency type {kind} (expected {BASIC})"),
            _ => format!(
                "invalid dependency magic {} (expected {})",
                magic.cast_signed(),
                MAGIC.cast_signed()
            ),
        };
        if !wrong.is_empty() {
            return Err(SqlError::internal(wrong));
        }
        let mut found = Vec::with_capacity(count);
        for _ in 0..count {
            let degree = r.f64()?;
            let count = r.i16()?;
            let columns = columns(&mut r, usize::try_from(count).unwrap_or(usize::MAX))?;
            found.push(Dependency { degree, columns });
        }
        Ok(Dependencies(found))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_that_are_not_of_these_statistics_are_refused() {
        let good = Dependencies(vec![Dependency { degree: 0.5, columns: vec![1, 2, -1] }]);
        let datum = good.to_datum();
        assert_eq!(Dependencies::from_datum(&datum).unwrap(), good);
        let bytes = datum.as_bytes().unwrap();
        for end in 0..bytes.len() {
            assert!(Dependencies::from_datum(&Datum::bytes(&bytes[..end])).is_err());
        }
        for place in 0..12 {
            let mut bytes = bytes.to_vec();
            bytes[place] ^= 0x81;
            assert!(Dependencies::from_datum(&bytes.into()).is_err());
        }
    }
}
