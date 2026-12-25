//! The types.

mod base;
mod composite;
mod create;
mod domain;
mod domain_change;
mod enums;
mod names;
mod range;
mod support;
#[cfg(test)]
mod tests;

pub use base::{alter_type, define_type};
pub use composite::create_composite;
pub use create::{NewType, create_shell, create_type, record_dependencies};
use create::{add_array, invalid, new_form};
pub use domain::create_domain;
pub(crate) use domain_change::add_again;
pub use domain_change::alter_domain;
pub use enums::{alter_enum, create_enum};
pub use names::{array_name, make_way, multirange_name, rename_type};
use names::{creation_place, exists, free_name, named_type, place_for};
pub use range::create_range;

use teseladb_rel_catalog::forms::{Form, PgEnum, PgRange, PgType};
use teseladb_rel_core::ids::pg_type::{TYPTYPE_ENUM, TYPTYPE_RANGE};
use teseladb_rel_core::ids::{pg_enum, pg_range, pg_type};
use teseladb_rel_core::{Oid, Session, SqlResult};

use crate::rows::{erase, type_row};

/// Takes a type out of its catalog, with its labels or its range.
pub fn drop_type(s: &mut Session, type_oid: Oid) -> SqlResult<()> {
    let form = type_row(s, type_oid)?;
    erase(s, PgType::CATALOG, &[(pg_type::OID, type_oid.into())])?;
    if form.typtype == TYPTYPE_ENUM {
        erase(s, PgEnum::CATALOG, &[(pg_enum::ENUMTYPID, type_oid.into())])?;
    }
    if form.typtype == TYPTYPE_RANGE {
        erase(s, PgRange::CATALOG, &[(pg_range::RNGTYPID, type_oid.into())])?;
    }
    Ok(())
}
