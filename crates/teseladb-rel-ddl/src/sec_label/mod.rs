//! Translated from commands/seclabel.c of the reference (see NOTICE): the security labels of the objects.

use teseladb_rel_catalog::dependency::is_shared;
use teseladb_rel_catalog::forms::{Form, PgSeclabel, PgShseclabel};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::{pg_seclabel as l, pg_shseclabel as sl};
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ObjectType, SecLabelStmt};

use crate::comment::labelled;
use crate::rows::{add, erase};

/// Fails for a label that an object cannot have; `None` takes away the one it has.
pub type CheckLabel = fn(&mut Session, ObjectAddress, Option<&str>) -> SqlResult<()>;

/// Who gives a meaning to the labels, by name. In a slot of the session, where the library of an extension puts its own:
/// `register_label_provider`.
#[derive(Clone, Default)]
pub struct LabelProviders(pub Vec<(String, CheckLabel)>);

fn invalid(text: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, text)
}

/// `SECURITY LABEL`.
pub fn security_label(s: &mut Session, stmt: &SecLabelStmt) -> SqlResult<ObjectAddress> {
    let known = s.slot::<LabelProviders>().0.clone();
    let (provider, check) = match (&stmt.provider, &known[..]) {
        (None, []) => return Err(invalid("no security label providers have been loaded")),
        (None, [only]) => only,
        (None, _) => {
            let text =
                "must specify provider when multiple security label providers have been loaded";
            return Err(invalid(text));
        }
        (Some(name), known) => known
            .iter()
            .find(|(known, _)| known == name)
            .ok_or_else(|| invalid(format!("security label provider \"{name}\" is not loaded")))?,
    };
    if !supports(stmt.objtype) {
        let text = "security labels are not supported for this type of object";
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    let named = stmt.object.as_ref();
    let named = named.ok_or_else(|| SqlError::internal("the command has no object"))?;
    let of = labelled(s, stmt.objtype, named, "security label")?;
    let label = stmt.label.as_deref();
    check(s, of, label)?;
    set_label(s, of, provider, label)?;
    Ok(of)
}

/// Whether the objects of a kind can have labels.
fn supports(kind: ObjectType) -> bool {
    use ObjectType as K;
    matches!(
        kind,
        K::ObjectAggregate
            | K::ObjectColumn
            | K::ObjectDatabase
            | K::ObjectDomain
            | K::ObjectEventTrigger
            | K::ObjectForeignTable
            | K::ObjectFunction
            | K::ObjectLanguage
            | K::ObjectLargeobject
            | K::ObjectMatview
            | K::ObjectProcedure
            | K::ObjectPublication
            | K::ObjectRole
            | K::ObjectRoutine
            | K::ObjectSchema
            | K::ObjectSequence
            | K::ObjectSubscription
            | K::ObjectTable
            | K::ObjectTablespace
            | K::ObjectType
            | K::ObjectView
    )
}

/// Puts the label of a provider on an object, in the place of the one it had, or takes it away.
pub fn set_label(
    s: &mut Session,
    of: ObjectAddress,
    provider: &str,
    label: Option<&str>,
) -> SqlResult<()> {
    if is_shared(of.catalog) {
        let filter = [
            (sl::OBJOID, of.object.into()),
            (sl::CLASSOID, of.catalog.into()),
            (sl::PROVIDER, provider.into()),
        ];
        erase(s, PgShseclabel::CATALOG, &filter)?;
        let Some(label) = label else { return Ok(()) };
        let form = PgShseclabel {
            objoid: of.object,
            classoid: of.catalog,
            provider: provider.to_owned(),
            label: label.to_owned(),
        };
        return add(s, &form);
    }
    let filter = [
        (l::OBJOID, of.object.into()),
        (l::CLASSOID, of.catalog.into()),
        (l::OBJSUBID, of.sub.into()),
        (l::PROVIDER, provider.into()),
    ];
    erase(s, PgSeclabel::CATALOG, &filter)?;
    let Some(label) = label else { return Ok(()) };
    let form = PgSeclabel {
        objoid: of.object,
        classoid: of.catalog,
        objsubid: of.sub,
        provider: provider.to_owned(),
        label: label.to_owned(),
    };
    add(s, &form)
}
