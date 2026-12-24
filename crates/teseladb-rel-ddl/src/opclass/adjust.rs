//! Translated from the `amadjustmembers` functions of access/{nbtree,hash,gist,spgist,gin} of the reference (see NOTICE):
//! what each member of a family is a part of, the class or the family.

use teseladb_rel_catalog::access_method::Members;
use teseladb_rel_catalog::forms::{Form, PgOpclass, PgOpfamily};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::get_opclass_input_type;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_opclass;
use teseladb_rel_core::{Oid, Session, SqlResult};

use super::members::{Kind, Member};
use super::{Method, invalid};
use crate::rows::forms;

/// The support functions a class cannot be without, and all those a method has.
struct Required {
    name: &'static str,
    functions: &'static [i16],
    last: i16,
}

const GIST: Required = Required { name: "gist", functions: &[1, 2, 5, 6, 7], last: 12 };
const SPGIST: Required = Required { name: "spgist", functions: &[1, 2, 3, 4, 5], last: 7 };
const GIN: Required = Required { name: "gin", functions: &[2, 3], last: 7 };

/// Says what each member is a part of. The class is 0 when they are added to the family.
pub(super) fn adjust(
    s: &mut Session,
    method: &Method,
    family: Oid,
    class: Oid,
    members: &mut [Member],
) -> SqlResult<()> {
    match method.can.members {
        Members::Types => by_type(s, method.oid, family, class, members),
        Members::Gist => by_number(&GIST, family, members),
        Members::Spgist => by_number(&SPGIST, family, members),
        Members::Gin => by_number(&GIN, family, members),
        Members::Command => Ok(()),
    }
}

fn loose(member: &mut Member, family: Oid) {
    (member.hard, member.on) = (false, ObjectAddress::new(PgOpfamily::CATALOG, family));
}

/// Those between two types, and the functions that a class can be without, are of the family. The others are of the class
/// of their type, when there is one.
fn by_type(
    s: &mut Session,
    method: Oid,
    family: Oid,
    class: Oid,
    members: &mut [Member],
) -> SqlResult<()> {
    let mut known = (Oid::INVALID, class);
    if class.is_valid() {
        increment(s)?;
        known.0 = get_opclass_input_type(s, class)?;
    }
    for member in members {
        let optional = member.kind == Kind::Function && member.number != 1;
        if optional || member.left != member.right {
            loose(member, family);
            continue;
        }
        if member.left != known.0 {
            known = (member.left, class_for(s, method, family, member.left)?);
        }
        if known.1.is_valid() {
            (member.hard, member.on) = (true, ObjectAddress::new(PgOpclass::CATALOG, known.1));
        } else {
            loose(member, family);
        }
    }
    Ok(())
}

/// The class of a family for a type, or 0: `opclass_for_family_datatype`.
fn class_for(s: &mut Session, method: Oid, family: Oid, of: Oid) -> SqlResult<Oid> {
    let classes: Vec<PgOpclass> = forms(s, &[(pg_opclass::OPCMETHOD, method.into())])?;
    let found = classes.iter().find(|c| (c.opcfamily, c.opcintype) == (family, of));
    Ok(found.map_or(Oid::INVALID, |c| c.oid))
}

/// What an operator does depends on the support functions, so it is only of the family.
fn by_number(required: &Required, family: Oid, members: &mut [Member]) -> SqlResult<()> {
    for member in members {
        if member.kind == Kind::Operator {
            loose(member, family);
        } else if required.functions.contains(&member.number) {
            member.hard = true;
        } else if member.number <= required.last {
            loose(member, family);
        } else {
            let (number, name) = (member.number, required.name);
            return Err(invalid(format!(
                "support function number {number} is invalid for access method {name}"
            )));
        }
    }
    Ok(())
}
