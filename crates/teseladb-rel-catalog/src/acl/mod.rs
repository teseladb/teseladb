//! Translated from utils/adt/acl.c and catalog/aclchk.c of the reference (see NOTICE).
//!
//! The lists of privileges, who is a member of what and whether a role may do something with an object.

mod check;
mod defaults;
mod has;
mod items;
mod roles;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, Oid, PgFn, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::*;

pub use check::*;
pub use defaults::{record_new, user_default};
pub use items::{privilege_name, read_item, write_item};
pub use roles::*;

/// The functions of SQL of this module, by `prosrc`.
pub fn functions() -> Vec<(&'static str, PgFn)> {
    [items::FUNCTIONS, &has::functions()].concat()
}

/// The identifier that stands for everyone in a list.
pub const PUBLIC: Oid = Oid::INVALID;
/// The letters of the privileges in the order of their bits.
pub const ALL_LETTERS: &str = "arwdDxtXUCTcsAm";
/// The bits of the privileges themselves.
pub const PRIVILEGE_BITS: u64 = 0xffff_ffff;

/// Everything that can be granted on a column.
pub const ALL_COLUMN: u64 = ACL_INSERT | ACL_SELECT | ACL_UPDATE | ACL_REFERENCES;
/// Everything that can be granted on a table.
pub const ALL_RELATION: u64 = ACL_INSERT
    | ACL_SELECT
    | ACL_UPDATE
    | ACL_DELETE
    | ACL_TRUNCATE
    | ACL_REFERENCES
    | ACL_TRIGGER
    | ACL_MAINTAIN;
/// Everything that can be granted on a sequence.
pub const ALL_SEQUENCE: u64 = ACL_USAGE | ACL_SELECT | ACL_UPDATE;
/// Everything that can be granted on a database.
pub const ALL_DATABASE: u64 = ACL_CREATE | ACL_CREATE_TEMP | ACL_CONNECT;
/// Everything that can be granted on a schema.
pub const ALL_SCHEMA: u64 = ACL_USAGE | ACL_CREATE;
/// Everything that can be granted on a large object.
pub const ALL_LARGE_OBJECT: u64 = ACL_SELECT | ACL_UPDATE;
/// Everything that can be granted on a configuration variable.
pub const ALL_PARAMETER: u64 = ACL_SET | ACL_ALTER_SYSTEM;

/// The bits of the right to grant these privileges.
pub fn grant_option_for(privileges: u64) -> u64 {
    (privileges & PRIVILEGE_BITS) << 32
}

/// What someone gave to someone. The 32 upper bits are the right to grant each privilege.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct AclItem {
    /// Who has it; `PUBLIC` is everyone.
    pub grantee: Oid,
    /// Who gave it.
    pub grantor: Oid,
    /// The privileges and the rights to grant them.
    pub bits: u64,
}

impl AclItem {
    /// The bytes of an `aclitem`.
    pub fn to_bytes(self) -> Vec<u8> {
        let mut out = self.grantee.0.to_le_bytes().to_vec();
        out.extend(self.grantor.0.to_le_bytes());
        out.extend(self.bits.to_le_bytes());
        out
    }

    /// Reads an `aclitem`.
    pub fn from_bytes(bytes: &[u8]) -> SqlResult<AclItem> {
        let bad = || SqlError::internal("an aclitem does not have 16 bytes");
        let (grantee, rest) = bytes.split_first_chunk().ok_or_else(bad)?;
        let (grantor, rest) = rest.split_first_chunk().ok_or_else(bad)?;
        Ok(AclItem {
            grantee: Oid(u32::from_le_bytes(*grantee)),
            grantor: Oid(u32::from_le_bytes(*grantor)),
            bits: u64::from_le_bytes(rest.try_into().map_err(|_| bad())?),
        })
    }

    /// The privileges.
    pub fn privileges(self) -> u64 {
        self.bits & PRIVILEGE_BITS
    }

    /// The privileges it may grant.
    pub fn grant_options(self) -> u64 {
        self.bits >> 32
    }
}

/// A list of privileges.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Acl(pub Vec<AclItem>);

/// How to change an entry of a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum AclChange {
    Add,
    Remove,
    Set,
}

fn layout() -> SqlResult<ElementLayout> {
    ElementLayout::builtin(pg_type::ACLITEMOID)
        .ok_or_else(|| SqlError::internal("the layout of aclitem is missing"))
}

impl Acl {
    /// Reads an `aclitem[]`.
    pub fn from_datum(value: &Datum) -> SqlResult<Acl> {
        let invalid = |m: &str| Err(SqlError::new(states::INVALID_PARAMETER_VALUE, m));
        let array = Array::from_datum(value, layout()?)?;
        if array.lengths.len() > 1 {
            return invalid("ACL arrays must be one-dimensional");
        }
        if array.values.contains(&None) {
            return Err(SqlError::new(
                states::NULL_VALUE_NOT_ALLOWED,
                "ACL arrays must not contain null values",
            ));
        }
        array
            .values
            .iter()
            .flatten()
            .map(|v| AclItem::from_bytes(v.as_bytes()?))
            .collect::<SqlResult<_>>()
            .map(Acl)
    }

    /// Writes an `aclitem[]`, of one dimension even when it is empty.
    pub fn to_datum(&self) -> SqlResult<Datum> {
        let values: Vec<_> = self.0.iter().map(|i| Some(i.to_bytes().into())).collect();
        let count = values.len() as i32;
        let mut array = Array::vector(pg_type::ACLITEMOID, values);
        (array.lengths, array.lower) = (vec![count], vec![1]);
        array.to_datum(layout()?)
    }

    /// The list in the order of its entries, to compare two of them.
    #[must_use]
    pub fn sorted(&self) -> Acl {
        let mut items = self.0.clone();
        items.sort_unstable();
        Acl(items)
    }

    /// The list after its object goes from an owner to another, who gets what the old one gave and had.
    #[must_use]
    pub fn with_owner(&self, old: Oid, new: Oid) -> Acl {
        let present = self.0.iter().any(|i| {
            (i.grantor != old && i.grantor == new) || (i.grantee != old && i.grantee == new)
        });
        let change = |role: Oid| if role == old { new } else { role };
        let moved = self.0.iter().map(|i| AclItem {
            grantor: change(i.grantor),
            grantee: change(i.grantee),
            ..*i
        });
        if !present {
            return Acl(moved.collect());
        }
        // Two entries can be now of the same roles.
        let mut out: Vec<AclItem> = Vec::new();
        for item in moved.filter(|i| i.bits != 0) {
            let same = |o: &&mut AclItem| o.grantee == item.grantee && o.grantor == item.grantor;
            match out.iter_mut().find(same) {
                Some(entry) => entry.bits |= item.bits,
                None => out.push(item),
            }
        }
        Acl(out)
    }

    /// The roles it names, in order.
    pub fn members(&self) -> Vec<Oid> {
        let mut out: Vec<Oid> =
            self.0.iter().flat_map(|i| [i.grantee, i.grantor]).filter(|o| *o != PUBLIC).collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The list after changing the entry of `item`.
    pub fn update(
        &self,
        s: &mut Session,
        item: AclItem,
        change: AclChange,
        owner: Oid,
        behavior: DropBehavior,
    ) -> SqlResult<Acl> {
        if change != AclChange::Remove && item.grant_options() != 0 {
            self.check_circularity(s, item, owner)?;
        }
        let mut items = self.0.clone();
        let same = |i: &AclItem| (i.grantee, i.grantor) == (item.grantee, item.grantor);
        let at = items.iter().position(same).unwrap_or_else(|| {
            items.push(AclItem { bits: 0, ..item });
            items.len() - 1
        });
        let old = items[at];
        items[at].bits = match change {
            AclChange::Add => old.bits | item.bits,
            AclChange::Remove => old.bits & !item.bits,
            AclChange::Set => item.bits,
        };
        let new = items[at];
        if new.bits == 0 {
            items.remove(at);
        }
        let lost = old.grant_options() & !new.grant_options();
        let acl = Acl(items);
        if lost == 0 { Ok(acl) } else { acl.revoke(s, item.grantee, lost, owner, behavior) }
    }

    /// Fails if a role would end up with a privilege that comes from itself.
    fn check_circularity(&self, s: &mut Session, item: AclItem, owner: Oid) -> SqlResult<()> {
        // The owner always has the right to grant.
        if item.grantor == owner {
            return Ok(());
        }
        let mut acl = self.clone();
        while let Some(own) =
            acl.0.iter().copied().find(|i| i.grantee == item.grantee && i.grant_options() != 0)
        {
            acl = acl.update(s, own, AclChange::Remove, owner, DropBehavior::DropCascade)?;
        }
        let wanted = grant_option_for(item.grant_options());
        let own = acl.mask(s, item.grantor, owner, wanted, false)? >> 32;
        if item.grant_options() & !own != 0 {
            return Err(SqlError::new(
                states::INVALID_GRANT_OPERATION,
                "grant options cannot be granted back to your own grantor",
            ));
        }
        Ok(())
    }

    /// Takes away what a role gave with rights it no longer has.
    fn revoke(
        self,
        s: &mut Session,
        grantee: Oid,
        privileges: u64,
        owner: Oid,
        behavior: DropBehavior,
    ) -> SqlResult<Acl> {
        if grantee == owner {
            return Ok(self);
        }
        // It may still have some of them from someone else.
        let still = self.mask(s, grantee, owner, grant_option_for(privileges), false)?;
        let lost = privileges & !(still >> 32);
        let mut acl = self;
        while let Some(given) = acl
            .0
            .iter()
            .copied()
            .find(|i| lost != 0 && i.grantor == grantee && i.privileges() & lost != 0)
        {
            if behavior == DropBehavior::DropRestrict {
                return Err(SqlError::new(
                    states::DEPENDENT_OBJECTS_STILL_EXIST,
                    "dependent privileges exist",
                )
                .hint("Use CASCADE to revoke them too."));
            }
            let gone = AclItem { bits: lost | grant_option_for(lost), ..given };
            acl = acl.update(s, gone, AclChange::Remove, owner, behavior)?;
        }
        Ok(acl)
    }

    /// Which of the privileges of `mask` a role has. With `any`, it may stop at the first one.
    pub fn mask(
        &self,
        s: &mut Session,
        role: Oid,
        owner: Oid,
        mask: u64,
        any: bool,
    ) -> SqlResult<u64> {
        let done = |result: u64| if any { result != 0 } else { result == mask };
        if mask == 0 {
            return Ok(0);
        }
        let mut result = 0;
        // The owner may always grant.
        if mask & !PRIVILEGE_BITS != 0 && has_privs_of_role(s, role, owner)? {
            result = mask & !PRIVILEGE_BITS;
            if done(result) {
                return Ok(result);
            }
        }
        let direct = |i: &&AclItem| i.grantee == PUBLIC || i.grantee == role;
        for item in self.0.iter().filter(direct) {
            result |= item.bits & mask;
            if done(result) {
                return Ok(result);
            }
        }
        for item in self.0.iter().filter(|i| !direct(i)) {
            if item.bits & mask & !result != 0 && has_privs_of_role(s, role, item.grantee)? {
                result |= item.bits & mask;
                if done(result) {
                    return Ok(result);
                }
            }
        }
        Ok(result)
    }

    /// The same without what the role has through others.
    pub fn mask_direct(&self, role: Oid, owner: Oid, mask: u64) -> u64 {
        let own = if role == owner { mask & !PRIVILEGE_BITS } else { 0 };
        self.0.iter().filter(|i| i.grantee == role).fold(own, |bits, i| bits | (i.bits & mask))
    }
}

/// The privileges of an object without a list: those of everyone and those of its owner, who has no rights to grant in
/// the list because they come from the system.
pub fn acl_default(kind: ObjectType, owner: Oid) -> SqlResult<Acl> {
    use ObjectType as K;
    let (world, own) = match kind {
        K::ObjectColumn => (0, 0),
        K::ObjectTable => (0, ALL_RELATION),
        K::ObjectSequence => (0, ALL_SEQUENCE),
        K::ObjectDatabase => (ACL_CREATE_TEMP | ACL_CONNECT, ALL_DATABASE),
        K::ObjectFunction => (ACL_EXECUTE, ACL_EXECUTE),
        K::ObjectLanguage | K::ObjectDomain | K::ObjectType => (ACL_USAGE, ACL_USAGE),
        K::ObjectLargeobject => (0, ALL_LARGE_OBJECT),
        K::ObjectSchema => (0, ALL_SCHEMA),
        K::ObjectTablespace => (0, ACL_CREATE),
        K::ObjectFdw | K::ObjectForeignServer => (0, ACL_USAGE),
        K::ObjectParameterAcl => (0, ALL_PARAMETER),
        other => {
            return Err(SqlError::internal(format!("unrecognized object type: {}", other as i32)));
        }
    };
    let item = |grantee, bits| AclItem { grantee, grantor: owner, bits };
    Ok(Acl([item(PUBLIC, world), item(owner, own)].into_iter().filter(|i| i.bits != 0).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::kit;

    const OWNER: Oid = Oid(10);
    const A: Oid = Oid(20001);
    const B: Oid = Oid(20002);

    fn item(grantee: Oid, grantor: Oid, bits: u64) -> AclItem {
        AclItem { grantee, grantor, bits }
    }

    #[test]
    fn a_list_is_kept_and_read() {
        let acl = acl_default(ObjectType::ObjectDatabase, OWNER).unwrap();
        assert_eq!(acl.0.len(), 2);
        assert_eq!(Acl::from_datum(&acl.to_datum().unwrap()).unwrap(), acl);
        assert_eq!(acl.members(), [OWNER]);
        assert!(acl_default(ObjectType::ObjectColumn, OWNER).unwrap().0.is_empty());
        assert!(acl_default(ObjectType::ObjectCast, OWNER).is_err());
    }

    #[test]
    fn a_right_to_grant_taken_away_takes_what_was_given_with_it() {
        let mut kit = kit();
        let s = &mut kit.session;
        for (oid, name) in [(A, "a"), (B, "b")] {
            crate::testing::role(s, oid, name, false);
        }
        let read = ACL_SELECT | grant_option_for(ACL_SELECT);
        let (add, remove) = (AclChange::Add, AclChange::Remove);
        let (cascade, restrict) = (DropBehavior::DropCascade, DropBehavior::DropRestrict);
        let acl = Acl::default().update(s, item(A, OWNER, read), add, OWNER, restrict).unwrap();
        let acl = acl.update(s, item(B, A, read), add, OWNER, restrict).unwrap();
        let back = acl.update(s, item(A, B, read), add, OWNER, restrict).unwrap_err();
        assert_eq!(back.code, states::INVALID_GRANT_OPERATION);
        let error = acl.update(s, item(A, OWNER, read), remove, OWNER, restrict).unwrap_err();
        assert_eq!(error.code, states::DEPENDENT_OBJECTS_STILL_EXIST);
        let acl = acl.update(s, item(A, OWNER, read), remove, OWNER, cascade).unwrap();
        assert!(acl.0.is_empty());
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod functions;
