//! What a vector has to be, with the errors of each of the three types.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::{FLOAT4OID, FLOAT8OID, INT4OID, NUMERICOID};
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_data::array::element_type;
use teseladb_rel_types::support::bad_parameter;
use teseladb_rel_types::varchar::integer_modifiers;

/// One of the types: its name and the most dimensions it can have.
#[derive(Clone, Copy, Debug)]
pub(super) struct Kind {
    pub name: &'static str,
    pub most: i32,
}

/// Something that a vector cannot have.
#[cold]
pub(super) fn bad_data(message: impl Into<String>) -> SqlError {
    SqlError::new(states::DATA_EXCEPTION, message.into())
}

#[cold]
pub(super) fn limit(message: impl Into<String>) -> SqlError {
    SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message.into())
}

/// Fails if two vectors do not have the same dimensions.
pub(super) fn same(what: &str, a: i32, b: i32) -> SqlResult<()> {
    if a == b { Ok(()) } else { Err(bad_data(format!("different {what} dimensions {a} and {b}"))) }
}

/// Fails if a vector does not have the dimensions that its column says.
pub(super) fn expected(type_mod: i32, dimensions: i32) -> SqlResult<()> {
    if type_mod == -1 || type_mod == dimensions {
        return Ok(());
    }
    Err(bad_data(format!("expected {type_mod} dimensions, not {dimensions}")))
}

/// Fails if a number is not finite.
pub(super) fn finite(what: &str, value: f32) -> SqlResult<()> {
    if value.is_finite() {
        return Ok(());
    }
    let which = if value.is_nan() { "NaN" } else { "infinite value" };
    Err(bad_data(format!("{which} not allowed in {what}")))
}

/// Fails if the field of the messages that means nothing yet is not zero.
pub(super) fn unused(value: i32) -> SqlResult<()> {
    if value == 0 { Ok(()) } else { Err(bad_data(format!("expected unused to be 0, not {value}"))) }
}

impl Kind {
    pub(super) fn too_few(self) -> SqlError {
        bad_data(format!("{} must have at least 1 dimension", self.name))
    }

    pub(super) fn too_many(self) -> SqlError {
        limit(format!("{} cannot have more than {} dimensions", self.name, self.most))
    }

    /// Fails if a vector cannot have these dimensions.
    pub(super) fn dimensions(self, dimensions: i32) -> SqlResult<()> {
        match dimensions {
            ..1 => Err(self.too_few()),
            d if d > self.most => Err(self.too_many()),
            _ => Ok(()),
        }
    }

    /// The modifier of the type from the text of the dimensions.
    pub(super) fn type_mod(self, given: &Datum) -> SqlResult<i32> {
        let Kind { name, most } = self;
        match integer_modifiers(given)?[..] {
            [d] if d < 1 => {
                Err(bad_parameter(format!("dimensions for type {name} must be at least 1")))
            }
            [d] if d > most => {
                Err(bad_parameter(format!("dimensions for type {name} cannot exceed {most}")))
            }
            [d] => Ok(d),
            _ => Err(bad_parameter("invalid type modifier")),
        }
    }

    /// The numbers of an array of one of the types that become a vector.
    pub(super) fn numbers(
        self,
        s: &mut Session,
        array: &Datum,
        type_mod: i32,
    ) -> SqlResult<Vec<f32>> {
        let element = element_type(array)?;
        let Array { lengths, values, .. } = Array::from_datum(array, s.type_info(element)?.layout)?;
        if lengths.len() > 1 {
            return Err(bad_data("array must be 1-D"));
        }
        let values = values.into_iter().collect::<Option<Vec<Datum>>>().ok_or_else(|| {
            SqlError::new(states::NULL_VALUE_NOT_ALLOWED, "array must not contain nulls")
        })?;
        let dimensions = i32::try_from(values.len()).unwrap_or(i32::MAX);
        self.dimensions(dimensions)?;
        expected(type_mod, dimensions)?;
        values.iter().map(|v| number(s, element, v)).collect()
    }
}

fn number(s: &mut Session, element: Oid, value: &Datum) -> SqlResult<f32> {
    Ok(match element {
        INT4OID => value.as_i32()? as f32,
        FLOAT8OID => value.as_f64()? as f32,
        FLOAT4OID => value.as_f32()?,
        NUMERICOID => {
            let args = [Some(value.clone())];
            let real = s.call(functions::F_FLOAT4_NUMERIC, Oid::INVALID, &args)?;
            real.ok_or_else(|| SqlError::internal("a number was null"))?.as_f32()?
        }
        _ => return Err(bad_data("unsupported array type")),
    })
}
