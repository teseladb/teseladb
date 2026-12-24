//! Translated from commands/tsearchcmds.c of the reference (see NOTICE): the parsers, templates, dictionaries and
//! configurations of the text search.

mod config;
#[cfg(test)]
mod tests;

pub(crate) use config::{alter_config, define_config, drop_config};

use teseladb_rel_catalog::acl::{denied, is_superuser, owner_check};
use teseladb_rel_catalog::dependency::{
    DependencyType, record_on_current_extension, record_owner, record_unique,
};
use teseladb_rel_catalog::forms::{Form, PgNamespace, PgProc, PgTsDict, PgTsParser, PgTsTemplate};
use teseladb_rel_catalog::lsyscache::{format_type_be, get_func_rettype};
use teseladb_rel_catalog::namespace::{
    by_name, creation_namespace, name_list_to_string, qualified_name,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_type::{INT4OID, INTERNALOID, TSQUERYOID, VOIDOID};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_data::fts::dict;
use teseladb_rel_data::fts::options::{
    DictOption, DictOptions, OptionValue, deserialize, serialize,
};
use teseladb_rel_nodes::{AlterTSDictionaryStmt, DefElem, Node, ObjectType};
use teseladb_rel_parse::analyze::func::{function_signature, lookup_function};

use crate::define;
use crate::names::{NAME_MAX, clip};
use crate::rows::{add, cached, new_oid, save};
use crate::schema::can_create_in;

fn invalid(text: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_OBJECT_DEFINITION, text)
}

fn syntax(text: String) -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, text)
}

fn need_superuser(s: &mut Session, to: &str) -> SqlResult<()> {
    let user = s.user;
    if is_superuser(s, user)? {
        return Ok(());
    }
    let text = format!("must be superuser to create text search {to}");
    Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text))
}

/// The name and the schema of a new object.
fn place(s: &mut Session, names: &[Node]) -> SqlResult<(String, Oid)> {
    let name = qualified_name(s, names)?;
    let schema = creation_namespace(s, name.schema.as_deref())?;
    Ok((clip(&name.name, NAME_MAX).to_owned(), schema))
}

/// The function an option names, which takes and gives these types.
fn method(s: &mut Session, option: &DefElem, takes: &[Oid], gives: Oid) -> SqlResult<Oid> {
    let name = define::qualified_name(option)?;
    let found = lookup_function(s, &name, Some(takes), false)?;
    if get_func_rettype(s, found)? != gives {
        let signature = function_signature(s, &name_list_to_string(&name), &[], takes)?;
        let gives = format_type_be(s, gives)?;
        return Err(invalid(format!("function {signature} should return type {gives}")));
    }
    Ok(found)
}

/// Notes the schema and the functions of a parser or of a template. The functions that are not there are 0.
fn depend(s: &mut Session, itself: ObjectAddress, schema: Oid, uses: &[Oid]) -> SqlResult<()> {
    record_on_current_extension(s, itself, false)?;
    let mut on = vec![ObjectAddress::new(PgNamespace::CATALOG, schema)];
    let uses = uses.iter().filter(|f| f.is_valid());
    on.extend(uses.map(|f| ObjectAddress::new(PgProc::CATALOG, *f)));
    record_unique(s, itself, on, DependencyType::Normal)
}

/// `CREATE TEXT SEARCH PARSER`.
pub(crate) fn define_parser(
    s: &mut Session,
    names: &[Node],
    options: &[Node],
) -> SqlResult<ObjectAddress> {
    need_superuser(s, "parsers")?;
    let (name, schema) = place(s, names)?;
    let oid = new_oid::<PgTsParser>(s)?;
    let mut form = PgTsParser { oid, prsname: name, prsnamespace: schema, ..PgTsParser::default() };
    const I: Oid = INTERNALOID;
    for option in define::options(options)? {
        match define::name(option) {
            "start" => form.prsstart = method(s, option, &[I, INT4OID], I)?,
            "gettoken" => form.prstoken = method(s, option, &[I, I, I], I)?,
            "end" => form.prsend = method(s, option, &[I], VOIDOID)?,
            "headline" => form.prsheadline = method(s, option, &[I, I, TSQUERYOID], I)?,
            "lextypes" => form.prslextype = method(s, option, &[I], I)?,
            other => {
                let text = format!("text search parser parameter \"{other}\" not recognized");
                return Err(syntax(text));
            }
        }
    }
    let needed = [
        (form.prsstart, "start"),
        (form.prstoken, "gettoken"),
        (form.prsend, "end"),
        (form.prslextype, "lextypes"),
    ];
    if let Some((_, what)) = needed.iter().find(|(method, _)| !method.is_valid()) {
        return Err(invalid(format!("text search parser {what} method is required")));
    }
    add(s, &form)?;
    let itself = ObjectAddress::new(PgTsParser::CATALOG, oid);
    let uses = [form.prsstart, form.prstoken, form.prsend, form.prslextype, form.prsheadline];
    depend(s, itself, schema, &uses)?;
    Ok(itself)
}

/// `CREATE TEXT SEARCH TEMPLATE`.
pub(crate) fn define_template(
    s: &mut Session,
    names: &[Node],
    options: &[Node],
) -> SqlResult<ObjectAddress> {
    need_superuser(s, "templates")?;
    let (name, schema) = place(s, names)?;
    let oid = new_oid::<PgTsTemplate>(s)?;
    let mut form =
        PgTsTemplate { oid, tmplname: name, tmplnamespace: schema, ..PgTsTemplate::default() };
    const I: Oid = INTERNALOID;
    for option in define::options(options)? {
        match define::name(option) {
            "init" => form.tmplinit = method(s, option, &[I], I)?,
            "lexize" => form.tmpllexize = method(s, option, &[I; 4], I)?,
            other => {
                let text = format!("text search template parameter \"{other}\" not recognized");
                return Err(syntax(text));
            }
        }
    }
    if !form.tmpllexize.is_valid() {
        return Err(invalid("text search template lexize method is required"));
    }
    add(s, &form)?;
    let itself = ObjectAddress::new(PgTsTemplate::CATALOG, oid);
    depend(s, itself, schema, &[form.tmpllexize, form.tmplinit])?;
    Ok(itself)
}

/// An option of a dictionary as the catalogs keep it.
fn dictionary_option(s: &mut Session, option: &DefElem) -> SqlResult<DictOption> {
    let value = match &option.arg {
        Some(Node::Integer(value)) => OptionValue::Integer(*value),
        Some(Node::Float(value)) => OptionValue::Float(value.clone()),
        Some(Node::Boolean(value)) => OptionValue::Boolean(*value),
        _ => OptionValue::Text(define::string(s, option)?),
    };
    Ok(DictOption { name: define::name(option).to_owned(), value })
}

/// Tries the options of a dictionary with its template.
fn check_options(s: &mut Session, template: Oid, options: &[DictOption]) -> SqlResult<()> {
    let what = format!("text search template {template}");
    let form: PgTsTemplate = cached(s, CacheId::Tstemplateoid, &[template.into()], &what)?;
    if form.tmplinit.is_valid() {
        return dict::make(s, form.tmplinit, DictOptions(options.to_vec())).map(|_| ());
    }
    if options.is_empty() {
        return Ok(());
    }
    Err(syntax(format!("text search template \"{}\" does not accept options", form.tmplname)))
}

/// The options as their column keeps them.
fn kept(s: &Session, options: &[DictOption]) -> Option<String> {
    (!options.is_empty()).then(|| serialize(s, options))
}

/// `CREATE TEXT SEARCH DICTIONARY`.
pub(crate) fn define_dictionary(
    s: &mut Session,
    names: &[Node],
    options: &[Node],
) -> SqlResult<ObjectAddress> {
    let (name, schema) = place(s, names)?;
    can_create_in(s, schema)?;
    let mut template = Oid::INVALID;
    let mut own = Vec::new();
    for option in define::options(options)? {
        if define::name(option) == "template" {
            let name = define::qualified_name(option)?;
            template = by_name(s, PgTsTemplate::CATALOG, &name, false)?;
        } else {
            own.push(option);
        }
    }
    if !template.is_valid() {
        return Err(invalid("text search template is required"));
    }
    let own = own.into_iter().map(|o| dictionary_option(s, o)).collect::<SqlResult<Vec<_>>>()?;
    check_options(s, template, &own)?;
    let form = PgTsDict {
        oid: new_oid::<PgTsDict>(s)?,
        dictname: name,
        dictnamespace: schema,
        dictowner: s.user,
        dicttemplate: template,
        dictinitoption: kept(s, &own),
    };
    add(s, &form)?;
    let itself = ObjectAddress::new(PgTsDict::CATALOG, form.oid);
    record_owner(s, itself.catalog, itself.object, form.dictowner)?;
    record_on_current_extension(s, itself, false)?;
    let on = vec![
        ObjectAddress::new(PgNamespace::CATALOG, schema),
        ObjectAddress::new(PgTsTemplate::CATALOG, template),
    ];
    record_unique(s, itself, on, DependencyType::Normal)?;
    Ok(itself)
}

/// `ALTER TEXT SEARCH DICTIONARY`: an option with no value goes back to its default.
pub(crate) fn alter_dictionary(
    s: &mut Session,
    stmt: &AlterTSDictionaryStmt,
) -> SqlResult<ObjectAddress> {
    let oid = by_name(s, PgTsDict::CATALOG, &stmt.dictname, false)?;
    let what = format!("text search dictionary {oid}");
    let form: PgTsDict = cached(s, CacheId::Tsdictoid, &[oid.into()], &what)?;
    require_owner(s, PgTsDict::CATALOG, oid, ObjectType::ObjectTsdictionary, &stmt.dictname)?;
    let mut options = match &form.dictinitoption {
        Some(text) => deserialize(text)?,
        None => Vec::new(),
    };
    for option in define::options(&stmt.options)? {
        options.retain(|old| old.name != define::name(option));
        if option.arg.is_some() {
            options.push(dictionary_option(s, option)?);
        }
    }
    check_options(s, form.dicttemplate, &options)?;
    let dictinitoption = kept(s, &options);
    save(s, &PgTsDict { dictinitoption, ..form })?;
    Ok(ObjectAddress::new(PgTsDict::CATALOG, oid))
}

/// Fails unless the user owns an object.
fn require_owner(
    s: &mut Session,
    catalog: Oid,
    object: Oid,
    kind: ObjectType,
    names: &[Node],
) -> SqlResult<()> {
    let user = s.user;
    if owner_check(s, catalog, object, user)? {
        return Ok(());
    }
    Err(denied(teseladb_rel_catalog::acl::AclResult::NotOwner, kind, &name_list_to_string(names)))
}
