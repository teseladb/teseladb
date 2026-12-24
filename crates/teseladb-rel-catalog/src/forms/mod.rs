//! The rows of the catalogs with a field for each column, by the names of the reference. `P::of(&row)?` reads one and
//! `form.row()` writes it.

mod first;
mod second;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, Oid, Row, SqlError, SqlResult, ids};

pub use first::*;
pub use second::*;

/// A row of a catalog with a field for each column.
pub trait Form: Sized {
    /// The catalog.
    const CATALOG: Oid;
    /// Reads a row.
    fn of(row: &Row) -> SqlResult<Self>;
    /// Writes it.
    fn row(&self) -> Row;
}

/// An `int2vector` or an `oidvector`: an array that counts from 0.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Vector<T>(pub Vec<T>);

/// What a column holds.
pub(crate) trait Column: Sized {
    fn read(value: &Datum) -> SqlResult<Self>;
    fn write(&self) -> Datum;
}

macro_rules! scalar {
    ($($type:ty = $as:ident),*) => {
        $(impl Column for $type {
            fn read(value: &Datum) -> SqlResult<Self> {
                value.$as()
            }
            fn write(&self) -> Datum {
                (*self).into()
            }
        })*
    };
}
scalar!(
    bool = as_bool,
    u8 = as_char,
    i16 = as_i16,
    i32 = as_i32,
    i64 = as_i64,
    f32 = as_f32,
    f64 = as_f64,
    Oid = as_oid
);

impl Column for String {
    fn read(value: &Datum) -> SqlResult<Self> {
        value.as_str().map(str::to_owned)
    }
    fn write(&self) -> Datum {
        Datum::text(self)
    }
}

impl Column for Datum {
    fn read(value: &Datum) -> SqlResult<Self> {
        Ok(value.clone())
    }
    fn write(&self) -> Datum {
        self.clone()
    }
}

fn layout(element: Oid) -> ElementLayout {
    match ElementLayout::builtin(element) {
        Some(layout) => layout,
        None => unreachable!("the catalogs have arrays of these types only"),
    }
}

fn elements<T: Column>(value: &Datum, element: Oid) -> SqlResult<Vec<T>> {
    Array::from_datum(value, layout(element))?.values.iter().flatten().map(T::read).collect()
}

fn array(element: Oid, values: Vec<Option<Datum>>, vector: bool) -> Datum {
    let count = values.len() as i32;
    let mut array = Array::vector(element, values);
    if vector {
        (array.lengths, array.lower) = (vec![count], vec![0]);
    }
    match array.to_datum(layout(element)) {
        Ok(value) => value,
        Err(e) => unreachable!("the elements are of the type of the column: {e}"),
    }
}

macro_rules! arrays {
    ($($type:ty = $element:ident),*) => {
        $(impl Column for Vec<$type> {
            fn read(value: &Datum) -> SqlResult<Self> {
                elements(value, t::$element)
            }
            fn write(&self) -> Datum {
                array(t::$element, self.iter().map(|v| Some(v.write())).collect(), false)
            }
        })*
    };
}
arrays!(Oid = OIDOID, i16 = INT2OID, String = TEXTOID, u8 = CHAROID, f32 = FLOAT4OID);

macro_rules! vectors {
    ($($type:ty = $element:ident),*) => {
        $(impl Column for Vector<$type> {
            fn read(value: &Datum) -> SqlResult<Self> {
                elements(value, t::$element).map(Vector)
            }
            fn write(&self) -> Datum {
                array(t::$element, self.0.iter().map(|v| Some(v.write())).collect(), true)
            }
        })*
    };
}
vectors!(Oid = OIDOID, i16 = INT2OID);

/// A field: a column that can be null is an `Option`.
trait Field: Sized {
    fn get(value: Option<&Datum>, name: &str) -> SqlResult<Self>;
    fn put(&self) -> Option<Datum>;
}

impl<T: Column> Field for T {
    fn get(value: Option<&Datum>, name: &str) -> SqlResult<Self> {
        value.map(T::read).unwrap_or_else(|| {
            Err(SqlError::internal(format!("unexpected null value in the catalog column {name}")))
        })
    }
    fn put(&self) -> Option<Datum> {
        Some(self.write())
    }
}

impl<T: Column> Field for Option<T> {
    fn get(value: Option<&Datum>, _: &str) -> SqlResult<Self> {
        value.map(T::read).transpose()
    }
    fn put(&self) -> Option<Datum> {
        self.as_ref().map(Column::write)
    }
}

macro_rules! form {
    ($name:ident, $module:ident, $relation:ident, { $($field:ident: $type:ty,)* }) => {
        #[doc = concat!("A row of `", stringify!($module), "`.")]
        #[allow(missing_docs)]
        #[derive(Clone, Debug, Default, PartialEq)]
        pub struct $name {
            $(pub $field: $type,)*
        }

        impl Form for $name {
            const CATALOG: Oid = ids::$module::$relation;

            fn of(row: &Row) -> SqlResult<Self> {
                let mut values = row.0.iter().map(Option::as_ref);
                Ok($name {
                    $($field: Field::get(
                        values.next().flatten(),
                        concat!(stringify!($module), ".", stringify!($field)),
                    )?,)*
                })
            }

            fn row(&self) -> Row {
                Row(vec![$(self.$field.put(),)*])
            }
        }
    };
}
use form;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bootstrap::seed_rows;

    fn same<F: Form>() -> usize {
        let rows = seed_rows(F::CATALOG);
        for row in &rows {
            assert_eq!(&F::of(row).unwrap().row(), row);
        }
        rows.len()
    }

    #[test]
    fn a_row_read_and_written_is_the_same() {
        assert_eq!(same::<PgProc>(), 3415);
        assert_eq!(same::<PgType>(), 197);
        assert!(same::<PgAttribute>() + same::<PgClass>() + same::<PgNamespace>() > 150);
        assert!(same::<PgAuthid>() + same::<PgDatabase>() + same::<PgTsConfigMap>() > 30);
        assert!(same::<PgOpclass>() + same::<PgAggregate>() + same::<PgCollation>() > 340);
    }

    #[test]
    fn a_null_where_there_is_none_is_an_error() {
        let error = PgNamespace::of(&Row(vec![Some(Oid(1).into())])).unwrap_err();
        assert_eq!(
            error.message,
            "unexpected null value in the catalog column pg_namespace.nspname"
        );
    }
}
