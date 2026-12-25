//! What a table needs to be published and to take what others publish. Translated from `CheckCmdReplicaIdentity` and
//! `CheckSubscriptionTargetRel` of executor/execReplication.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgClass};
use teseladb_rel_catalog::is_system_class;
use teseladb_rel_catalog::object::address::relkind_not_supported;
use teseladb_rel_catalog::relcache::key_indexes;
use teseladb_rel_core::ids::{pg_class, pg_publication};
use teseladb_rel_core::{CacheId, Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::CmdType;

/// What a change needs of the publications of a table that send it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Published {
    /// Whether some publication of the table sends it.
    pub sent: bool,
    /// Whether the columns that the filters of rows read are of the identity of the rows.
    pub filters: bool,
    /// Whether the lists of columns have those of the identity.
    pub columns: bool,
    /// Whether the generated columns of the identity are sent.
    pub generated: bool,
}

/// What no publication needs.
const NOT_SENT: Published =
    Published { sent: false, filters: true, columns: true, generated: true };

/// Gives what the publications of a table need of its updates or of its deletes (`RelationBuildPublicationDesc`).
pub type Publications = fn(&mut Session, &Rc<Relation>, CmdType) -> SqlResult<Published>;

/// Who knows the publications.
#[derive(Clone, Copy)]
pub struct Publishing(pub Publications);

impl Default for Publishing {
    fn default() -> Publishing {
        Publishing(only_none)
    }
}

/// The version of the catalogs at which there was no publication.
#[derive(Default)]
struct NoneAt(Option<u64>);

/// For a session that nobody told who knows the publications: it can only say that there is none.
fn only_none(s: &mut Session, rel: &Rc<Relation>, _: CmdType) -> SqlResult<Published> {
    let version = s.catalog().version(s);
    if s.slot::<NoneAt>().0 == Some(version) {
        return Ok(NOT_SENT);
    }
    if !s.catalog().known(s, pg_publication::PUBLICATION_RELATION_ID, &[])?.is_empty() {
        let message = format!("the publications of table \"{}\" cannot be read", rel.name);
        return Err(SqlError::unsupported(message));
    }
    s.slot::<NoneAt>().0 = Some(version);
    Ok(NOT_SENT)
}

/// Fails for an update or a delete that the publications of the table could not send.
pub(crate) fn check_command_identity(
    s: &mut Session,
    rel: &Rc<Relation>,
    command: CmdType,
) -> SqlResult<()> {
    let (what, doing, sends) = match command {
        CmdType::CmdUpdate => ("update", "updating", "updates"),
        CmdType::CmdDelete => ("delete from", "deleting from", "deletes"),
        _ => return Ok(()),
    };
    // The rows of a table with partitions are in them.
    if rel.kind == pg_class::RELKIND_PARTITIONED_TABLE {
        return Ok(());
    }
    let published = (s.slot::<Publishing>().0)(s, rel, command)?;
    let wrong = if !published.filters {
        "Column used in the publication WHERE expression is not part of the replica identity."
    } else if !published.columns {
        "Column list used by the publication does not cover the replica identity."
    } else if !published.generated {
        "Replica identity must not contain unpublished generated columns."
    } else {
        ""
    };
    let name = &rel.name;
    if !wrong.is_empty() {
        let message = format!("cannot {what} table \"{name}\"");
        return Err(SqlError::new(states::INVALID_COLUMN_REFERENCE, message).detail(wrong));
    }
    if !published.sent
        || rel.row.char(pg_class::RELREPLIDENT)? == pg_class::REPLICA_IDENTITY_FULL
        || key_indexes(s, rel)?.1.is_valid()
    {
        return Ok(());
    }
    let message = format!(
        "cannot {what} table \"{name}\" because it does not have a replica identity and publishes {sends}"
    );
    let hint = format!("To enable {doing} the table, set REPLICA IDENTITY using ALTER TABLE.");
    Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message).hint(hint))
}

/// Fails for a relation that cannot take the changes of one of another server, of kind `source`. The names are those the
/// other server gives.
pub fn check_subscription_target(
    s: &mut Session,
    relation: Oid,
    source: u8,
    (schema, name): (&str, &str),
) -> SqlResult<()> {
    use pg_class::{
        RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, RELKIND_SEQUENCE, RELPERSISTENCE_TEMP,
    };
    let row = s.need(CacheId::Reloid, &[relation.into()])?;
    let class = PgClass::of(&row)?;
    let kind = class.relkind;
    let refused = |detail: String| {
        let message =
            format!("cannot use relation \"{schema}.{name}\" as logical replication target");
        Err(SqlError::new(states::WRONG_OBJECT_TYPE, message).detail(detail))
    };
    if ![RELKIND_RELATION, RELKIND_PARTITIONED_TABLE, RELKIND_SEQUENCE].contains(&kind) {
        return refused(relkind_not_supported(kind));
    }
    if is_system_class(&class) {
        return refused("This operation is not supported for system tables.".to_owned());
    }
    if class.relpersistence == RELPERSISTENCE_TEMP {
        return refused("This operation is not supported for temporary tables.".to_owned());
    }
    if (kind == RELKIND_SEQUENCE) != (source == RELKIND_SEQUENCE) {
        let noun = |kind| if kind == RELKIND_SEQUENCE { "sequence" } else { "table" };
        let message = format!(
            "relation \"{schema}.{name}\" type mismatch: source \"{}\", target \"{}\"",
            noun(source),
            noun(kind)
        );
        return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message));
    }
    Ok(())
}
