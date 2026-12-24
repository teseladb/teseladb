//! What a publication names: a relation or a schema.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL;
use teseladb_rel_core::ids::pg_class::{
    RELISPARTITION, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, RELPERSISTENCE_TEMP,
    RELPERSISTENCE_UNLOGGED,
};
use teseladb_rel_core::ids::pg_namespace;
use teseladb_rel_core::{Attribute, CacheId, Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Node, to_text};

use super::{publication, relation_row};
use crate::dependency::{
    DependencyType, check_types_of_expression, record, record_on_single_relation,
};
use crate::forms::{
    Form, PgClass, PgNamespace, PgPublication, PgPublicationNamespace, PgPublicationRel, Vector,
};
use crate::inherit::has_pending_detach;
use crate::lsyscache::{get_attnum, get_namespace_name};
use crate::namespace::{is_any_temp_namespace, is_temp_toast_namespace};
use crate::object::ObjectAddress;
use crate::object::address::relkind_not_supported;
use crate::syscache::is_system_class;

/// A relation that a publication is going to name, already open.
#[derive(Clone, Debug)]
pub struct NewRelation {
    /// The relation.
    pub relation: Rc<Relation>,
    /// Which of its rows are published, already analysed.
    pub filter: Option<Node>,
    /// The names of the columns that are published; none for all of them.
    pub columns: Vec<String>,
    /// Whether it is named to leave it out.
    pub except: bool,
}

fn invalid(text: String) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, text)
}

fn check_relation(s: &mut Session, new: &NewRelation) -> SqlResult<()> {
    let relation = &new.relation;
    let error = if new.except {
        // The message has the whole name in quotes, so its parts have none.
        let schema = get_namespace_name(s, relation.namespace)?.unwrap_or_default();
        let name = format!("{schema}.{}", relation.name);
        invalid(format!("cannot specify relation \"{name}\" in the publication EXCEPT clause"))
    } else {
        invalid(format!("cannot add relation \"{}\" to publication", relation.name))
    };
    if new.except && relation.row.bool(RELISPARTITION)? {
        if has_pending_detach(s, relation.oid)? {
            return Err(error
                .detail("This operation is not supported for partitions with an incomplete detach.")
                .hint(
                    "Use ALTER TABLE ... DETACH PARTITION ... FINALIZE to complete the pending \
                     detach operation.",
                ));
        }
        return Err(error.detail("This operation is not supported for individual partitions."));
    }
    let detail = if !matches!(relation.kind, RELKIND_RELATION | RELKIND_PARTITIONED_TABLE) {
        relkind_not_supported(relation.kind)
    } else if is_system_class(&PgClass::of(&relation.row)?) {
        "This operation is not supported for system tables.".to_owned()
    } else if relation.persistence == RELPERSISTENCE_TEMP {
        "This operation is not supported for temporary tables.".to_owned()
    } else if relation.persistence == RELPERSISTENCE_UNLOGGED {
        "This operation is not supported for unlogged tables.".to_owned()
    } else {
        return Ok(());
    };
    Err(error.detail(detail))
}

/// The numbers of the columns a publication names, in order. It fails for those that it cannot publish.
pub fn validate_columns(
    s: &mut Session,
    relation: &Relation,
    columns: &[String],
) -> SqlResult<Vec<i16>> {
    let mut found = Vec::with_capacity(columns.len());
    for name in columns {
        let number = get_attnum(s, relation.oid, name)?;
        if number == 0 {
            let text =
                format!("column \"{name}\" of relation \"{}\" does not exist", relation.name);
            return Err(SqlError::new(states::UNDEFINED_COLUMN, text));
        }
        let refused = if number < 0 {
            Some("system column")
        } else if relation.desc.attribute(number).is_some_and(is_virtual) {
            Some("virtual generated column")
        } else {
            None
        };
        if let Some(what) = refused {
            let text = format!("cannot use {what} \"{name}\" in publication column list");
            return Err(SqlError::new(states::INVALID_COLUMN_REFERENCE, text));
        }
        if found.contains(&number) {
            let text = format!("duplicate column \"{name}\" in publication column list");
            return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
        }
        found.push(number);
    }
    found.sort_unstable();
    Ok(found)
}

fn is_virtual(column: &Attribute) -> bool {
    column.generated == ATTRIBUTE_GENERATED_VIRTUAL
}

fn already_there(what: &str, name: &str, publication: &PgPublication) -> SqlError {
    let text =
        format!("{what} \"{name}\" is already member of publication \"{}\"", publication.pubname);
    SqlError::new(states::DUPLICATE_OBJECT, text)
}

/// Makes a publication name a relation. None if it did and that is not an error.
pub fn add_relation(
    s: &mut Session,
    to: Oid,
    new: &NewRelation,
    if_not_exists: bool,
) -> SqlResult<Option<ObjectAddress>> {
    let relation = new.relation.oid;
    let publication = publication(s, to)?;
    if relation_row(s, relation, to)?.is_some() {
        if if_not_exists {
            return Ok(None);
        }
        return Err(already_there("relation", &new.relation.name, &publication));
    }
    check_relation(s, new)?;
    let columns = validate_columns(s, &new.relation, &new.columns)?;
    let catalog = s.catalog();
    let oid = catalog.new_oid(s, PgPublicationRel::CATALOG)?;
    let row = PgPublicationRel {
        oid,
        prpubid: to,
        prrelid: relation,
        prexcept: new.except,
        prqual: new.filter.as_ref().map(to_text),
        prattrs: (!columns.is_empty()).then(|| Vector(columns.clone())),
    };
    catalog.insert(s, PgPublicationRel::CATALOG, row.row())?;
    let made = ObjectAddress::new(PgPublicationRel::CATALOG, oid);
    let on = ObjectAddress::new(PgPublication::CATALOG, to);
    record(s, made, on, DependencyType::Auto)?;
    record(s, made, ObjectAddress::new(PgClass::CATALOG, relation), DependencyType::Auto)?;
    if let Some(filter) = &new.filter {
        let user = s.user;
        check_types_of_expression(s, filter, relation, user)?;
        let how = DependencyType::Normal;
        record_on_single_relation(s, made, filter, relation, how, how, false)?;
    }
    for column in columns {
        record(s, made, ObjectAddress::column(relation, column), DependencyType::Normal)?;
    }
    Ok(Some(made))
}

fn check_schema(s: &mut Session, schema: Oid) -> SqlResult<()> {
    let is = |of: i32| schema == Oid(of as u32);
    let detail = if is(pg_namespace::PG_CATALOG_NAMESPACE)
        || is(pg_namespace::PG_TOAST_NAMESPACE)
        || is_temp_toast_namespace(s, schema)
    {
        "This operation is not supported for system schemas."
    } else if is_any_temp_namespace(s, schema)? {
        "Temporary schemas cannot be replicated."
    } else {
        return Ok(());
    };
    let name = get_namespace_name(s, schema)?.unwrap_or_default();
    Err(invalid(format!("cannot add schema \"{name}\" to publication")).detail(detail))
}

/// Makes a publication name a schema. None if it did and that is not an error.
pub fn add_schema(
    s: &mut Session,
    to: Oid,
    schema: Oid,
    if_not_exists: bool,
) -> SqlResult<Option<ObjectAddress>> {
    let publication = publication(s, to)?;
    let keys = [schema.into(), to.into()];
    if s.lookup(CacheId::Publicationnamespacemap, &keys)?.is_some() {
        if if_not_exists {
            return Ok(None);
        }
        let name = get_namespace_name(s, schema)?.unwrap_or_default();
        return Err(already_there("schema", &name, &publication));
    }
    check_schema(s, schema)?;
    let catalog = s.catalog();
    let oid = catalog.new_oid(s, PgPublicationNamespace::CATALOG)?;
    let row = PgPublicationNamespace { oid, pnpubid: to, pnnspid: schema };
    catalog.insert(s, PgPublicationNamespace::CATALOG, row.row())?;
    let made = ObjectAddress::new(PgPublicationNamespace::CATALOG, oid);
    for on in [
        ObjectAddress::new(PgPublication::CATALOG, to),
        ObjectAddress::new(PgNamespace::CATALOG, schema),
    ] {
        record(s, made, on, DependencyType::Auto)?;
    }
    Ok(Some(made))
}
