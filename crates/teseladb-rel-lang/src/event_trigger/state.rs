//! Translated from commands/event_trigger.c of the reference (see NOTICE): what the commands do, kept for the functions of
//! the triggers to ask.

use teseladb_rel_catalog::dependency::{CurrentExtension, Dropped};
use teseladb_rel_catalog::describe::{Identity, attrdef_column, identity, object_type};
use teseladb_rel_catalog::forms::*;
use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_catalog::namespace::{is_any_temp_namespace, is_temp_namespace};
use teseladb_rel_catalog::object::{ObjectAddress, property};
use teseladb_rel_catalog::syscache::object_row;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::hooks::CommandTag;
use teseladb_rel_nodes::{AlterDefaultPrivilegesStmt, Node, ObjectType};

/// What a command did.
#[derive(Clone, Debug)]
pub(super) enum What {
    /// Something to an object.
    Object(ObjectAddress),
    /// Something to the privileges of objects of a kind, whose name is here.
    Privileges(&'static str),
}

/// A command that was run.
#[derive(Clone, Debug)]
pub(super) struct Collected {
    pub what: What,
    pub tag: &'static str,
    /// Whether the script of an extension ran it.
    pub in_extension: bool,
}

/// An object that is being dropped.
#[derive(Clone, Debug, Default)]
pub(super) struct Gone {
    pub address: ObjectAddress,
    pub original: bool,
    pub normal: bool,
    pub temporary: bool,
    pub kind: String,
    pub schema: Option<String>,
    pub name: Option<String>,
    pub identity: Identity,
}

/// An `ALTER TABLE` that is running.
#[derive(Clone, Debug)]
struct Altering {
    command: Collected,
    relation: Oid,
    /// Whether it did something.
    changed: bool,
}

/// What a command of the client, or of a function, does.
#[derive(Clone, Debug, Default)]
pub(super) struct Query {
    pub gone: Vec<Gone>,
    pub in_drop: bool,
    /// The table that will be written again, and why.
    pub rewriting: Option<(Oid, i32)>,
    pub commands: Vec<Collected>,
    inhibited: bool,
    altering: Vec<Altering>,
}

/// The commands that are running, each one from a function of the one before.
#[derive(Clone, Debug, Default)]
pub(super) struct Running(pub Vec<Query>);

/// Starts to keep what a command does.
pub(super) fn begin(s: &mut Session) {
    let running = &mut s.slot::<Running>().0;
    let inhibited = running.last().is_some_and(|q| q.inhibited);
    running.push(Query { inhibited, ..Query::default() });
}

pub(super) fn end(s: &mut Session) {
    s.slot::<Running>().0.pop();
}

/// The command that is running, if some trigger may ask what it does.
pub(super) fn current(s: &mut Session) -> Option<&mut Query> {
    s.slot::<Running>().0.last_mut()
}

fn collecting(s: &mut Session) -> Option<&mut Query> {
    current(s).filter(|q| !q.inhibited)
}

/// Whether there are event triggers for the commands over a kind of object: not over those of the whole cluster, nor over
/// the event triggers.
pub fn supports_kind(kind: ObjectType) -> bool {
    !matches!(
        kind,
        ObjectType::ObjectDatabase
            | ObjectType::ObjectTablespace
            | ObjectType::ObjectRole
            | ObjectType::ObjectParameterAcl
            | ObjectType::ObjectEventTrigger
    )
}

/// The same of an object.
pub fn supports_object(object: ObjectAddress) -> bool {
    ![
        PgDatabase::CATALOG,
        PgTablespace::CATALOG,
        PgAuthid::CATALOG,
        PgAuthMembers::CATALOG,
        PgParameterAcl::CATALOG,
        PgEventTrigger::CATALOG,
    ]
    .contains(&object.catalog)
}

fn kept(s: &mut Session, what: What, command: &Node) -> Collected {
    let tag = s.slot::<CommandTag>().0;
    let in_extension = s.slot::<CurrentExtension>().0.is_some();
    Collected { what, tag: tag(command), in_extension }
}

/// Tells of an object a command made or changed. The object with the invalid identifier is none.
pub fn collect(
    s: &mut Session,
    object: ObjectAddress,
    _: ObjectAddress,
    command: &Node,
) -> SqlResult<()> {
    if collecting(s).is_some() && object.object.is_valid() {
        let command = kept(s, What::Object(object), command);
        collecting(s).into_iter().for_each(|q| q.commands.push(command.clone()));
    }
    Ok(())
}

/// Starts to tell of an `ALTER TABLE`, or of a command that is run as one.
pub fn alter_table_start(s: &mut Session, command: &Node) {
    if collecting(s).is_some() {
        let command = kept(s, What::Object(ObjectAddress::default()), command);
        let altering = Altering { command, relation: Oid::INVALID, changed: false };
        collecting(s).into_iter().for_each(|q| q.altering.push(altering.clone()));
    }
}

/// Tells the relation it changes.
pub fn alter_table_relation(s: &mut Session, relation: Oid) {
    if let Some(altering) = collecting(s).and_then(|q| q.altering.last_mut()) {
        altering.relation = relation;
    }
}

/// Tells that one of its actions is done.
pub fn alter_table_change(s: &mut Session) {
    if let Some(altering) = collecting(s).and_then(|q| q.altering.last_mut()) {
        altering.changed = true;
    }
}

/// Ends it. If it did nothing, nobody hears of it.
pub fn alter_table_end(s: &mut Session) {
    let Some(query) = collecting(s) else { return };
    if let Some(Altering { command, relation, changed: true }) = query.altering.pop() {
        let what = What::Object(ObjectAddress::new(PgClass::CATALOG, relation));
        query.commands.push(Collected { what, ..command });
    }
}

/// The name of a kind of object in what is told of its privileges.
fn grant_name(kind: ObjectType) -> SqlResult<&'static str> {
    Ok(match kind {
        ObjectType::ObjectColumn => "COLUMN",
        ObjectType::ObjectTable => "TABLE",
        ObjectType::ObjectSequence => "SEQUENCE",
        ObjectType::ObjectDatabase => "DATABASE",
        ObjectType::ObjectDomain => "DOMAIN",
        ObjectType::ObjectFdw => "FOREIGN DATA WRAPPER",
        ObjectType::ObjectForeignServer => "FOREIGN SERVER",
        ObjectType::ObjectFunction => "FUNCTION",
        ObjectType::ObjectLanguage => "LANGUAGE",
        ObjectType::ObjectLargeobject => "LARGE OBJECT",
        ObjectType::ObjectSchema => "SCHEMA",
        ObjectType::ObjectParameterAcl => "PARAMETER",
        ObjectType::ObjectProcedure => "PROCEDURE",
        ObjectType::ObjectRoutine => "ROUTINE",
        ObjectType::ObjectTablespace => "TABLESPACE",
        ObjectType::ObjectType => "TYPE",
        _ => return Err(unsupported(kind)),
    })
}

/// The same for the privileges of the objects to come.
fn default_name(kind: ObjectType) -> SqlResult<&'static str> {
    Ok(match kind {
        ObjectType::ObjectColumn => "COLUMNS",
        ObjectType::ObjectTable => "TABLES",
        ObjectType::ObjectSequence => "SEQUENCES",
        ObjectType::ObjectDatabase => "DATABASES",
        ObjectType::ObjectDomain => "DOMAINS",
        ObjectType::ObjectFdw => "FOREIGN DATA WRAPPERS",
        ObjectType::ObjectForeignServer => "FOREIGN SERVERS",
        ObjectType::ObjectFunction => "FUNCTIONS",
        ObjectType::ObjectLanguage => "LANGUAGES",
        ObjectType::ObjectLargeobject => "LARGE OBJECTS",
        ObjectType::ObjectSchema => "SCHEMAS",
        ObjectType::ObjectProcedure => "PROCEDURES",
        ObjectType::ObjectRoutine => "ROUTINES",
        ObjectType::ObjectTablespace => "TABLESPACES",
        ObjectType::ObjectType => "TYPES",
        _ => return Err(unsupported(kind)),
    })
}

fn unsupported(kind: ObjectType) -> SqlError {
    SqlError::internal(format!("unsupported object type: {}", kind as i32))
}

/// Tells of a `GRANT` or a `REVOKE` over objects of a kind.
pub fn collect_grant(s: &mut Session, is_grant: bool, kind: ObjectType) -> SqlResult<()> {
    let in_extension = s.slot::<CurrentExtension>().0.is_some();
    let Some(query) = collecting(s) else { return Ok(()) };
    let tag = if is_grant { "GRANT" } else { "REVOKE" };
    let what = What::Privileges(grant_name(kind)?);
    query.commands.push(Collected { what, tag, in_extension });
    Ok(())
}

/// Tells of an `ALTER DEFAULT PRIVILEGES`.
pub fn collect_default_privileges(
    s: &mut Session,
    stmt: &AlterDefaultPrivilegesStmt,
) -> SqlResult<()> {
    let in_extension = s.slot::<CurrentExtension>().0.is_some();
    let Some(query) = collecting(s) else { return Ok(()) };
    let kind = stmt.action.as_ref().map_or(ObjectType::ObjectTable, |a| a.objtype);
    let what = What::Privileges(default_name(kind)?);
    query.commands.push(Collected { what, tag: "ALTER DEFAULT PRIVILEGES", in_extension });
    Ok(())
}

/// Runs a command that says nothing of its steps, as the refresh of a materialized view.
pub fn inhibited<T>(
    s: &mut Session,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let set = |s: &mut Session, inhibited| {
        current(s).into_iter().for_each(|q| q.inhibited = inhibited);
    };
    set(s, true);
    let result = run(s);
    set(s, false);
    result
}

/// Keeps the objects a command is about to drop: `Droppers::watch`.
pub fn dropped(s: &mut Session, objects: &[Dropped]) -> SqlResult<()> {
    for object in objects {
        if current(s).is_some() && supports_object(object.address) {
            let Some(gone) = gone(s, object)? else { continue };
            current(s).into_iter().for_each(|q| q.gone.push(gone.clone()));
        }
    }
    Ok(())
}

/// What is told of an object. Nothing of those of the temporary schemas of other sessions.
fn gone(s: &mut Session, object: &Dropped) -> SqlResult<Option<Gone>> {
    let &Dropped { address, original, normal } = object;
    let mut gone = Gone { address, original, normal, ..Gone::default() };
    let told = match address.catalog {
        PgNamespace::CATALOG => {
            gone.temporary = is_temp_namespace(s, address.object);
            gone.name = get_namespace_name(s, address.object)?;
            gone.temporary || !is_any_temp_namespace(s, address.object)?
        }
        // These have the schema of their table, and no name of their own.
        PgAttrdef::CATALOG => match attrdef_column(s, address.object)? {
            Some(column) => place(s, column, &mut gone)?,
            None => true,
        },
        PgTrigger::CATALOG | PgPolicy::CATALOG => {
            let row = object_row(s, address.catalog, address.object)?;
            let table = match row {
                Some(row) if address.catalog == PgTrigger::CATALOG => PgTrigger::of(&row)?.tgrelid,
                Some(row) => PgPolicy::of(&row)?.polrelid,
                None => Oid::INVALID,
            };
            !table.is_valid() || place(s, ObjectAddress::column(table, 1), &mut gone)?
        }
        _ => place(s, address, &mut gone)?,
    };
    if !told {
        return Ok(None);
    }
    gone.identity = identity(s, address, false)?.unwrap_or_default();
    gone.kind = object_type(s, address, false)?;
    Ok(Some(gone))
}

/// Writes the schema and the name of an object. `false` when it is of the temporary schema of another session.
fn place(s: &mut Session, object: ObjectAddress, gone: &mut Gone) -> SqlResult<bool> {
    let Some(of) = property(object.catalog) else { return Ok(true) };
    let Some(row) = object_row(s, object.catalog, object.object)? else { return Ok(true) };
    if let Some(column) = of.namespace_column()
        && row.get(column).is_some()
    {
        let schema = row.oid(column)?;
        if is_temp_namespace(s, schema) {
            gone.schema = Some("pg_temp".to_owned());
            gone.temporary = true;
        } else if is_any_temp_namespace(s, schema)? {
            return Ok(false);
        } else {
            gone.schema = get_namespace_name(s, schema)?;
        }
    }
    if of.unique_name
        && object.sub == 0
        && let Some(column) = of.name_column()
        && row.get(column).is_some()
    {
        gone.name = Some(row.str(column)?.to_owned());
    }
    Ok(true)
}
