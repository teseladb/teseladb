//! Translated from catalog/dependency.c of the reference (see NOTICE): the end of an object and of what depends on it.

use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::*;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Datum, HashMap, Oid, Session, SqlError, SqlResult, states};

use super::{
    CurrentExtension, DependencyType, compare, delete_shared_records, depender, is_pinned,
    is_shared, large_object, referenced, remove, rows_of, rows_on,
};
use crate::describe::description;
use crate::forms::PgDepend;
use crate::object::{ObjectAddress, property};
use crate::syscache::object_row;
use crate::{increment, lock};

/// How some objects go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Deletion {
    /// What depends on them goes too; without it, that is an error.
    pub cascade: bool,
    /// It is a step of another command: no event trigger hears of it.
    pub internal: bool,
    /// An index goes in steps that let others write.
    pub concurrently: bool,
    /// The strength of the lock is that of `concurrently`, without its steps.
    pub concurrent_lock: bool,
    /// Nobody is told what else goes.
    pub quietly: bool,
    /// The objects asked for stay: only what depends on them goes.
    pub skip_original: bool,
    /// An extension may lose its members.
    pub skip_extensions: bool,
}

/// An object that is about to go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dropped {
    /// The object.
    pub address: ObjectAddress,
    /// Whether the command named it.
    pub original: bool,
    /// Whether it goes because of a normal dependency.
    pub normal: bool,
}

/// Takes the rows of an object out of its catalogs, and nothing else.
pub type DropRows = fn(&mut Session, ObjectAddress, Deletion) -> SqlResult<()>;

/// The slot of the session with what each kind of object needs to go. Those of which only one row is known need nothing
/// here. The crate of a command fills those of its own.
#[derive(Clone, Default)]
pub struct Droppers {
    /// By the catalog of the object.
    pub by_catalog: HashMap<Oid, DropRows>,
    /// Who keeps the objects a command drops, for the triggers of events.
    pub watch: Option<fn(&mut Session, &[Dropped]) -> SqlResult<()>>,
}

const ORIGINAL: u32 = 1;
const NORMAL: u32 = 2;
const AUTO: u32 = 4;
const INTERNAL: u32 = 8;
const PARTITION: u32 = 16;
const EXTENSION: u32 = 32;
/// It holds the object that was asked for.
const REVERSE: u32 = 64;
const IS_PART: u32 = 128;
/// It is a part of an object that goes whole.
const SUBOBJECT: u32 = 256;

/// How many objects a message names.
const REPORTED: usize = 100;

/// An object that goes, or that is being looked at.
#[derive(Clone, Copy, Debug)]
struct Target {
    address: ObjectAddress,
    flags: u32,
    /// The object because of which it goes.
    because: Option<ObjectAddress>,
}

/// Whether an object, or the whole of which it is a part, is in a list; what is found gets some flags more.
fn present<'a>(
    object: ObjectAddress,
    flags: u32,
    list: impl Iterator<Item = &'a mut Target>,
) -> bool {
    let mut found = false;
    for known in list {
        let other = known.address;
        if (object.catalog, object.object) != (other.catalog, other.object) {
            continue;
        }
        if object.sub == other.sub {
            known.flags |= flags;
            found = true;
        } else if other.sub == 0 {
            // It goes with the whole, whatever takes the whole.
            found = true;
        } else if object.sub == 0 && flags != 0 {
            // The whole is on its way: its part needs no line of its own.
            known.flags |= flags | SUBOBJECT;
        }
    }
    found
}

/// Locks an object that is to go.
pub fn lock_to_drop(s: &mut Session, object: ObjectAddress, how: Deletion) -> SqlResult<()> {
    let relation = object.catalog == pg_class::RELATION_RELATION_ID;
    let mode = if relation && how.concurrently {
        lock::SHARE_UPDATE_EXCLUSIVE
    } else {
        lock::ACCESS_EXCLUSIVE
    };
    s.txn().lock_table(s, object.object, mode, WaitPolicy::Block).map(|_| ())
}

/// Releases the lock of an object that is not to go after all.
pub fn unlock_to_drop(s: &mut Session, object: ObjectAddress) {
    s.txn().unlock_table(s, object.object, lock::ACCESS_EXCLUSIVE);
}

fn name(s: &mut Session, object: ObjectAddress) -> SqlResult<String> {
    Ok(description(s, object, false)?.unwrap_or_default())
}

fn still_needed(text: String) -> SqlError {
    SqlError::new(states::DEPENDENT_OBJECTS_STILL_EXIST, text)
}

fn required(s: &mut Session, object: ObjectAddress, by: ObjectAddress) -> SqlResult<SqlError> {
    let other = name(s, by)?;
    let text = format!("cannot drop {} because {other} requires it", name(s, object)?);
    Ok(still_needed(text).hint(format!("You can drop {other} instead.")))
}

fn unknown(s: &mut Session, letter: u8, object: ObjectAddress) -> SqlResult<SqlError> {
    let what = name(s, object)?;
    let letter = char::from(letter);
    Ok(SqlError::internal(format!("unrecognized dependency type '{letter}' for {what}")))
}

/// The search of all that goes.
struct Search<'a> {
    s: &'a mut Session,
    how: Deletion,
    /// The objects of the command, when it names several.
    pending: &'a [ObjectAddress],
    /// What goes, each after what depends on it.
    targets: Vec<Target>,
    /// The objects being looked at, from the one asked for.
    stack: Vec<Target>,
}

/// What came of looking at what an object depends on.
enum Owner {
    /// It is dealt with already.
    Done,
    /// It can go; if it is a piece of a partitioned object, by this one.
    Free(u32, Option<ObjectAddress>),
}

impl Search<'_> {
    fn find(&mut self, object: ObjectAddress, flags: u32) -> SqlResult<()> {
        if present(object, flags, self.stack.iter_mut().rev()) {
            return Ok(());
        }
        self.s.check_stack()?;
        if present(object, flags, self.targets.iter_mut()) {
            return Ok(());
        }
        if is_pinned(object.catalog, object.object) {
            let what = name(self.s, object)?;
            return Err(still_needed(format!(
                "cannot drop {what} because it is required by the database system"
            )));
        }
        let Owner::Free(flags, partitioned) = self.owner(object, flags)? else { return Ok(()) };
        let dependents = self.dependents(object)?;
        self.stack.push(Target { address: object, flags, because: None });
        for (dependent, flags) in dependents {
            self.find(dependent, flags)?;
        }
        let Some(own) = self.stack.pop() else {
            return Err(SqlError::internal("the stack of a deletion is empty"));
        };
        let because = if own.flags & IS_PART != 0 {
            partitioned
        } else {
            self.stack.last().map(|t| t.address)
        };
        self.targets.push(Target { because, ..own });
        Ok(())
    }

    /// Looks for the object this one is a part of. When what led here is that object, all is well; when it is another, it
    /// is that object that goes, with this one; when the command asked for this one, it is an error.
    fn owner(&mut self, object: ObjectAddress, mut flags: u32) -> SqlResult<Owner> {
        let (mut owner, mut partitioned) = (None, None);
        let rows = rows_of(self.s, object)?;
        for row in &rows {
            let other = referenced(row);
            // A part of the object that depends on another.
            let whole = object.sub == 0;
            if whole && (other.catalog, other.object) == (object.catalog, object.object) {
                continue;
            }
            match row.deptype {
                b'n' | b'a' | b'x' => {}
                b'e' if self.how.skip_extensions || self.is_current(other) => {}
                b'e' | b'i' if self.stack.is_empty() => {
                    // The command drops the owner too: this one waits for its turn.
                    if self.pending.iter().any(|p| {
                        (p.catalog, p.object) == (other.catalog, other.object)
                            && (p.sub == other.sub || p.sub == 0)
                    }) {
                        unlock_to_drop(self.s, object);
                        return Ok(Owner::Done);
                    }
                    if owner.is_none() || row.deptype == DependencyType::Extension.letter() {
                        owner = Some(other);
                    }
                }
                b'e' | b'i' => {
                    if present(other, 0, self.stack.iter_mut().rev()) {
                        continue;
                    }
                    unlock_to_drop(self.s, object);
                    lock_to_drop(self.s, other, Deletion::default())?;
                    if !rows_of(self.s, object)?.contains(row) {
                        unlock_to_drop(self.s, other);
                        return Ok(Owner::Done);
                    }
                    self.find(other, REVERSE)?;
                    if !present(object, flags, self.targets.iter_mut()) {
                        let (other, own) = (name(self.s, other)?, name(self.s, object)?);
                        return Err(SqlError::internal(format!(
                            "deletion of owning object {other} failed to delete {own}"
                        )));
                    }
                    return Ok(Owner::Done);
                }
                b'P' => {
                    flags |= IS_PART;
                    partitioned = Some(other);
                }
                b'S' => {
                    if flags & IS_PART == 0 {
                        partitioned = Some(other);
                    }
                    flags |= IS_PART;
                }
                letter => return Err(unknown(self.s, letter, object)?),
            }
        }
        match owner {
            Some(owner) => Err(required(self.s, object, partitioned.unwrap_or(owner))?),
            None => Ok(Owner::Free(flags, partitioned)),
        }
    }

    /// The script of an extension can drop what is of the extension.
    fn is_current(&mut self, other: ObjectAddress) -> bool {
        let current = self.s.slot::<CurrentExtension>().0;
        other.catalog == pg_extension::EXTENSION_RELATION_ID && current == Some(other.object)
    }

    /// What depends on an object, the newest first.
    fn dependents(&mut self, object: ObjectAddress) -> SqlResult<Vec<(ObjectAddress, u32)>> {
        let mut out = Vec::new();
        for row in rows_on(self.s, object)? {
            let other = depender(&row);
            let whole = object.sub == 0;
            if whole && (other.catalog, other.object) == (object.catalog, object.object) {
                continue;
            }
            lock_to_drop(self.s, other, Deletion::default())?;
            if !self.is_there(&row)? {
                unlock_to_drop(self.s, other);
                continue;
            }
            // What is of the whole cluster cannot go with what is of a database.
            if is_shared(other.catalog) {
                let (own, other) = (name(self.s, object)?, name(self.s, other)?);
                let text = format!("cannot drop {own} because {other} depends on it");
                return Err(still_needed(text).hint(format!("Drop {other} first.")));
            }
            let flags = match row.deptype {
                b'n' => NORMAL,
                b'a' | b'x' => AUTO,
                b'i' => INTERNAL,
                b'P' | b'S' => PARTITION,
                b'e' => EXTENSION,
                letter => return Err(unknown(self.s, letter, object)?),
            };
            out.push((other, flags));
        }
        out.sort_by(|a, b| compare(&a.0, &b.0));
        Ok(out)
    }

    fn is_there(&mut self, row: &PgDepend) -> SqlResult<bool> {
        Ok(rows_of(self.s, depender(row))?.contains(row))
    }
}

/// Takes an object away with what depends on it, if `how` lets it.
pub fn drop_object(s: &mut Session, object: ObjectAddress, how: Deletion) -> SqlResult<()> {
    lock_to_drop(s, object, Deletion::default())?;
    let mut search = Search { s, how, pending: &[], targets: Vec::new(), stack: Vec::new() };
    search.find(object, ORIGINAL)?;
    let targets = search.targets;
    report(s, &targets, how, Some(object))?;
    drop_targets(s, &targets, how)
}

/// The same with several objects at once: that one depends on another of them is no matter.
pub fn drop_objects(s: &mut Session, objects: &[ObjectAddress], how: Deletion) -> SqlResult<()> {
    if objects.is_empty() {
        return Ok(());
    }
    let mut search = Search { s, how, pending: objects, targets: Vec::new(), stack: Vec::new() };
    for object in objects {
        lock_to_drop(search.s, *object, how)?;
        search.find(*object, ORIGINAL)?;
    }
    let targets = search.targets;
    let only = if let [one] = objects { Some(*one) } else { None };
    report(s, &targets, how, only)?;
    drop_targets(s, &targets, how)
}

/// The lines of a message: the first hundred, and how many more there are.
#[derive(Default)]
struct Lines {
    first: Vec<String>,
    others: usize,
}

impl Lines {
    fn add(&mut self, line: String) {
        if self.first.len() < REPORTED {
            self.first.push(line);
        } else {
            self.others += 1;
        }
    }

    fn detail(&self) -> String {
        let mut text = self.first.join("\n");
        if self.others > 0 {
            let noun = if self.others == 1 { "object" } else { "objects" };
            text += &format!("\nand {} other {noun} (see server log for list)", self.others);
        }
        text
    }
}

/// Tells what else goes, or why nothing can.
fn report(
    s: &mut Session,
    targets: &[Target],
    how: Deletion,
    asked: Option<ObjectAddress>,
) -> SqlResult<()> {
    // A piece of a partitioned object goes only with the whole or with its table.
    let alone = |t: &&Target| t.flags & IS_PART != 0 && t.flags & PARTITION == 0;
    if let Some(piece) = targets.iter().find(alone) {
        return Err(required(s, piece.address, piece.because.unwrap_or_default())?);
    }
    if how.cascade && how.quietly {
        return Ok(());
    }
    let (mut lines, mut fails) = (Lines::default(), false);
    for target in targets.iter().rev() {
        let along = ORIGINAL | SUBOBJECT | AUTO | INTERNAL | PARTITION | EXTENSION;
        if target.flags & along != 0 {
            continue;
        }
        let Some(what) = description(s, target.address, false)? else { continue };
        if how.cascade {
            lines.add(format!("drop cascades to {what}"));
            continue;
        }
        fails = true;
        match target.because.map(|b| description(s, b, false)).transpose()?.flatten() {
            Some(other) => lines.add(format!("{what} depends on {other}")),
            None => lines.others += 1,
        }
    }
    if fails {
        let text = match asked {
            Some(asked) => {
                format!("cannot drop {} because other objects depend on it", name(s, asked)?)
            }
            None => "cannot drop desired object(s) because other objects depend on them".to_owned(),
        };
        return Err(still_needed(text)
            .detail(lines.detail())
            .hint("Use DROP ... CASCADE to drop the dependent objects too."));
    }
    let severity = if how.quietly { Severity::Debug(2) } else { Severity::Notice };
    let notice = |text| SqlError::message(severity, states::SUCCESSFUL_COMPLETION, text);
    match lines.first.len() + lines.others {
        0 => {}
        1 => s.notice(notice(lines.detail())),
        count => {
            let text = format!("drop cascades to {count} other objects");
            s.notice(notice(text).detail(lines.detail()));
        }
    }
    Ok(())
}

fn drop_targets(s: &mut Session, targets: &[Target], how: Deletion) -> SqlResult<()> {
    if let Some(watch) = s.slot::<Droppers>().watch
        && !how.internal
    {
        let dropped = |t: &Target| Dropped {
            address: t.address,
            original: t.flags & ORIGINAL != 0,
            normal: t.flags & (NORMAL | REVERSE) != 0,
        };
        let dropped: Vec<Dropped> = targets.iter().map(dropped).collect();
        watch(s, &dropped)?;
    }
    for target in targets {
        if how.skip_original && target.flags & ORIGINAL != 0 {
            continue;
        }
        drop_one(s, target.address, how)?;
    }
    Ok(())
}

/// Takes an object away with all that the catalogs say of it.
fn drop_one(s: &mut Session, object: ObjectAddress, how: Deletion) -> SqlResult<()> {
    drop_rows(s, object, how)?;
    let rows = rows_of(s, object)?;
    remove(s, &rows)?;
    delete_shared_records(s, object)?;
    delete_comments(s, object)?;
    delete_labels(s, object)?;
    delete_initial_privileges(s, object)?;
    // The next object that goes, and what looks at the same rows, has to see that these are not there.
    increment(s)
}

fn drop_rows(s: &mut Session, object: ObjectAddress, how: Deletion) -> SqlResult<()> {
    if let Some(drop) = s.slot::<Droppers>().by_catalog.get(&object.catalog).copied() {
        return drop(s, object, how);
    }
    match object.catalog {
        pg_largeobject::LARGE_OBJECT_RELATION_ID => large_object::drop_rows(s, object.object),
        pg_cast::CAST_RELATION_ID
        | pg_collation::COLLATION_RELATION_ID
        | pg_conversion::CONVERSION_RELATION_ID
        | pg_language::LANGUAGE_RELATION_ID
        | pg_opclass::OPERATOR_CLASS_RELATION_ID
        | pg_opfamily::OPERATOR_FAMILY_RELATION_ID
        | pg_am::ACCESS_METHOD_RELATION_ID
        | pg_amop::ACCESS_METHOD_OPERATOR_RELATION_ID
        | pg_amproc::ACCESS_METHOD_PROCEDURE_RELATION_ID
        | pg_namespace::NAMESPACE_RELATION_ID
        | pg_ts_parser::TSPARSER_RELATION_ID
        | pg_ts_dict::TSDICTIONARY_RELATION_ID
        | pg_ts_template::TSTEMPLATE_RELATION_ID
        | pg_foreign_data_wrapper::FOREIGN_DATA_WRAPPER_RELATION_ID
        | pg_foreign_server::FOREIGN_SERVER_RELATION_ID
        | pg_user_mapping::USER_MAPPING_RELATION_ID
        | pg_default_acl::DEFAULT_ACL_RELATION_ID
        | pg_event_trigger::EVENT_TRIGGER_RELATION_ID
        | pg_transform::TRANSFORM_RELATION_ID
        | pg_auth_members::AUTH_MEM_RELATION_ID => drop_by_id(s, object),
        catalog if is_shared(catalog) => {
            Err(SqlError::internal("global objects cannot be deleted by doDeletion"))
        }
        catalog => Err(SqlError::internal(format!("unsupported object class: {catalog}"))),
    }
}

/// Takes the row of an object out of its catalog.
pub fn drop_by_id(s: &mut Session, object: ObjectAddress) -> SqlResult<()> {
    let Some(row) = object_row(s, object.catalog, object.object)? else {
        let kind = property(object.catalog).map_or("object", |p| p.name);
        let text = format!("cache lookup failed for {kind} {}", object.object);
        return Err(SqlError::internal(text));
    };
    s.catalog().delete(s, object.catalog, &row)
}

/// Forgets what a catalog says of an object, and of its parts for a whole one. `columns` are those of the object, of its
/// catalog and of its part, which some catalogs do not have.
fn delete_about(
    s: &mut Session,
    from: Oid,
    columns: (i16, i16, Option<i16>),
    of: ObjectAddress,
) -> SqlResult<()> {
    let mut filter: Vec<(i16, Datum)> =
        vec![(columns.0, of.object.into()), (columns.1, of.catalog.into())];
    if let Some(sub) = columns.2.filter(|_| of.sub != 0) {
        filter.push((sub, of.sub.into()));
    }
    let catalog = s.catalog();
    for row in catalog.scan(s, from, &filter)? {
        catalog.delete(s, from, &row)?;
    }
    Ok(())
}

/// Forgets the comments on an object.
pub fn delete_comments(s: &mut Session, of: ObjectAddress) -> SqlResult<()> {
    use pg_description as d;
    let columns = (d::OBJOID, d::CLASSOID, Some(d::OBJSUBID));
    delete_about(s, d::DESCRIPTION_RELATION_ID, columns, of)
}

/// Forgets the comment on an object of the whole cluster.
pub fn delete_shared_comments(s: &mut Session, of: ObjectAddress) -> SqlResult<()> {
    use pg_shdescription as d;
    delete_about(s, d::SHARED_DESCRIPTION_RELATION_ID, (d::OBJOID, d::CLASSOID, None), of)
}

/// Forgets the security labels of an object.
pub fn delete_labels(s: &mut Session, of: ObjectAddress) -> SqlResult<()> {
    if is_shared(of.catalog) {
        use pg_shseclabel as l;
        let columns = (l::OBJOID, l::CLASSOID, None);
        return delete_about(s, l::SHARED_SEC_LABEL_RELATION_ID, columns, of);
    }
    use pg_seclabel as l;
    delete_about(s, l::SEC_LABEL_RELATION_ID, (l::OBJOID, l::CLASSOID, Some(l::OBJSUBID)), of)
}

/// Forgets the privileges an object had at first.
pub fn delete_initial_privileges(s: &mut Session, of: ObjectAddress) -> SqlResult<()> {
    use pg_init_privs as p;
    delete_about(s, p::INIT_PRIVS_RELATION_ID, (p::OBJOID, p::CLASSOID, Some(p::OBJSUBID)), of)
}
