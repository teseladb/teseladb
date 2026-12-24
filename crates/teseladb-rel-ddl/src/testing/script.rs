//! Statements with what the reference says to them. A line that starts with `> ` is of a statement, and those after it are
//! what comes back; `\rel name` writes the rows of a relation in the catalogs, one in each line, and `\trg name` those of
//! its triggers, `\pub name` those of a publication, and `\upd name` and `\del name` say whether what is published of a
//! table lets its rows be updated and deleted. `\role name` makes a role, and `\as name` goes on as one, or as the first
//! with no name. `\db name`, `\spc name` and `\in name` write a database, a tablespace, and the tablespace of a relation.

use teseladb_rel_catalog::acl::{role_name, role_oid};
use teseladb_rel_catalog::bootstrap::BOOTSTRAP_SUPERUSER;
use teseladb_rel_catalog::describe::{description, regtypes::table_oid};
use teseladb_rel_catalog::forms::*;
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::{
    format_type_extended, get_am_name, get_collation_name, get_constraint_name, get_func_name,
    get_namespace_name, get_rel_name, get_tablespace_name,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::publication::{publication_by_name, relation_desc};
use teseladb_rel_catalog::relcache::key_indexes;
use teseladb_rel_core::ids::*;
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::{OutsideBlocks, Settings};
use teseladb_rel_testkit::Kit;

use super::{run, told_all};
use crate::rows::{add, class, forms, new_oid};

/// Runs a script whose commands the reference ran outside a block.
pub(crate) fn check_outside(kit: &mut Kit, expected: &str) {
    begin(kit);
    *kit.session.slot::<OutsideBlocks>() = OutsideBlocks(|_, _, _| Ok(()));
    compare(kit, expected);
}

fn begin(kit: &mut Kit) {
    let txn = kit.session.txn();
    txn.begin(&mut kit.session, Isolation::ReadCommitted, false, false).unwrap();
}

/// Runs a script in a schema of its own and compares what is said with what was expected.
pub(crate) fn check(kit: &mut Kit, expected: &str) {
    begin(kit);
    run(&mut kit.session, "create schema lane").unwrap();
    kit.session.guc.set("search_path", "lane");
    // The reference ran all of it in a block.
    *kit.session.slot::<OutsideBlocks>() = OutsideBlocks(|_, _, name| {
        let text = format!("{name} cannot run inside a transaction block");
        Err(SqlError::new(states::ACTIVE_SQL_TRANSACTION, text))
    });
    compare(kit, expected);
}

fn compare(kit: &mut Kit, expected: &str) {
    let mut report = String::new();
    let mut lines = expected.lines().peekable();
    while let Some(line) = lines.next() {
        let mut statement = line.strip_prefix("> ").expect("a statement").to_owned();
        while !statement.ends_with(';') && !statement.starts_with('\\') {
            statement.push('\n');
            statement += lines.next().and_then(|l| l.strip_prefix("> ")).expect("its end");
        }
        let mut wanted = String::new();
        while let Some(line) = lines.next_if(|l| !l.starts_with("> ")) {
            wanted += line;
            wanted.push('\n');
        }
        let given = answer(kit, &statement);
        if without_numbers(&given) != without_numbers(&wanted) {
            report += &format!("{statement}\n--- expected\n{wanted}--- given\n{given}\n");
        }
    }
    assert!(report.is_empty(), "what is said is not what was expected:\n{report}");
}

/// What comes back from a statement.
fn answer(kit: &mut Kit, statement: &str) -> String {
    let s = &mut kit.session;
    let done = match statement.split_once(' ') {
        Some(("\\rel", name)) => rows(s, name),
        Some(("\\trg", name)) => triggers(s, name),
        Some(("\\pub", name)) => publication(s, name),
        Some(("\\upd", name)) => can_change(s, name, true),
        Some(("\\del", name)) => can_change(s, name, false),
        Some(("\\db", name)) => database(s, name),
        Some(("\\spc", name)) => tablespace(s, name),
        Some(("\\in", name)) => place(s, name),
        Some(("\\role", name)) => role(s, name),
        Some(("\\as", name)) => become_role(s, name),
        None if statement == "\\as" => become_role(s, ""),
        _ => atomically(s, statement),
    };
    let told = told_all(kit).concat();
    let said = told + &done.unwrap_or_else(|error| super::said("ERROR", &error));
    let first = role_name(&mut kit.session, BOOTSTRAP_SUPERUSER).unwrap();
    let said = said
        .replace(&format!("{first}="), "super=")
        .replace(&format!("/{first}"), "/super")
        .replace(&format!("|{first}|"), "|super|")
        .replace(teseladb_names::rel::PRODUCT, "PRODUCT")
        .replace(&format!("mapping for {first} on"), "mapping for super on")
        .replace(&format!("role \"{first}\""), "role \"super\"");
    without_session(&said)
}

/// The identifiers in the key of a row that is there already are of each database.
fn without_numbers(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        if !line.starts_with("DETAIL:  Key (") {
            out += &format!("{line}\n");
            continue;
        }
        let words = line.split_inclusive(|c: char| !c.is_ascii_digit());
        out.extend(words.map(|word| {
            let digits = word.trim_end_matches(|c: char| !c.is_ascii_digit());
            if digits.len() < 5 { word.to_owned() } else { word.replace(digits, "N") }
        }));
        out.push('\n');
    }
    out
}

fn role(s: &mut Session, name: &str) -> SqlResult<String> {
    let oid = new_oid::<PgAuthid>(s)?;
    let rolname = name.to_owned();
    add(s, &PgAuthid { oid, rolname, rolinherit: true, rolconnlimit: -1, ..PgAuthid::default() })?;
    increment(s)?;
    Ok(String::new())
}

/// `SET ROLE`; that of the session when there is no name.
pub(crate) fn become_role(s: &mut Session, name: &str) -> SqlResult<String> {
    if name.is_empty() {
        s.user = BOOTSTRAP_SUPERUSER;
        s.guc.clear("role");
        return Ok(String::new());
    }
    s.user = role_oid(s, name, false)?;
    s.guc.set("role", name);
    Ok(String::new())
}

fn database(s: &mut Session, name: &str) -> SqlResult<String> {
    let mut out = String::new();
    for d in forms::<PgDatabase>(s, &[(pg_database::DATNAME, name.into())])? {
        let (owner, space) = (role_name(s, d.datdba)?, get_tablespace_name(s, d.dattablespace)?);
        let shown = flags(&[('t', d.datistemplate), ('c', d.datallowconn)]);
        let version = d.datcollversion.filter(|_| d.datlocprovider == b'b').unwrap_or_default();
        out += &format!(
            "db {name}|{owner}|{}|{}|{shown}|{}|{}|{}|{}|{}|{}|{version}\n",
            d.encoding,
            letter(d.datlocprovider),
            d.datconnlimit,
            space.unwrap_or_default(),
            d.datcollate,
            d.datctype,
            d.datlocale.unwrap_or_default(),
            d.daticurules.unwrap_or_default(),
        );
    }
    Ok(out)
}

fn tablespace(s: &mut Session, name: &str) -> SqlResult<String> {
    let mut out = String::new();
    for t in forms::<PgTablespace>(s, &[(pg_tablespace::SPCNAME, name.into())])? {
        let owner = role_name(s, t.spcowner)?;
        out += &format!("spc {name}|{owner}");
        out += &t.spcoptions.map_or(String::new(), |o| format!("|{}", o.join(",")));
        out.push('\n');
    }
    Ok(out)
}

/// Where a relation says to be.
fn place(s: &mut Session, name: &str) -> SqlResult<String> {
    let oid = table_oid(s, name)?;
    let space = class(s, oid)?.reltablespace;
    let name = if space.is_valid() { get_tablespace_name(s, space)? } else { None };
    Ok(format!("in {}\n", name.as_deref().unwrap_or("-")))
}

/// The number of a temporary schema is of its session.
fn without_session(text: &str) -> String {
    const SCHEMA: &str = "pg_temp_";
    let mut parts = text.split(SCHEMA);
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        out += SCHEMA;
        out.push('N');
        out += part.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    out
}

/// Runs a statement that leaves nothing if it fails.
fn atomically(s: &mut Session, statement: &str) -> SqlResult<String> {
    let txn = s.txn();
    txn.sub_begin(s)?;
    let done = super::rows(s, statement);
    match done {
        Ok(_) => txn.sub_commit(s)?,
        Err(_) => {
            txn.sub_abort(s)?;
            let leave = s.slot::<Settings>().leave;
            leave(s, 0)?;
            teseladb_rel_catalog::increment(s)?;
        }
    }
    done
}

fn flags(of: &[(char, bool)]) -> String {
    of.iter().filter(|(_, on)| *on).map(|(c, _)| *c).collect()
}

fn letter(byte: u8) -> String {
    if byte == 0 { String::new() } else { char::from(byte).to_string() }
}

fn numbers<T: std::fmt::Display>(of: &[T], between: &str) -> String {
    of.iter().map(ToString::to_string).collect::<Vec<_>>().join(between)
}

fn type_name(s: &mut Session, of: &PgAttribute) -> SqlResult<String> {
    let name = format_type_extended(s, of.atttypid, Some(of.atttypmod), false)?;
    Ok(name.unwrap_or_else(|| "-".to_owned()))
}

/// The rows of a relation.
fn rows(s: &mut Session, name: &str) -> SqlResult<String> {
    let oid = table_oid(s, name)?;
    let form = class(s, oid)?;
    let mut out = String::new();
    let shown = flags(&[
        ('s', form.relhassubclass),
        ('p', form.relispartition),
        ('t', form.relhastriggers),
        ('r', form.relhasrules),
    ]);
    out += &format!(
        "rel {}|{}|{}|{}|{}|{shown}\n",
        letter(form.relkind),
        letter(form.relpersistence),
        get_am_name(s, form.relam)?.unwrap_or_default(),
        form.reloptions.as_ref().map_or(String::new(), |o| o.join(",") + "|")
            + &form.relnatts.to_string(),
        form.relchecks,
    );
    let mut columns = forms::<PgAttribute>(s, &[(pg_attribute::ATTRELID, oid.into())])?;
    columns.retain(|c| c.attnum > 0);
    columns.sort_by_key(|c| c.attnum);
    for c in &columns {
        let options: Vec<_> = c.attoptions.iter().flatten().cloned().collect();
        let options: Vec<_> =
            options.into_iter().filter(|o| !o.starts_with("pg_attver=")).collect();
        let fields = [
            c.attname.clone(),
            type_name(s, c)?,
            get_collation_name(s, c.attcollation)?.unwrap_or_default(),
            flags(&[
                ('n', c.attnotnull),
                ('d', c.atthasdef),
                ('l', c.attislocal),
                ('m', c.atthasmissing),
            ]),
            c.attinhcount.to_string(),
            letter(c.attstorage),
            c.attstattarget.map(|v| v.to_string()).unwrap_or_default(),
            letter(c.attcompression),
            letter(c.attidentity),
            letter(c.attgenerated),
            c.attndims.to_string(),
            options.join(","),
        ];
        out += &format!("col {}\n", fields.join("|"));
    }
    out += &constraints(s, oid)?;
    out += &indexes(s, oid)?;
    let mut parents = forms::<PgInherits>(s, &[(pg_inherits::INHRELID, oid.into())])?;
    parents.sort_by_key(|p| p.inhseqno);
    for parent in parents {
        out += &format!("inh {}\n", class(s, parent.inhparent)?.relname);
    }
    out += &dependencies(s, oid)?;
    Ok(out)
}

fn constraints(s: &mut Session, oid: Oid) -> SqlResult<String> {
    let mut found = forms::<PgConstraint>(s, &[(pg_constraint::CONRELID, oid.into())])?;
    found.sort_by(|a, b| a.conname.cmp(&b.conname));
    let mut out = String::new();
    for c in found {
        let shown = flags(&[
            ('l', c.conislocal),
            ('v', c.convalidated),
            ('e', c.conenforced),
            ('n', c.connoinherit),
            ('d', c.condeferrable),
            ('i', c.condeferred),
            ('p', c.conperiod),
        ]);
        let parent = get_constraint_name(s, c.conparentid)?.unwrap_or_default();
        let key = numbers(c.conkey.as_deref().unwrap_or_default(), ",");
        let (name, kind, from) = (&c.conname, letter(c.contype), c.coninhcount);
        out += &format!("con {name}|{kind}|{shown}|{from}|{key}|{parent}\n");
    }
    Ok(out)
}

fn index_oids(s: &mut Session, oid: Oid) -> SqlResult<Vec<PgIndex>> {
    forms::<PgIndex>(s, &[(pg_index::INDRELID, oid.into())])
}

fn indexes(s: &mut Session, oid: Oid) -> SqlResult<String> {
    let mut lines = Vec::new();
    for i in index_oids(s, oid)? {
        let form = class(s, i.indexrelid)?;
        let mut classes = Vec::new();
        for class in &i.indclass.0 {
            let row = s.lookup(CacheId::Claoid, &[(*class).into()])?.expect("a class");
            classes.push(row.str(pg_opclass::OPCNAME)?.to_owned());
        }
        let mut collations = Vec::new();
        for collation in &i.indcollation.0 {
            let name = get_collation_name(s, *collation)?;
            collations.push(name.unwrap_or_else(|| "-".to_owned()));
        }
        let mut columns =
            forms::<PgAttribute>(s, &[(pg_attribute::ATTRELID, i.indexrelid.into())])?;
        columns.sort_by_key(|c| c.attnum);
        let mut shown = Vec::new();
        for c in &columns {
            let options = c.attoptions.as_ref().map(|o| format!(" {}", o.join(",")));
            shown.push(format!(
                "{} {}{}",
                c.attname,
                type_name(s, c)?,
                options.unwrap_or_default()
            ));
        }
        let what = flags(&[
            ('u', i.indisunique),
            ('p', i.indisprimary),
            ('x', i.indisexclusion),
            ('i', i.indimmediate),
            ('v', i.indisvalid),
            ('r', i.indisready),
            ('n', i.indnullsnotdistinct),
            ('c', i.indisclustered),
            ('R', i.indisreplident),
        ]);
        let fields = [
            form.relname.clone(),
            letter(form.relkind),
            get_am_name(s, form.relam)?.unwrap_or_default(),
            what,
            numbers(&i.indkey.0, " "),
            i.indnkeyatts.to_string(),
            classes.join(" "),
            collations.join(" "),
            numbers(&i.indoption.0, " "),
            form.reloptions.unwrap_or_default().join(","),
            flags(&[('p', form.relispartition)]),
            shown.join(", "),
        ];
        lines.push((form.relname, format!("ind {}\n", fields.join("|"))));
    }
    lines.sort();
    Ok(lines.into_iter().map(|(_, line)| line).collect())
}

fn triggers(s: &mut Session, name: &str) -> SqlResult<String> {
    let oid = table_oid(s, name)?;
    let mut lines = Vec::new();
    for t in forms::<PgTrigger>(s, &[(pg_trigger::TGRELID, oid.into())])? {
        let fields = [
            get_constraint_name(s, t.tgconstraint)?.unwrap_or_default(),
            format!("\"{}\"", get_func_name(s, t.tgfoid)?.unwrap_or_default()),
            t.tgtype.to_string(),
            flags(&[('d', t.tgdeferrable), ('i', t.tginitdeferred)]),
            letter(t.tgenabled),
            get_rel_name(s, t.tgconstrrelid)?.unwrap_or_default(),
        ];
        lines.push(format!("trg {}\n", fields.join("|")));
    }
    lines.sort();
    Ok(lines.concat())
}

/// A publication and what it names.
fn publication(s: &mut Session, name: &str) -> SqlResult<String> {
    let of = publication_by_name(s, name, false)?.expect("a publication");
    let shown = flags(&[
        ('a', of.puballtables),
        ('s', of.puballsequences),
        ('i', of.pubinsert),
        ('u', of.pubupdate),
        ('d', of.pubdelete),
        ('t', of.pubtruncate),
        ('r', of.pubviaroot),
    ]);
    let mut out = format!("pub {}|{shown}|{}\n", of.pubname, letter(of.pubgencols));
    let mut lines = Vec::new();
    let filter = [(pg_publication_rel::PRPUBID, of.oid.into())];
    for r in forms::<PgPublicationRel>(s, &filter)? {
        let shown = flags(&[('e', r.prexcept), ('f', r.prqual.is_some())]);
        let columns = r.prattrs.map_or(String::new(), |c| numbers(&c.0, " "));
        let name = get_rel_name(s, r.prrelid)?.unwrap_or_default();
        lines.push(format!("rel {name}|{shown}|{columns}\n"));
    }
    let filter = [(pg_publication_namespace::PNPUBID, of.oid.into())];
    for r in forms::<PgPublicationNamespace>(s, &filter)? {
        lines.push(format!("sch {}\n", get_namespace_name(s, r.pnnspid)?.unwrap_or_default()));
    }
    lines.sort();
    out += &lines.concat();
    Ok(out)
}

/// The error of an `UPDATE` or a `DELETE` over a table that is not partitioned, which the executor gives of what is
/// published of it.
fn can_change(s: &mut Session, name: &str, update: bool) -> SqlResult<String> {
    let oid = table_oid(s, name)?;
    let relation = s.relation(oid)?;
    let desc = relation_desc(s, &relation)?;
    let verb = if update { "update" } else { "delete from" };
    let valid = if update {
        [desc.rf_valid_for_update, desc.cols_valid_for_update, desc.gencols_valid_for_update]
    } else {
        [desc.rf_valid_for_delete, desc.cols_valid_for_delete, desc.gencols_valid_for_delete]
    };
    let why = [
        "Column used in the publication WHERE expression is not part of the replica identity.",
        "Column list used by the publication does not cover the replica identity.",
        "Replica identity must not contain unpublished generated columns.",
    ];
    if let Some(at) = valid.iter().position(|v| !v) {
        let text = format!("cannot {verb} table \"{}\"", relation.name);
        return Err(SqlError::new(states::INVALID_COLUMN_REFERENCE, text).detail(why[at]));
    }
    let (_, index) = key_indexes(s, &relation)?;
    let full = relation.row.char(pg_class::RELREPLIDENT)? == pg_class::REPLICA_IDENTITY_FULL;
    let published = if update { desc.actions.update } else { desc.actions.delete };
    if index.is_valid() || full || !published {
        return Ok(String::new());
    }
    let (what, doing) = if update { ("updates", "updating") } else { ("deletes", "deleting from") };
    let text = format!(
        "cannot {verb} table \"{}\" because it does not have a replica identity and publishes {what}",
        relation.name
    );
    Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text)
        .hint(format!("To enable {doing} the table, set REPLICA IDENTITY using ALTER TABLE.")))
}

fn dependencies(s: &mut Session, oid: Oid) -> SqlResult<String> {
    let mut of = vec![(PgClass::CATALOG, oid)];
    of.extend(index_oids(s, oid)?.iter().map(|i| (PgClass::CATALOG, i.indexrelid)));
    let found = forms::<PgConstraint>(s, &[(pg_constraint::CONRELID, oid.into())])?;
    of.extend(found.iter().map(|c| (PgConstraint::CATALOG, c.oid)));
    let found = forms::<PgAttrdef>(s, &[(pg_attrdef::ADRELID, oid.into())])?;
    of.extend(found.iter().map(|d| (PgAttrdef::CATALOG, d.oid)));
    let mut lines = Vec::new();
    for (catalog, object) in of {
        let filter = [(pg_depend::CLASSID, catalog.into()), (pg_depend::OBJID, object.into())];
        for row in forms::<PgDepend>(s, &filter)? {
            let on = |catalog, object, sub| ObjectAddress { catalog, object, sub };
            let one = description(s, on(row.classid, row.objid, row.objsubid), false)?;
            let other = description(s, on(row.refclassid, row.refobjid, row.refobjsubid), false)?;
            let (one, other) = (one.unwrap_or_default(), other.unwrap_or_default());
            lines.push(format!("dep {one} -> {other} {}\n", letter(row.deptype)));
        }
    }
    lines.sort();
    Ok(lines.concat())
}
