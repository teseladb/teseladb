//! Translated from `ExecuteGrantStmt` and what gives and takes privileges of each kind of object of catalog/aclchk.c of the
//! reference (see NOTICE).

use std::collections::BTreeMap;

use teseladb_rel_catalog::acl::{
    ALL_COLUMN, ALL_RELATION, ALL_SEQUENCE, Acl, AclResult, acl_default, attribute_mask,
    class_mask, denied, grant_option_for, object_mask, require_column, select_best_grantor,
};
use teseladb_rel_catalog::bootstrap::BOOTSTRAP_SUPERUSER;
use teseladb_rel_catalog::dependency::update_acl;
use teseladb_rel_catalog::forms::{
    Form, PgAttribute, PgClass, PgDatabase, PgLanguage, PgParameterAcl, PgType,
};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::get_attnum;
use teseladb_rel_catalog::object::{ObjectAddress, property};
use teseladb_rel_catalog::syscache::object_row;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::functions::F_ARRAY_SUBSCRIPT_HANDLER;
use teseladb_rel_core::ids::pg_class::*;
use teseladb_rel_core::ids::{
    pg_attribute, pg_class, pg_database, pg_foreign_data_wrapper, pg_foreign_server, pg_language,
    pg_largeobject, pg_largeobject_metadata, pg_namespace, pg_parameter_acl, pg_proc,
    pg_tablespace, pg_type,
};
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::event_trigger::{collect_grant, supports_kind};
use teseladb_rel_nodes::{ACL_SELECT, GrantStmt, ObjectType};

use super::{Change, initial, invalid, objects, privilege, rights, written};
use crate::rows::{column, erase, forms, save};

/// `GRANT` and `REVOKE` of the privileges of objects.
pub fn grant(s: &mut Session, stmt: &GrantStmt) -> SqlResult<()> {
    let targets = objects::targets(s, stmt)?;
    let (mut accepts, _) = rights(stmt.objtype)?;
    let mut of_columns = Some("column privileges are only valid for relations");
    if stmt.objtype == ObjectType::ObjectTable {
        // A sequence can be written as a table.
        accepts |= ALL_SEQUENCE;
        of_columns = None;
    }
    let change = Change::of(s, stmt, accepts, of_columns)?;
    apply(s, &change, targets)
}

/// Gives or takes what a change says, of some objects: `ExecGrantStmt_oids`.
pub(super) fn apply(s: &mut Session, change: &Change<'_>, targets: Vec<Oid>) -> SqlResult<()> {
    for target in targets {
        match change.kind {
            ObjectType::ObjectTable | ObjectType::ObjectSequence => relation(s, change, target)?,
            ObjectType::ObjectParameterAcl => parameter(s, change, target)?,
            kind => object(s, change, catalog_of(kind)?, target)?,
        }
        increment(s)?;
    }
    if supports_kind(change.kind) { collect_grant(s, change.gives, change.kind) } else { Ok(()) }
}

/// The catalog with the privileges of the objects of a kind.
fn catalog_of(kind: ObjectType) -> SqlResult<Oid> {
    use ObjectType as K;
    Ok(match kind {
        K::ObjectDatabase => pg_database::DATABASE_RELATION_ID,
        K::ObjectDomain | K::ObjectType => pg_type::TYPE_RELATION_ID,
        K::ObjectFdw => pg_foreign_data_wrapper::FOREIGN_DATA_WRAPPER_RELATION_ID,
        K::ObjectForeignServer => pg_foreign_server::FOREIGN_SERVER_RELATION_ID,
        K::ObjectFunction | K::ObjectProcedure | K::ObjectRoutine => pg_proc::PROCEDURE_RELATION_ID,
        K::ObjectLanguage => pg_language::LANGUAGE_RELATION_ID,
        K::ObjectLargeobject => pg_largeobject_metadata::LARGE_OBJECT_METADATA_RELATION_ID,
        K::ObjectSchema => pg_namespace::NAMESPACE_RELATION_ID,
        K::ObjectTablespace => pg_tablespace::TABLE_SPACE_RELATION_ID,
        other => {
            let text = format!("unrecognized GrantStmt.objtype: {}", other as i32);
            return Err(SqlError::internal(text));
        }
    })
}

/// An object whose privileges change, as the messages call it.
struct Target<'a> {
    address: ObjectAddress,
    kind: ObjectType,
    name: &'a str,
    /// The name of the column, for the privileges of one.
    column: Option<&'a str>,
    owner: Oid,
}

impl Target<'_> {
    /// Those of a mask the grantor has, to know if it has any at all: `pg_aclmask`.
    fn mask(&self, s: &mut Session, grantor: Oid, list: &Acl, mask: u64) -> SqlResult<u64> {
        let object = self.address.object;
        let missing = || {
            SqlError::internal(format!("cache lookup failed for object {}", self.address.object))
        };
        match self.kind {
            ObjectType::ObjectTable | ObjectType::ObjectSequence => {
                class_mask(s, object, grantor, mask, true)?.ok_or_else(missing)
            }
            ObjectType::ObjectColumn => {
                let whole = class_mask(s, object, grantor, mask, true)?.ok_or_else(missing)?;
                let number = self.address.sub as i16;
                let own = attribute_mask(s, object, number, grantor, mask, true)?;
                Ok(whole | own.ok_or_else(missing)?)
            }
            ObjectType::ObjectParameterAcl => list.mask(s, grantor, self.owner, mask, true),
            _ => {
                let catalog = match self.address.catalog {
                    pg_largeobject::LARGE_OBJECT_RELATION_ID => {
                        pg_largeobject_metadata::LARGE_OBJECT_METADATA_RELATION_ID
                    }
                    other => other,
                };
                object_mask(s, catalog, object, grantor, mask, true)?.ok_or_else(missing)
            }
        }
    }

    /// Those of the privileges asked for that the grantor can give, saying which it cannot: `restrict_and_check_grant`.
    fn restrict(
        &self,
        s: &mut Session,
        change: &Change<'_>,
        (grantor, options): (Oid, u64),
        list: &Acl,
        (asked, all): (u64, bool),
    ) -> SqlResult<u64> {
        if options == 0 {
            let whole = match self.kind {
                ObjectType::ObjectColumn => ALL_COLUMN,
                kind => rights(kind)?.0,
            };
            if self.mask(s, grantor, list, whole | grant_option_for(whole))? == 0 {
                return Err(match self.column {
                    Some(column) => {
                        let none = AclResult::NoPrivilege;
                        match require_column(none, self.kind, self.name, column) {
                            Err(error) => error,
                            Ok(()) => denied(none, self.kind, self.name),
                        }
                    }
                    None => denied(AclResult::NoPrivilege, self.kind, self.name),
                });
            }
        }
        let given = asked & (options >> 32);
        let which = match given {
            0 => "no",
            _ if !all && given != asked => "not all",
            _ => return Ok(given),
        };
        let (what, state) = if change.gives {
            ("privileges were granted", states::WARNING_PRIVILEGE_NOT_GRANTED)
        } else {
            ("privileges could be revoked", states::WARNING_PRIVILEGE_NOT_REVOKED)
        };
        let of = match self.column {
            Some(column) => format!("column \"{column}\" of relation \"{}\"", self.name),
            None => format!("\"{}\"", self.name),
        };
        let text = format!("{which} {what} for {of}");
        s.notice(SqlError::message(Severity::Warning, state, text));
        Ok(given)
    }

    /// The new list, with who is in the old one.
    fn change(
        &self,
        s: &mut Session,
        change: &Change<'_>,
        list: Option<&Datum>,
        asked: (u64, bool),
        inherited: Option<&Acl>,
    ) -> SqlResult<(Acl, Vec<Oid>)> {
        let (old, members) = match list {
            Some(list) => {
                let list = Acl::from_datum(list)?;
                let members = list.members();
                (list, members)
            }
            None => (acl_default(self.kind, self.owner)?, Vec::new()),
        };
        // Who can give those of the table can give those of its columns.
        let merged = inherited.map(|table| Acl([&table.0[..], &old.0[..]].concat()));
        let seen = merged.as_ref().unwrap_or(&old);
        let best = select_best_grantor(s, change.grantor, asked.0, seen, self.owner)?;
        let given = self.restrict(s, change, best, seen, asked)?;
        Ok((change.merge(s, &old, given, best.0, self.owner)?, members))
    }

    /// Notes the roles of the list, and it for the extension that is being made.
    fn note(&self, s: &mut Session, new: &Acl, old: &[Oid]) -> SqlResult<()> {
        initial::record(s, self.address, Some(new))?;
        update_acl(s, self.address, self.owner, old, &new.members())
    }
}

/// The privileges of an object of most kinds: `ExecGrant_common`, and `ExecGrant_Largeobject`.
fn object(s: &mut Session, change: &Change<'_>, catalog: Oid, oid: Oid) -> SqlResult<()> {
    let large = change.kind == ObjectType::ObjectLargeobject;
    let known = property(catalog)
        .ok_or_else(|| SqlError::internal(format!("unrecognized class ID: {catalog}")))?;
    let row = if catalog == PgDatabase::CATALOG {
        // The start of a session changes it in place.
        let service = s.catalog();
        service.locked(s, catalog, &[(pg_database::OID, oid.into())])?
    } else {
        object_row(s, catalog, oid)?
    };
    let row = row.ok_or_else(|| {
        SqlError::internal(if large {
            format!("could not find tuple for large object {oid}")
        } else {
            format!("cache lookup failed for {} {oid}", known.name)
        })
    })?;
    can_have_privileges(catalog, &row)?;
    let columns = known.owner_column().zip(known.acl_column());
    let (owner, list) = columns
        .ok_or_else(|| SqlError::internal(format!("the catalog {catalog} has no privileges")))?;
    let name = match known.name_column() {
        _ if large => format!("large object {oid}"),
        Some(column) => row.str(column)?.to_owned(),
        None => String::new(),
    };
    let kind = match change.kind {
        ObjectType::ObjectDomain => ObjectType::ObjectType,
        ObjectType::ObjectProcedure | ObjectType::ObjectRoutine => ObjectType::ObjectFunction,
        kind => kind,
    };
    let of = if large { pg_largeobject::LARGE_OBJECT_RELATION_ID } else { catalog };
    let target = Target {
        address: ObjectAddress::new(of, oid),
        kind,
        name: &name,
        column: None,
        owner: row.oid(owner)?,
    };
    let asked = change.privileges.map_or((rights(kind)?.0, true), |bits| (bits, false));
    let (new, old) = target.change(s, change, row.get(list), asked, None)?;
    let service = s.catalog();
    service.update(s, catalog, row.with(list, Some(new.to_datum()?)))?;
    target.note(s, &new, &old)
}

/// Fails for the languages and the types whose privileges nobody changes.
fn can_have_privileges(catalog: Oid, row: &Row) -> SqlResult<()> {
    if catalog == PgLanguage::CATALOG {
        let of = PgLanguage::of(row)?;
        if !of.lanpltrusted {
            let text = format!("language \"{}\" is not trusted", of.lanname);
            let detail = "GRANT and REVOKE are not allowed on untrusted languages, because only \
                          superusers can use untrusted languages.";
            return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text).detail(detail));
        }
    }
    if catalog == PgType::CATALOG {
        let of = PgType::of(row)?;
        if of.typelem.is_valid() && of.typsubscript == F_ARRAY_SUBSCRIPT_HANDLER {
            return Err(invalid("cannot set privileges of array types")
                .hint("Set the privileges of the element type instead."));
        }
        if of.typtype == pg_type::TYPTYPE_MULTIRANGE {
            return Err(invalid("cannot set privileges of multirange types")
                .hint("Set the privileges of the range type instead."));
        }
    }
    Ok(())
}

/// Those of a configuration variable, which has no row while they are those of all: `ExecGrant_Parameter`.
fn parameter(s: &mut Session, change: &Change<'_>, oid: Oid) -> SqlResult<()> {
    let found: Option<PgParameterAcl> = forms(s, &[(pg_parameter_acl::OID, oid.into())])?.pop();
    let form = found.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for parameter ACL {oid}"))
    })?;
    let kind = ObjectType::ObjectParameterAcl;
    let target = Target {
        address: ObjectAddress::new(PgParameterAcl::CATALOG, oid),
        kind,
        name: &form.parname,
        column: None,
        owner: BOOTSTRAP_SUPERUSER,
    };
    let asked = change.privileges.map_or((rights(kind)?.0, true), |bits| (bits, false));
    let (new, old) = target.change(s, change, form.paracl.as_ref(), asked, None)?;
    if new == acl_default(kind, target.owner)? {
        erase(s, PgParameterAcl::CATALOG, &[(pg_parameter_acl::OID, oid.into())])?;
    } else {
        save(s, &PgParameterAcl { paracl: Some(new.to_datum()?), ..form.clone() })?;
    }
    target.note(s, &new, &old)
}

fn warning(text: String) -> SqlError {
    SqlError::message(Severity::Warning, states::INVALID_GRANT_OPERATION, text)
}

/// The privileges of a relation and of its columns: `ExecGrant_Relation`.
fn relation(s: &mut Session, change: &Change<'_>, oid: Oid) -> SqlResult<()> {
    // Nothing keeps others from making an index of the table meanwhile, which changes its row in place.
    let service = s.catalog();
    let row = service.locked(s, PgClass::CATALOG, &[(pg_class::OID, oid.into())])?;
    let lost = || SqlError::internal(format!("cache lookup failed for relation {oid}"));
    let form = PgClass::of(&*row.ok_or_else(lost)?)?;
    let name = &form.relname;
    let wrong = |text: String| Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    let sequence = form.relkind == RELKIND_SEQUENCE;
    match form.relkind {
        RELKIND_INDEX | RELKIND_PARTITIONED_INDEX => {
            return wrong(format!("\"{name}\" is an index"));
        }
        RELKIND_COMPOSITE_TYPE => return wrong(format!("\"{name}\" is a composite type")),
        _ if change.kind == ObjectType::ObjectSequence && !sequence => {
            return wrong(format!("\"{name}\" is not a sequence"));
        }
        _ => {}
    }
    let accepts = if sequence { ALL_SEQUENCE } else { ALL_RELATION };
    let mut asked = change.privileges.unwrap_or(accepts);
    if asked & !accepts != 0 {
        if !sequence {
            return Err(invalid("invalid privilege type USAGE for table"));
        }
        let only = "only supports USAGE, SELECT, and UPDATE privileges";
        s.notice(warning(format!("sequence \"{name}\" {only}")));
        asked &= accepts;
    }
    let mut columns: BTreeMap<i16, u64> = BTreeMap::new();
    if !change.gives && asked & ALL_COLUMN != 0 {
        // What is taken from the table is taken from all its columns.
        for column in forms::<PgAttribute>(s, &[(pg_attribute::ATTRELID, oid.into())])? {
            let hidden = form.relkind == RELKIND_VIEW && column.attnum < 0;
            if !column.attisdropped && !hidden {
                columns.insert(column.attnum, asked & ALL_COLUMN);
            }
        }
    }
    let kind = if sequence { ObjectType::ObjectSequence } else { ObjectType::ObjectTable };
    let address = ObjectAddress::new(PgClass::CATALOG, oid);
    let target = Target { address, kind, name, column: None, owner: form.relowner };
    // The columns look at those the table had before.
    let before = match &form.relacl {
        Some(list) => Acl::from_datum(list)?,
        None => acl_default(kind, form.relowner)?,
    };
    if asked != 0 {
        let asked = (asked, change.privileges.is_none());
        let (new, old) = target.change(s, change, form.relacl.as_ref(), asked, None)?;
        save(s, &PgClass { relacl: Some(new.to_datum()?), ..form.clone() })?;
        target.note(s, &new, &old)?;
    }
    for given in &change.columns {
        let mut asked = match &given.priv_name {
            Some(name) => privilege(name)?,
            None => ALL_COLUMN,
        };
        if asked & !ALL_COLUMN != 0 {
            let name = written(asked)?;
            return Err(invalid(format!("invalid privilege type {name} for column")));
        }
        if sequence && asked & !ACL_SELECT != 0 {
            let only = "only supports SELECT column privileges";
            s.notice(warning(format!("sequence \"{name}\" {only}")));
            asked &= ACL_SELECT;
        }
        for column in &given.cols {
            let column = column.as_string().unwrap_or_default();
            let number = get_attnum(s, oid, column)?;
            if number == 0 {
                let text = format!("column \"{column}\" of relation \"{name}\" does not exist");
                return Err(SqlError::new(states::UNDEFINED_COLUMN, text));
            }
            *columns.entry(number).or_default() |= asked;
        }
    }
    for (number, asked) in columns.into_iter().filter(|(_, asked)| *asked != 0) {
        of_column(s, change, &target, number, asked, &before)?;
    }
    Ok(())
}

/// Those of a column: `ExecGrant_Attribute`.
fn of_column(
    s: &mut Session,
    change: &Change<'_>,
    table: &Target<'_>,
    number: i16,
    asked: u64,
    of_table: &Acl,
) -> SqlResult<()> {
    let form = column(s, table.address.object, number)?;
    let target = Target {
        address: ObjectAddress::column(table.address.object, number),
        kind: ObjectType::ObjectColumn,
        name: table.name,
        column: Some(&form.attname),
        owner: table.owner,
    };
    let list = form.attacl.as_ref();
    let asked = (asked, asked == ALL_COLUMN);
    let (new, old) = target.change(s, change, list, asked, Some(of_table))?;
    let list = (!new.0.is_empty()).then(|| new.to_datum()).transpose()?;
    if list.is_none() && form.attacl.is_none() {
        return Ok(());
    }
    save(s, &PgAttribute { attacl: list, ..form.clone() })?;
    target.note(s, &new, &old)
}
