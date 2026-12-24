//! Translated from catalog/pg_type.c of the reference (see NOTICE): a new type and what it depends on.

use teseladb_rel_catalog::acl::{Acl, AclResult, denied, record_new, user_default};
use teseladb_rel_catalog::dependency::{
    DependencyType, delete_records, delete_shared_records, record, record_all,
    record_on_current_extension, record_on_expression, record_owner, unique,
};
use teseladb_rel_catalog::forms::{Form, PgNamespace, PgProc, PgType};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_type::*;
use teseladb_rel_core::ids::{pg_class, pg_collation};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_nodes::{Node, ObjectType, from_text};

use super::array_name;
use crate::rows::{add, new_oid, save};

/// A type to make.
#[derive(Clone, Debug, Default)]
pub struct NewType {
    /// Its row. An identifier other than 0 is the one it will have. Its privileges are the usual of its owner.
    pub form: PgType,
    /// The kind of the relation it is the row of, or 0.
    pub relation_kind: u8,
    /// Whether it is the array the server makes with a type.
    pub implicit_array: bool,
}

pub(super) fn invalid(text: String) -> SqlError {
    SqlError::new(states::INVALID_OBJECT_DEFINITION, text)
}

fn check_layout(form: &PgType) -> SqlResult<()> {
    let (size, align) = (form.typlen, char::from(form.typalign));
    if !(size > 0 || size == -1 || size == -2) {
        return Err(invalid(format!("invalid type internal size {size}")));
    }
    if form.typbyval {
        let expected = match size {
            1 => TYPALIGN_CHAR,
            2 => TYPALIGN_SHORT,
            4 => TYPALIGN_INT,
            8 => TYPALIGN_DOUBLE,
            _ => {
                let text = format!("internal size {size} is invalid for passed-by-value type");
                return Err(invalid(text));
            }
        };
        if form.typalign != expected {
            return Err(invalid(format!(
                "alignment \"{align}\" is invalid for passed-by-value type of size {size}"
            )));
        }
    } else if (size == -1 && !matches!(form.typalign, TYPALIGN_INT | TYPALIGN_DOUBLE))
        || (size == -2 && form.typalign != TYPALIGN_CHAR)
    {
        let text = format!("alignment \"{align}\" is invalid for variable-length type");
        return Err(invalid(text));
    }
    if form.typstorage != TYPSTORAGE_PLAIN && size != -1 {
        return Err(invalid("fixed-size types must have storage PLAIN".to_owned()));
    }
    Ok(())
}

/// Declares a type without defining it, and gives its identifier.
pub fn create_shell(s: &mut Session, name: &str, schema: Oid, owner: Oid) -> SqlResult<Oid> {
    let form = PgType {
        oid: new_oid::<PgType>(s)?,
        typname: name.to_owned(),
        typnamespace: schema,
        typowner: owner,
        typlen: 4,
        typbyval: true,
        typtype: TYPTYPE_PSEUDO,
        typcategory: TYPCATEGORY_PSEUDOTYPE,
        typdelim: b',',
        typinput: functions::F_SHELL_IN,
        typoutput: functions::F_SHELL_OUT,
        typalign: TYPALIGN_INT,
        typstorage: TYPSTORAGE_PLAIN,
        typtypmod: -1,
        ..PgType::default()
    };
    add(s, &form)?;
    record_dependencies(
        s,
        &NewType { form: form.clone(), ..NewType::default() },
        false,
        true,
        false,
    )?;
    Ok(form.oid)
}

/// Makes a type, or defines the one that was only declared with its name, and gives its identifier.
pub fn create_type(s: &mut Session, mut new: NewType) -> SqlResult<Oid> {
    check_layout(&new.form)?;
    // Its owner and its privileges are those of the object it comes with.
    let dependent = new.implicit_array
        || new.form.typtype == TYPTYPE_MULTIRANGE
        || (new.form.typrelid.is_valid() && new.relation_kind != pg_class::RELKIND_COMPOSITE_TYPE);
    let form = &mut new.form;
    form.typisdefined = true;
    let list = if dependent {
        None
    } else {
        user_default(s, ObjectType::ObjectType, form.typowner, form.typnamespace)?
    };
    form.typacl = list.as_ref().map(Acl::to_datum).transpose()?;
    let keys = [form.typname.as_str().into(), form.typnamespace.into()];
    let known = s.lookup(CacheId::Typenamensp, &keys)?;
    let rebuild = known.is_some();
    if let Some(known) = known {
        let known = PgType::of(&known)?;
        if known.typisdefined {
            let text = format!("type \"{}\" already exists", form.typname);
            return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
        }
        if known.typowner != form.typowner {
            return Err(denied(AclResult::NotOwner, ObjectType::ObjectType, &form.typname));
        }
        if form.oid.is_valid() {
            return Err(SqlError::internal("cannot assign new OID to existing shell type"));
        }
        form.oid = known.oid;
        save(s, form)?;
    } else {
        if !form.oid.is_valid() {
            form.oid = new_oid::<PgType>(s)?;
        }
        add(s, form)?;
    }
    record_dependencies(s, &new, dependent, true, rebuild)?;
    Ok(new.form.oid)
}

/// Notes what a type depends on, after forgetting what it did when `rebuild` says so.
pub fn record_dependencies(
    s: &mut Session,
    new: &NewType,
    dependent: bool,
    of_extension: bool,
    rebuild: bool,
) -> SqlResult<()> {
    let form = &new.form;
    let own = ObjectAddress::new(PgType::CATALOG, form.oid);
    if rebuild {
        delete_records(s, own.catalog, own.object, true)?;
        delete_shared_records(s, own)?;
    }
    let mut on = Vec::new();
    // A multirange can have a schema other than that of its range.
    if !dependent || form.typtype == TYPTYPE_MULTIRANGE {
        on.push(ObjectAddress::new(PgNamespace::CATALOG, form.typnamespace));
    }
    if !dependent {
        record_owner(s, own.catalog, own.object, form.typowner)?;
        let list = form.typacl.as_ref().map(Acl::from_datum).transpose()?;
        record_new(s, own, form.typowner, list.as_ref())?;
    }
    if of_extension {
        record_on_current_extension(s, own, rebuild)?;
    }
    let calls = [
        form.typinput,
        form.typoutput,
        form.typreceive,
        form.typsend,
        form.typmodin,
        form.typmodout,
        form.typanalyze,
        form.typsubscript,
    ];
    let calls = calls.into_iter().filter(|f| f.is_valid());
    on.extend(calls.map(|f| ObjectAddress::new(PgProc::CATALOG, f)));
    if form.typbasetype.is_valid() {
        on.push(ObjectAddress::new(PgType::CATALOG, form.typbasetype));
    }
    let collation = form.typcollation;
    if collation.is_valid() && collation != pg_collation::DEFAULT_COLLATION_OID {
        on.push(ObjectAddress::new(pg_collation::COLLATION_RELATION_ID, collation));
    }
    record_all(s, own, &unique(on), DependencyType::Normal)?;
    if let Some(text) = &form.typdefaultbin {
        let default: Node = from_text(text)
            .map_err(|e| SqlError::internal(format!("the default of a type: {e}")))?;
        record_on_expression(s, own, &default, &[], DependencyType::Normal)?;
    }
    if form.typrelid.is_valid() {
        let relation = ObjectAddress::new(pg_class::RELATION_RELATION_ID, form.typrelid);
        // The row of a table is a part of it; the relation of a composite type is a part of the type.
        if new.relation_kind == pg_class::RELKIND_COMPOSITE_TYPE {
            record(s, relation, own, DependencyType::Internal)?;
        } else {
            record(s, own, relation, DependencyType::Internal)?;
        }
    }
    if form.typelem.is_valid() {
        let element = ObjectAddress::new(PgType::CATALOG, form.typelem);
        let how =
            if new.implicit_array { DependencyType::Internal } else { DependencyType::Normal };
        record(s, own, element, how)?;
    }
    Ok(())
}

/// The row of a new type of the user, with what most have.
pub(super) fn new_form(s: &Session, name: &str, schema: Oid) -> PgType {
    PgType {
        typname: name.to_owned(),
        typnamespace: schema,
        typowner: s.user,
        typlen: -1,
        typdelim: b',',
        typalign: TYPALIGN_INT,
        typstorage: TYPSTORAGE_PLAIN,
        typtypmod: -1,
        ..PgType::default()
    }
}

/// Makes the array of a type, which has the identifier the type says.
pub(super) fn add_array(s: &mut Session, element: &PgType) -> SqlResult<()> {
    let name = array_name(s, &element.typname, element.typnamespace)?;
    let double = element.typalign == TYPALIGN_DOUBLE;
    let form = PgType {
        oid: element.typarray,
        typtype: TYPTYPE_BASE,
        typcategory: TYPCATEGORY_ARRAY,
        typdelim: element.typdelim,
        typelem: element.oid,
        typinput: functions::F_ARRAY_IN,
        typoutput: functions::F_ARRAY_OUT,
        typreceive: functions::F_ARRAY_RECV,
        typsend: functions::F_ARRAY_SEND,
        typmodin: element.typmodin,
        typmodout: element.typmodout,
        typanalyze: functions::F_ARRAY_TYPANALYZE,
        typsubscript: functions::F_ARRAY_SUBSCRIPT_HANDLER,
        typalign: if double { TYPALIGN_DOUBLE } else { TYPALIGN_INT },
        typstorage: TYPSTORAGE_EXTENDED,
        typcollation: element.typcollation,
        ..new_form(s, &name, element.typnamespace)
    };
    create_type(s, NewType { form, implicit_array: true, ..NewType::default() }).map(|_| ())
}
