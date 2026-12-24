//! The configurations: which dictionaries read each kind of word of a parser.

use std::rc::Rc;

use teseladb_rel_catalog::dependency::{
    DependencyType, delete_records, delete_shared_records, drop_by_id, record_on_current_extension,
    record_owner, record_unique,
};
use teseladb_rel_catalog::forms::{
    Form, PgNamespace, PgTsConfig, PgTsConfigMap, PgTsDict, PgTsParser,
};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::namespace::{by_name, name_list_to_string};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_ts_config_map::{MAPCFG, MAPTOKENTYPE};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_data::fts::config::parser;
use teseladb_rel_data::fts::dict::with_context;
use teseladb_rel_data::fts::parser::Kinds;
use teseladb_rel_nodes::{AlterTSConfigurationStmt, Node, ObjectType};

use super::{invalid, place, require_owner, syntax};
use crate::define;
use crate::rows::{add, cached, erase, forms, new_oid};
use crate::schema::can_create_in;

fn config(s: &mut Session, oid: Oid) -> SqlResult<PgTsConfig> {
    let what = format!("text search configuration {oid}");
    cached(s, CacheId::Tsconfigoid, &[oid.into()], &what)
}

/// The rows of a configuration in the order of their index.
fn mapping(s: &mut Session, config: Oid) -> SqlResult<Vec<PgTsConfigMap>> {
    let mut rows = forms::<PgTsConfigMap>(s, &[(MAPCFG, config.into())])?;
    rows.sort_by_key(|row| (row.maptokentype, row.mapseqno));
    Ok(rows)
}

/// Notes what a configuration depends on. `again` is for one that changed.
fn depend(s: &mut Session, form: &PgTsConfig, again: bool) -> SqlResult<ObjectAddress> {
    let itself = ObjectAddress::new(PgTsConfig::CATALOG, form.oid);
    if again {
        delete_records(s, itself.catalog, itself.object, true)?;
        delete_shared_records(s, itself)?;
    }
    record_owner(s, itself.catalog, itself.object, form.cfgowner)?;
    record_on_current_extension(s, itself, again)?;
    increment(s)?;
    let mut on = vec![
        ObjectAddress::new(PgNamespace::CATALOG, form.cfgnamespace),
        ObjectAddress::new(PgTsParser::CATALOG, form.cfgparser),
    ];
    let dictionaries = mapping(s, form.oid)?.into_iter();
    on.extend(dictionaries.map(|row| ObjectAddress::new(PgTsDict::CATALOG, row.mapdict)));
    record_unique(s, itself, on, DependencyType::Normal)?;
    Ok(itself)
}

/// `CREATE TEXT SEARCH CONFIGURATION`: gives the new one and that it is a copy of.
pub(crate) fn define_config(
    s: &mut Session,
    names: &[Node],
    options: &[Node],
) -> SqlResult<(ObjectAddress, ObjectAddress)> {
    let (name, schema) = place(s, names)?;
    can_create_in(s, schema)?;
    let (mut source, mut reads) = (Oid::INVALID, Oid::INVALID);
    for option in define::options(options)? {
        match define::name(option) {
            "parser" => {
                let name = define::qualified_name(option)?;
                reads = by_name(s, PgTsParser::CATALOG, &name, false)?;
            }
            "copy" => {
                let name = define::qualified_name(option)?;
                source = by_name(s, PgTsConfig::CATALOG, &name, false)?;
            }
            other => {
                let text =
                    format!("text search configuration parameter \"{other}\" not recognized");
                return Err(syntax(text));
            }
        }
    }
    if source.is_valid() && reads.is_valid() {
        return Err(syntax("cannot specify both PARSER and COPY options".to_owned()));
    }
    let mut copied = ObjectAddress::default();
    if source.is_valid() {
        copied = ObjectAddress::new(PgTsConfig::CATALOG, source);
        reads = config(s, source)?.cfgparser;
    }
    if !reads.is_valid() {
        return Err(invalid("text search parser is required"));
    }
    let form = PgTsConfig {
        oid: new_oid::<PgTsConfig>(s)?,
        cfgname: name,
        cfgnamespace: schema,
        cfgowner: s.user,
        cfgparser: reads,
    };
    add(s, &form)?;
    if source.is_valid() {
        for row in mapping(s, source)? {
            add(s, &PgTsConfigMap { mapcfg: form.oid, ..row })?;
        }
    }
    Ok((depend(s, &form, false)?, copied))
}

/// Takes the rows of a configuration away.
pub(crate) fn drop_config(s: &mut Session, itself: ObjectAddress) -> SqlResult<()> {
    drop_by_id(s, itself)?;
    erase(s, PgTsConfigMap::CATALOG, &[(MAPCFG, itself.object.into())]).map(|_| ())
}

/// `ALTER TEXT SEARCH CONFIGURATION … MAPPING`.
pub(crate) fn alter_config(
    s: &mut Session,
    stmt: &AlterTSConfigurationStmt,
) -> SqlResult<ObjectAddress> {
    let oid = by_name(s, PgTsConfig::CATALOG, &stmt.cfgname, true)?;
    if !oid.is_valid() {
        let name = name_list_to_string(&stmt.cfgname);
        let text = format!("text search configuration \"{name}\" does not exist");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
    }
    let form = config(s, oid)?;
    let kind = ObjectType::ObjectTsconfiguration;
    require_owner(s, PgTsConfig::CATALOG, oid, kind, &stmt.cfgname)?;
    if !stmt.dicts.is_empty() {
        map(s, stmt, &form)?;
    } else if !stmt.tokentype.is_empty() {
        unmap(s, stmt, &form)?;
    }
    depend(s, &form, true)
}

/// The kinds of words of a parser with these names, each one once.
fn kinds(s: &mut Session, of: Oid, names: &[Node]) -> SqlResult<Vec<(i32, String)>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let lextype = parser(s, of)?.oid(teseladb_rel_core::ids::pg_ts_parser::PRSLEXTYPE)?;
    if !lextype.is_valid() {
        let text = format!("method lextype isn't defined for text search parser {of}");
        return Err(SqlError::internal(text));
    }
    let known = with_context(s, lextype, Rc::new(()))?;
    let known = known.and_then(|kinds| kinds.downcast::<Kinds>().ok()).unwrap_or_default();
    let mut out: Vec<(i32, String)> = Vec::new();
    for name in names {
        let name = name.as_string().unwrap_or_default();
        if out.iter().any(|(_, seen)| seen == name) {
            continue;
        }
        let Some((number, ..)) = known.iter().find(|(_, alias, _)| alias == name) else {
            let text = format!("token type \"{name}\" does not exist");
            return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text));
        };
        out.push((*number, name.to_owned()));
    }
    Ok(out)
}

/// Takes the dictionaries of a kind of word away, and says how many there were.
fn forget(s: &mut Session, config: Oid, kind: i32) -> SqlResult<usize> {
    let of = [(MAPCFG, config.into()), (MAPTOKENTYPE, kind.into())];
    erase(s, PgTsConfigMap::CATALOG, &of)
}

/// `ADD MAPPING` and `ALTER MAPPING`.
fn map(s: &mut Session, stmt: &AlterTSConfigurationStmt, form: &PgTsConfig) -> SqlResult<()> {
    let kinds = kinds(s, form.cfgparser, &stmt.tokentype)?;
    if stmt.override_ {
        for (kind, _) in &kinds {
            forget(s, form.oid, *kind)?;
        }
    }
    let mut dictionaries = Vec::with_capacity(stmt.dicts.len());
    for names in &stmt.dicts {
        let Node::List(names) = names else {
            return Err(SqlError::internal(format!("unrecognized node type: {}", names.tag())));
        };
        dictionaries.push(by_name(s, PgTsDict::CATALOG, names, false)?);
    }
    if stmt.replace {
        let [old, new] = dictionaries[..] else {
            return Err(SqlError::internal("a dictionary is replaced by another"));
        };
        return replace(s, form.oid, &kinds, old, new);
    }
    for (kind, _) in &kinds {
        for (number, dictionary) in (1..).zip(&dictionaries) {
            let row = PgTsConfigMap {
                mapcfg: form.oid,
                maptokentype: *kind,
                mapseqno: number,
                mapdict: *dictionary,
            };
            add(s, &row)?;
        }
    }
    Ok(())
}

/// Puts a dictionary in the place of another, for some kinds of words or for all.
fn replace(
    s: &mut Session,
    config: Oid,
    kinds: &[(i32, String)],
    old: Oid,
    new: Oid,
) -> SqlResult<()> {
    let catalog = s.catalog();
    for row in catalog.scan(s, PgTsConfigMap::CATALOG, &[(MAPCFG, config.into())])? {
        let form = PgTsConfigMap::of(&row)?;
        let asked = kinds.is_empty() || kinds.iter().any(|(kind, _)| *kind == form.maptokentype);
        if asked && form.mapdict == old {
            let changed = PgTsConfigMap { mapdict: new, ..form };
            catalog.update(s, PgTsConfigMap::CATALOG, changed.row())?;
        }
    }
    Ok(())
}

/// `DROP MAPPING`.
fn unmap(s: &mut Session, stmt: &AlterTSConfigurationStmt, form: &PgTsConfig) -> SqlResult<()> {
    for (kind, name) in kinds(s, form.cfgparser, &stmt.tokentype)? {
        if forget(s, form.oid, kind)? > 0 {
            continue;
        }
        let text = format!("mapping for token type \"{name}\" does not exist");
        if !stmt.missing_ok {
            return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
        }
        s.notice(SqlError::notice(format!("{text}, skipping")));
    }
    Ok(())
}
