//! Translated from `DefineType` and `AlterType` of commands/typecmds.c of the reference (see NOTICE): the types whose
//! values only their functions know.

use teseladb_rel_catalog::acl::is_superuser;
use teseladb_rel_catalog::forms::{Form, PgType};
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_typisdefined, get_typlen, get_typtype, is_true_array,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::ids::pg_type::*;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_nodes::{AlterTypeStmt, DefElem, Node};
use teseladb_rel_parse::analyze::type_name::typename_type;

use super::support::{Use, find_function};
use super::{
    NewType, add_array, create_shell, create_type, creation_place, exists, invalid, make_way,
    named_type, new_form, record_dependencies,
};
use crate::alter::types::{named, own};
use crate::define;
use crate::rows::{forms, new_oid, save, type_row};

fn superuser_only(text: &str) -> SqlError {
    SqlError::new(states::INSUFFICIENT_PRIVILEGE, text)
}

fn bad_value(text: String) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, text)
}

/// The options of a `CREATE TYPE`, each in its place.
#[derive(Default)]
struct Options<'a> {
    like: Option<&'a DefElem>,
    length: Option<&'a DefElem>,
    input: Option<&'a DefElem>,
    output: Option<&'a DefElem>,
    receive: Option<&'a DefElem>,
    send: Option<&'a DefElem>,
    modifier_in: Option<&'a DefElem>,
    modifier_out: Option<&'a DefElem>,
    analyze: Option<&'a DefElem>,
    subscript: Option<&'a DefElem>,
    category: Option<&'a DefElem>,
    preferred: Option<&'a DefElem>,
    delimiter: Option<&'a DefElem>,
    element: Option<&'a DefElem>,
    default: Option<&'a DefElem>,
    by_value: Option<&'a DefElem>,
    alignment: Option<&'a DefElem>,
    storage: Option<&'a DefElem>,
    collatable: Option<&'a DefElem>,
}

impl<'a> Options<'a> {
    fn of(s: &mut Session, list: &'a [Node], text: &str) -> SqlResult<Options<'a>> {
        let mut all = Options::default();
        for option in define::options(list)? {
            let place = match define::name(option) {
                "like" => &mut all.like,
                "internallength" => &mut all.length,
                "input" => &mut all.input,
                "output" => &mut all.output,
                "receive" => &mut all.receive,
                "send" => &mut all.send,
                "typmod_in" => &mut all.modifier_in,
                "typmod_out" => &mut all.modifier_out,
                "analyze" | "analyse" => &mut all.analyze,
                "subscript" => &mut all.subscript,
                "category" => &mut all.category,
                "preferred" => &mut all.preferred,
                "delimiter" => &mut all.delimiter,
                "element" => &mut all.element,
                "default" => &mut all.default,
                "passedbyvalue" => &mut all.by_value,
                "alignment" => &mut all.alignment,
                "storage" => &mut all.storage,
                "collatable" => &mut all.collatable,
                other => {
                    let message = format!("type attribute \"{other}\" not recognized");
                    let warning =
                        SqlError::message(Severity::Warning, states::SYNTAX_ERROR, message);
                    s.notice(warning.at(text, option.location));
                    continue;
                }
            };
            define::once(place, option, text)?;
        }
        Ok(all)
    }
}

/// The first byte of the value of an option.
fn letter(s: &mut Session, option: &DefElem) -> SqlResult<u8> {
    Ok(define::string(s, option)?.bytes().next().unwrap_or_default())
}

fn alignment(s: &mut Session, option: &DefElem) -> SqlResult<u8> {
    let written = define::string(s, option)?;
    Ok(match written.to_ascii_lowercase().as_str() {
        "double" | "float8" | "pg_catalog.float8" => TYPALIGN_DOUBLE,
        "int4" | "pg_catalog.int4" => TYPALIGN_INT,
        "int2" | "pg_catalog.int2" => TYPALIGN_SHORT,
        "char" | "pg_catalog.bpchar" => TYPALIGN_CHAR,
        _ => return Err(bad_value(format!("alignment \"{written}\" not recognized"))),
    })
}

fn storage(s: &mut Session, option: &DefElem) -> SqlResult<u8> {
    let written = define::string(s, option)?;
    Ok(match written.to_ascii_lowercase().as_str() {
        "plain" => TYPSTORAGE_PLAIN,
        "external" => TYPSTORAGE_EXTERNAL,
        "extended" => TYPSTORAGE_EXTENDED,
        "main" => TYPSTORAGE_MAIN,
        _ => return Err(bad_value(format!("storage \"{written}\" not recognized"))),
    })
}

/// What the options say of the values of a type, without its functions.
fn describe(
    s: &mut Session,
    options: &Options<'_>,
    mut form: PgType,
    text: &str,
) -> SqlResult<PgType> {
    if let Some(like) = options.like {
        let (like, _) = typename_type(s, &define::type_name(like)?, Some(text))?;
        form.typlen = like.typlen;
        form.typbyval = like.typbyval;
        form.typalign = like.typalign;
        form.typstorage = like.typstorage;
    }
    if let Some(option) = options.length {
        // The reference keeps the low half of what it reads.
        form.typlen = define::type_length(s, option)? as i16;
    }
    // A function whose name is not one is told before anything else of the type.
    let named = [
        options.input,
        options.output,
        options.receive,
        options.send,
        options.modifier_in,
        options.modifier_out,
        options.analyze,
        options.subscript,
    ];
    for option in named.into_iter().flatten() {
        define::qualified_name(option)?;
    }
    if let Some(option) = options.category {
        let written = define::string(s, option)?;
        form.typcategory = written.bytes().next().unwrap_or_default();
        if !(32..=126).contains(&form.typcategory) {
            let text = format!("invalid type category \"{written}\": must be simple ASCII");
            return Err(bad_value(text));
        }
    }
    if let Some(option) = options.preferred {
        form.typispreferred = define::boolean(s, option)?;
    }
    if let Some(option) = options.delimiter {
        form.typdelim = letter(s, option)?;
    }
    if let Some(option) = options.element {
        form.typelem = typename_type(s, &define::type_name(option)?, None)?.0.oid;
        if get_typtype(s, form.typelem)? == TYPTYPE_PSEUDO {
            let text = format!("array element type cannot be {}", format_type_be(s, form.typelem)?);
            return Err(SqlError::new(states::DATATYPE_MISMATCH, text));
        }
    }
    form.typdefault = options.default.map(|o| define::string(s, o)).transpose()?;
    if let Some(option) = options.by_value {
        form.typbyval = define::boolean(s, option)?;
    }
    if let Some(option) = options.alignment {
        form.typalign = alignment(s, option)?;
    }
    if let Some(option) = options.storage {
        form.typstorage = storage(s, option)?;
    }
    if let Some(option) = options.collatable
        && define::boolean(s, option)?
    {
        form.typcollation = DEFAULT_COLLATION_OID;
    }
    Ok(form)
}

/// Gives a type its functions.
fn call_with(s: &mut Session, options: &Options<'_>, form: &mut PgType) -> SqlResult<()> {
    if options.input.is_none() {
        return Err(invalid("type input function must be specified".to_owned()));
    }
    if options.output.is_none() {
        return Err(invalid("type output function must be specified".to_owned()));
    }
    if options.modifier_in.is_none() && options.modifier_out.is_some() {
        let text =
            "type modifier output function is useless without a type modifier input function";
        return Err(invalid(text.to_owned()));
    }
    let own = form.oid;
    for (option, how, place) in [
        (options.input, Use::Input, &mut form.typinput),
        (options.output, Use::Output, &mut form.typoutput),
        (options.receive, Use::Receive, &mut form.typreceive),
        (options.send, Use::Send, &mut form.typsend),
        (options.modifier_in, Use::ModifierIn, &mut form.typmodin),
        (options.modifier_out, Use::ModifierOut, &mut form.typmodout),
        (options.analyze, Use::Analyze, &mut form.typanalyze),
        (options.subscript, Use::Subscript, &mut form.typsubscript),
    ] {
        if let Some(option) = option {
            *place = find_function(s, how, &define::qualified_name(option)?, own)?;
        }
    }
    if options.subscript.is_none() && form.typelem.is_valid() {
        if !(form.typlen > 0 && !form.typbyval && get_typlen(s, form.typelem)? > 0) {
            let text = "element type cannot be specified without a subscripting function";
            return Err(bad_value(text.to_owned()));
        }
        form.typsubscript = functions::F_RAW_ARRAY_SUBSCRIPT_HANDLER;
    }
    Ok(())
}

/// `CREATE TYPE`, with its functions or only declared: `DefineType`.
pub fn define_type(
    s: &mut Session,
    names: &[Node],
    definition: &[Node],
    text: &str,
) -> SqlResult<ObjectAddress> {
    let user = s.user;
    if !is_superuser(s, user)? {
        return Err(superuser_only("must be superuser to create a base type"));
    }
    let (name, schema) = creation_place(s, names)?;
    let mut known = named_type(s, &name, schema)?;
    if known.is_valid() && get_typisdefined(s, known)? {
        if !make_way(s, known, &name, schema)? {
            return Err(exists(&name));
        }
        known = Oid::INVALID;
    }
    if definition.is_empty() {
        if known.is_valid() {
            return Err(exists(&name));
        }
        let oid = create_shell(s, &name, schema, user)?;
        return Ok(ObjectAddress::new(PgType::CATALOG, oid));
    }
    if !known.is_valid() {
        let text = format!("type \"{name}\" does not exist");
        return Err(SqlError::new(states::DUPLICATE_OBJECT, text).hint(
            "Create the type as a shell type, then create its I/O functions, then do a full CREATE TYPE.",
        ));
    }
    let options = Options::of(s, definition, text)?;
    let blank = PgType {
        typlen: -1,
        typtype: TYPTYPE_BASE,
        typcategory: TYPCATEGORY_USER,
        ..new_form(s, &name, schema)
    };
    let mut form = describe(s, &options, blank, text)?;
    form.oid = known;
    call_with(s, &options, &mut form)?;
    form.typarray = new_oid::<PgType>(s)?;
    // The declared type has its identifier already.
    let new = PgType { oid: Oid::INVALID, ..form.clone() };
    create_type(s, NewType { form: new, ..NewType::default() })?;
    add_array(s, &form)?;
    Ok(ObjectAddress::new(PgType::CATALOG, known))
}

/// What an `ALTER TYPE … SET` changes.
#[derive(Clone, Copy, Default)]
struct Changes {
    storage: Option<u8>,
    receive: Option<Oid>,
    send: Option<Oid>,
    modifier_in: Option<Oid>,
    modifier_out: Option<Oid>,
    analyze: Option<Oid>,
    subscript: Option<Oid>,
}

fn new_storage(s: &mut Session, option: &DefElem, form: &PgType) -> SqlResult<u8> {
    let to = storage(s, option)?;
    if to != TYPSTORAGE_PLAIN && form.typlen != -1 {
        return Err(invalid("fixed-size types must have storage PLAIN".to_owned()));
    }
    // Its functions may not know what a stored value looks like.
    if to == TYPSTORAGE_PLAIN && form.typstorage != TYPSTORAGE_PLAIN {
        return Err(invalid("cannot change type's storage to PLAIN".to_owned()));
    }
    Ok(to)
}

/// `ALTER TYPE … SET (…)`: `AlterType`.
pub fn alter_type(s: &mut Session, stmt: &AlterTypeStmt) -> SqlResult<ObjectAddress> {
    let form = named(s, &Node::List(stmt.type_name.clone()))?;
    let mut changes = Changes::default();
    let mut needs_superuser = false;
    for option in define::options(&stmt.options)? {
        let name = define::name(option);
        let (how, place) = match name {
            "storage" => {
                let to = new_storage(s, option, &form)?;
                needs_superuser |= to != form.typstorage && form.typstorage == TYPSTORAGE_PLAIN;
                changes.storage = Some(to);
                continue;
            }
            "receive" => (Use::Receive, &mut changes.receive),
            "send" => (Use::Send, &mut changes.send),
            "typmod_in" => (Use::ModifierIn, &mut changes.modifier_in),
            "typmod_out" => (Use::ModifierOut, &mut changes.modifier_out),
            "analyze" => (Use::Analyze, &mut changes.analyze),
            "subscript" => (Use::Subscript, &mut changes.subscript),
            "input" | "output" | "internallength" | "passedbyvalue" | "alignment" | "like"
            | "category" | "preferred" | "default" | "element" | "delimiter" | "collatable" => {
                let text = format!("type attribute \"{name}\" cannot be changed");
                return Err(SqlError::new(states::SYNTAX_ERROR, text));
            }
            _ => {
                let text = format!("type attribute \"{name}\" not recognized");
                return Err(SqlError::new(states::SYNTAX_ERROR, text));
            }
        };
        *place = Some(match &option.arg {
            Some(_) => find_function(s, how, &define::qualified_name(option)?, form.oid)?,
            None => Oid::INVALID,
        });
        needs_superuser = true;
    }
    if needs_superuser {
        let user = s.user;
        if !is_superuser(s, user)? {
            return Err(superuser_only("must be superuser to alter a type"));
        }
    } else {
        own(s, form.oid)?;
    }
    if form.typtype != TYPTYPE_BASE || is_true_array(&form) {
        let text = format!("{} is not a base type", format_type_be(s, form.oid)?);
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    let oid = form.oid;
    change(s, form, false, changes)?;
    Ok(ObjectAddress::new(PgType::CATALOG, oid))
}

/// Changes a type, its array and the domains over it: `AlterTypeRecurse`.
fn change(s: &mut Session, mut form: PgType, array: bool, changes: Changes) -> SqlResult<()> {
    s.check_stack()?;
    form.typstorage = changes.storage.unwrap_or(form.typstorage);
    for (place, new) in [
        (&mut form.typreceive, changes.receive),
        (&mut form.typsend, changes.send),
        (&mut form.typmodin, changes.modifier_in),
        (&mut form.typmodout, changes.modifier_out),
        (&mut form.typanalyze, changes.analyze),
        (&mut form.typsubscript, changes.subscript),
    ] {
        *place = new.unwrap_or(*place);
    }
    save(s, &form)?;
    let (oid, own_array) = (form.oid, form.typarray);
    let new = NewType { form, implicit_array: array, ..NewType::default() };
    record_dependencies(s, &new, array, false, true)?;
    let Changes { modifier_in, modifier_out, .. } = changes;
    if !array && own_array.is_valid() && (modifier_in.is_some() || modifier_out.is_some()) {
        let row = type_row(s, own_array)?;
        change(s, row, true, Changes { modifier_in, modifier_out, ..Changes::default() })?;
    }
    // A domain has functions of its own for the rest.
    let changes = Changes {
        receive: None,
        modifier_in: None,
        modifier_out: None,
        subscript: None,
        ..changes
    };
    if changes.storage.is_none() && changes.send.is_none() && changes.analyze.is_none() {
        return Ok(());
    }
    for domain in forms::<PgType>(s, &[(TYPBASETYPE, oid.into())])? {
        if domain.typtype == TYPTYPE_DOMAIN {
            change(s, domain, false, changes)?;
        }
    }
    Ok(())
}
