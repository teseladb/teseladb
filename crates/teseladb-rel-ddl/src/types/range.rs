//! Translated from `DefineRange` of commands/typecmds.c and `RangeCreate` of catalog/pg_range.c of the reference (see
//! NOTICE): the types of the ranges of another, with their multiranges and the functions that make them.

use teseladb_rel_catalog::acl::{denied_type, object_check, require};
use teseladb_rel_catalog::bootstrap::BOOTSTRAP_SUPERUSER;
use teseladb_rel_catalog::dependency::{DependencyType, record, record_all, unique};
use teseladb_rel_catalog::forms::{Form, PgOpclass, PgProc, PgRange, PgType, Vector};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::{
    format_type_be, func_volatile, get_func_name, get_func_rettype, get_opclass_input_type,
    get_typcollation, get_typisdefined, get_typlenbyvalalign, get_typtype, type_is_collatable,
};
use teseladb_rel_catalog::namespace::name_list_to_string;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::operator_group;
use teseladb_rel_catalog::typcache::{
    COERCION_CODE_EXPLICIT, COERCION_METHOD_FUNCTION, default_opclass, is_binary_coercible,
};
use teseladb_rel_core::ids::pg_am::BTREE_AM_OID;
use teseladb_rel_core::ids::pg_collation::COLLATION_RELATION_ID;
use teseladb_rel_core::ids::pg_language::INTERNALLANGUAGE_ID;
use teseladb_rel_core::ids::pg_proc::{
    PROARGMODE_VARIADIC, PROKIND_FUNCTION, PROPARALLEL_SAFE, PROVOLATILE_IMMUTABLE,
};
use teseladb_rel_core::ids::pg_type::{
    FLOAT8OID, TEXTOID, TYPALIGN_DOUBLE, TYPALIGN_INT, TYPCATEGORY_RANGE, TYPSTORAGE_EXTENDED,
    TYPTYPE_MULTIRANGE, TYPTYPE_PSEUDO, TYPTYPE_RANGE,
};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_lang::function_ddl::{
    NewCast, NewFunction, define as define_function, store_cast,
};
use teseladb_rel_nodes::{ACL_EXECUTE, ACL_USAGE, CreateRangeStmt, DefElem, Node, ObjectType};
use teseladb_rel_parse::analyze::func::{function_signature, lookup_function};
use teseladb_rel_parse::analyze::type_name::{lookup_collation, typename_type};

use super::support::no_function;
use super::{
    NewType, add_array, create_type, exists, invalid, make_way, multirange_name, named_type,
    new_form, place_for,
};
use crate::define;
use crate::rows::{add, new_oid};

fn mismatch(text: String) -> SqlError {
    SqlError::new(states::DATATYPE_MISMATCH, text)
}

fn syntax(text: String) -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, text)
}

/// The options of a `CREATE TYPE … AS RANGE`.
#[derive(Default)]
struct Options {
    subtype: Oid,
    class: Vec<Node>,
    collation: Vec<Node>,
    canonical: Vec<Node>,
    difference: Vec<Node>,
    multirange: Option<(String, Oid)>,
}

impl Options {
    fn of(s: &mut Session, list: &[Node], text: &str) -> SqlResult<Options> {
        let mut all = Options::default();
        for option in define::options(list)? {
            let place = match define::name(option) {
                "subtype" => {
                    if all.subtype.is_valid() {
                        return Err(define::conflicting(option, text));
                    }
                    all.subtype = typename_type(s, &define::type_name(option)?, None)?.0.oid;
                    continue;
                }
                "multirange_type_name" => {
                    if all.multirange.is_some() {
                        return Err(define::conflicting(option, text));
                    }
                    all.multirange = Some(place_for(s, &define::qualified_name(option)?)?);
                    continue;
                }
                "subtype_opclass" => &mut all.class,
                "collation" => &mut all.collation,
                "canonical" => &mut all.canonical,
                "subtype_diff" => &mut all.difference,
                other => {
                    return Err(syntax(format!("type attribute \"{other}\" not recognized")));
                }
            };
            keep(place, option, text)?;
        }
        Ok(all)
    }
}

fn keep(place: &mut Vec<Node>, option: &DefElem, text: &str) -> SqlResult<()> {
    if !place.is_empty() {
        return Err(define::conflicting(option, text));
    }
    *place = define::qualified_name(option)?;
    Ok(())
}

/// Lets a name be used unless a type that is defined has it. The array the server named gets another name, and a type that
/// is only declared, whose identifier this gives, is defined.
fn free(s: &mut Session, name: &str, schema: Oid) -> SqlResult<Oid> {
    let known = named_type(s, name, schema)?;
    if !known.is_valid() || !get_typisdefined(s, known)? {
        return Ok(known);
    }
    if make_way(s, known, name, schema)? { Ok(Oid::INVALID) } else { Err(exists(name)) }
}

/// The class that orders the ends of the ranges: `findRangeSubOpclass`.
fn order(s: &mut Session, name: &[Node], subtype: Oid) -> SqlResult<Oid> {
    if name.is_empty() {
        let class = default_opclass(s, subtype, BTREE_AM_OID)?;
        if class.is_valid() {
            return Ok(class);
        }
        let of = format_type_be(s, subtype)?;
        let text =
            format!("data type {of} has no default operator class for access method \"btree\"");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, text).hint(
            "You must specify an operator class for the range type or define a default operator class for the subtype.",
        ));
    }
    let class = operator_group(s, PgOpclass::CATALOG, BTREE_AM_OID, name, false)?;
    let input = get_opclass_input_type(s, class)?;
    if !is_binary_coercible(s, subtype, input)? {
        let (name, of) = (name_list_to_string(name), format_type_be(s, subtype)?);
        let text = format!("operator class \"{name}\" does not accept data type {of}");
        return Err(mismatch(text));
    }
    Ok(class)
}

/// The function a range is brought to one form with, or the one that subtracts its ends: `findRangeCanonicalFunction` and
/// `findRangeSubtypeDiffFunction`.
fn support(
    s: &mut Session,
    noun: &str,
    name: &[Node],
    arguments: &[Oid],
    (result, must): (Oid, &str),
) -> SqlResult<Oid> {
    let function = lookup_function(s, name, Some(arguments), true)?;
    if !function.is_valid() {
        return Err(no_function(s, name, arguments)?);
    }
    let signature = function_signature(s, &name_list_to_string(name), &[], arguments)?;
    if get_func_rettype(s, function)? != result {
        return Err(invalid(format!("range {noun} function {signature} must return {must}")));
    }
    if func_volatile(s, function)? != PROVOLATILE_IMMUTABLE {
        return Err(invalid(format!("range {noun} function {signature} must be immutable")));
    }
    let user = s.user;
    let allowed = object_check(s, PgProc::CATALOG, function, user, ACL_EXECUTE)?;
    let name = get_func_name(s, function)?.unwrap_or_default();
    require(allowed, ObjectType::ObjectFunction, &name)?;
    Ok(function)
}

/// `CREATE TYPE … AS RANGE`: `DefineRange`.
pub fn create_range(
    s: &mut Session,
    stmt: &CreateRangeStmt,
    text: &str,
) -> SqlResult<ObjectAddress> {
    let (name, schema) = place_for(s, &stmt.type_name)?;
    let shell = free(s, &name, schema)?;
    let options = Options::of(s, &stmt.params, text)?;
    let subtype = options.subtype;
    if !subtype.is_valid() {
        return Err(syntax("type attribute \"subtype\" is required".to_owned()));
    }
    if get_typtype(s, subtype)? == TYPTYPE_PSEUDO {
        return Err(mismatch(format!("range subtype cannot be {}", format_type_be(s, subtype)?)));
    }
    let user = s.user;
    let allowed = object_check(s, PgType::CATALOG, subtype, user, ACL_USAGE)?;
    if allowed != teseladb_rel_catalog::acl::AclResult::Ok {
        return Err(denied_type(s, allowed, subtype)?);
    }
    let class = order(s, &options.class, subtype)?;
    let collation = if !type_is_collatable(s, subtype)? {
        if !options.collation.is_empty() {
            let text = "range collation specified but subtype does not support collation";
            return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
        }
        Oid::INVALID
    } else if options.collation.is_empty() {
        get_typcollation(s, subtype)?
    } else {
        lookup_collation(s, &options.collation, None, -1)?
    };
    let mut canonical = Oid::INVALID;
    if !options.canonical.is_empty() {
        if !shell.is_valid() {
            let text = "cannot specify a canonical function without a pre-created shell type";
            return Err(invalid(text.to_owned()).hint(
                "Create the type as a shell type, then create its canonicalization function, then do a full CREATE TYPE.",
            ));
        }
        let must = (shell, "range type");
        canonical = support(s, "canonical", &options.canonical, &[shell], must)?;
    }
    let mut difference = Oid::INVALID;
    if !options.difference.is_empty() {
        let must = (FLOAT8OID, "type double precision");
        let arguments = [subtype, subtype];
        difference = support(s, "subtype diff", &options.difference, &arguments, must)?;
    }
    let (_, _, align) = get_typlenbyvalalign(s, subtype)?;
    let types = Types::make(s, (name, schema), align, options.multirange)?;
    // The functions are of these types.
    increment(s)?;
    types.finish(
        s,
        PgRange {
            rngsubtype: subtype,
            rngcollation: collation,
            rngsubopc: class,
            rngcanonical: canonical,
            rngsubdiff: difference,
            ..PgRange::default()
        },
    )
}

/// The types that come with a range.
struct Types {
    range: PgType,
    multirange: PgType,
}

impl Types {
    fn make(
        s: &mut Session,
        (name, schema): (String, Oid),
        align: u8,
        multirange: Option<(String, Oid)>,
    ) -> SqlResult<Types> {
        let blank = |s: &mut Session, name: &str, schema: Oid| -> SqlResult<PgType> {
            Ok(PgType {
                typcategory: TYPCATEGORY_RANGE,
                typalign: if align == TYPALIGN_DOUBLE { TYPALIGN_DOUBLE } else { TYPALIGN_INT },
                typstorage: TYPSTORAGE_EXTENDED,
                typarray: new_oid::<PgType>(s)?,
                ..new_form(s, name, schema)
            })
        };
        let mut range = PgType {
            typtype: TYPTYPE_RANGE,
            typinput: functions::F_RANGE_IN,
            typoutput: functions::F_RANGE_OUT,
            typreceive: functions::F_RANGE_RECV,
            typsend: functions::F_RANGE_SEND,
            typanalyze: functions::F_RANGE_TYPANALYZE,
            ..blank(s, &name, schema)?
        };
        range.oid = create_type(s, NewType { form: range.clone(), ..NewType::default() })?;
        let (other, place) = match multirange {
            Some((other, place)) => {
                free(s, &other, place)?;
                (other, place)
            }
            None => (multirange_name(s, &name, schema)?, schema),
        };
        let mut multirange = PgType {
            typtype: TYPTYPE_MULTIRANGE,
            typinput: functions::F_MULTIRANGE_IN,
            typoutput: functions::F_MULTIRANGE_OUT,
            typreceive: functions::F_MULTIRANGE_RECV,
            typsend: functions::F_MULTIRANGE_SEND,
            typanalyze: functions::F_MULTIRANGE_TYPANALYZE,
            ..blank(s, &other, place)?
        };
        multirange.oid =
            create_type(s, NewType { form: multirange.clone(), ..NewType::default() })?;
        add_array(s, &range)?;
        add_array(s, &multirange)?;
        Ok(Types { range, multirange })
    }

    /// Makes the functions of the types and the row that joins them: `RangeCreate`.
    fn finish(self, s: &mut Session, form: PgRange) -> SqlResult<ObjectAddress> {
        let Types { range, multirange } = self;
        let subtype = form.rngsubtype;
        let ends = [subtype, subtype, TEXTOID];
        let form = PgRange {
            rngtypid: range.oid,
            rngmultitypid: multirange.oid,
            rngconstruct2: constructor(s, &range, &range, "range_constructor2", &ends[..2])?,
            rngconstruct3: constructor(s, &range, &range, "range_constructor3", &ends)?,
            // These are in the schema of the range, whatever the one of their type.
            rngmltconstruct0: constructor(s, &multirange, &range, "multirange_constructor0", &[])?,
            rngmltconstruct1: {
                let arguments = [range.oid];
                constructor(s, &multirange, &range, "multirange_constructor1", &arguments)?
            },
            rngmltconstruct2: {
                let arguments = [range.typarray];
                constructor(s, &multirange, &range, VARIADIC, &arguments)?
            },
            ..form
        };
        add(s, &form)?;
        let own = ObjectAddress::new(PgType::CATALOG, range.oid);
        let on = [
            (PgType::CATALOG, form.rngsubtype),
            (PgOpclass::CATALOG, form.rngsubopc),
            (COLLATION_RELATION_ID, form.rngcollation),
            (PgProc::CATALOG, form.rngcanonical),
            (PgProc::CATALOG, form.rngsubdiff),
        ];
        let on = on.into_iter().filter(|(_, o)| o.is_valid());
        let on = unique(on.map(|(catalog, o)| ObjectAddress::new(catalog, o)).collect());
        record_all(s, own, &on, DependencyType::Normal)?;
        let other = ObjectAddress::new(PgType::CATALOG, multirange.oid);
        record(s, other, own, DependencyType::Internal)?;
        let cast = NewCast {
            source: range.oid,
            target: multirange.oid,
            function: form.rngmltconstruct1,
            casts: [Oid::INVALID; 2],
            context: COERCION_CODE_EXPLICIT,
            method: COERCION_METHOD_FUNCTION,
        };
        store_cast(s, &cast, DependencyType::Internal)?;
        Ok(own)
    }
}

const VARIADIC: &str = "multirange_constructor2";

/// A function that makes values of a type and goes with it: `makeRangeConstructors` and `makeMultirangeConstructors`.
fn constructor(
    s: &mut Session,
    of: &PgType,
    range: &PgType,
    source: &str,
    arguments: &[Oid],
) -> SqlResult<Oid> {
    let is_variadic = source == VARIADIC;
    let form = PgProc {
        proname: of.typname.clone(),
        pronamespace: range.typnamespace,
        proowner: BOOTSTRAP_SUPERUSER,
        prolang: INTERNALLANGUAGE_ID,
        procost: 1.0,
        prokind: PROKIND_FUNCTION,
        // An end that is null is one without a limit.
        proisstrict: of.typtype == TYPTYPE_MULTIRANGE,
        provolatile: PROVOLATILE_IMMUTABLE,
        proparallel: PROPARALLEL_SAFE,
        prorettype: of.oid,
        proargtypes: Vector(arguments.to_vec()),
        proallargtypes: is_variadic.then(|| arguments.to_vec()),
        proargmodes: is_variadic.then(|| vec![PROARGMODE_VARIADIC]),
        prosrc: source.to_owned(),
        ..PgProc::default()
    };
    let new = NewFunction {
        form,
        replace: false,
        validator: functions::F_FMGR_INTERNAL_VALIDATOR,
        body: None,
        defaults: Vec::new(),
        transforms: Vec::new(),
        config: None,
    };
    let function = define_function(s, new)?;
    record(s, function, ObjectAddress::new(PgType::CATALOG, of.oid), DependencyType::Internal)?;
    Ok(function.object)
}
