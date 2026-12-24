//! Translated from commands/opclasscmds.c of the reference (see NOTICE): the operators and the functions of a family.

use teseladb_rel_catalog::dependency::{Deletion, DependencyType, drop_object, is_pinned, record};
use teseladb_rel_catalog::forms::{Form, PgAmop, PgAmproc, PgOperator, PgOpfamily, PgProc, PgType};
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_func_signature, get_oid, get_operator, op_input_types,
};
use teseladb_rel_catalog::namespace::name_list_to_string;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_amop::{AMOP_ORDER, AMOP_SEARCH};
use teseladb_rel_core::ids::pg_type::{BOOLOID, INT4OID, INT8OID, INTERNALOID, VOIDOID};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::Node;
use teseladb_rel_parse::analyze::type_name::typename_type_id_and_mod;

use super::{Method, invalid, syntax};
use crate::rows::{add, new_oid};

/// What a member of a family is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Kind {
    #[default]
    Operator,
    Function,
}

impl Kind {
    fn noun(self) -> &'static str {
        match self {
            Kind::Operator => "operator",
            Kind::Function => "function",
        }
    }
}

/// A member of a family (`OpFamilyMember`).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Member {
    pub kind: Kind,
    pub object: Oid,
    pub number: i16,
    pub left: Oid,
    pub right: Oid,
    pub sort_family: Oid,
    /// Whether what it is on cannot go without it.
    pub hard: bool,
    /// The class or the family it is a part of.
    pub on: ObjectAddress,
}

/// The types of a member, that are written once when they are the same.
pub(super) fn read_types(s: &mut Session, args: &[Node]) -> SqlResult<(Oid, Oid)> {
    let mut types = Vec::with_capacity(2);
    for arg in args.iter().take(2) {
        let Node::TypeName(name) = arg else {
            return Err(SqlError::internal("a type of a member is not one"));
        };
        types.push(typename_type_id_and_mod(s, name, None)?.0);
    }
    if args.len() > 2 {
        return Err(syntax("one or two argument types must be specified"));
    }
    match types[..] {
        [both] => Ok((both, both)),
        [left, right] => Ok((left, right)),
        _ => Err(SqlError::internal("a member has no types")),
    }
}

/// The types an operator or a function has in its family, when it can be there.
pub(super) fn member_of(
    s: &mut Session,
    method: &Method,
    member: Member,
    class_type: Option<Oid>,
) -> SqlResult<Member> {
    let (left, right) = match member.kind {
        Kind::Operator => operator_types(s, method, &member)?,
        Kind::Function => function_types(s, method, &member, class_type)?,
    };
    let or = |given: Oid, usual: Oid| if given.is_valid() { given } else { usual };
    let (left, right) = (or(member.left, left), or(member.right, right));
    if member.kind == Kind::Function {
        let of = class_type.unwrap_or_default();
        let (left, right) = (or(left, of), or(right, of));
        if !left.is_valid() || !right.is_valid() {
            let text = "associated data types must be specified for index support function";
            return Err(invalid(text));
        }
        return Ok(Member { left, right, ..member });
    }
    Ok(Member { left, right, ..member })
}

fn operator_types(s: &mut Session, method: &Method, member: &Member) -> SqlResult<(Oid, Oid)> {
    let missing =
        || SqlError::internal(format!("cache lookup failed for operator {}", member.object));
    let form = get_operator(s, member.object)?.ok_or_else(missing)?;
    if form.oprkind != b'b' {
        return Err(invalid("index operators must be binary"));
    }
    if member.sort_family.is_valid() {
        if !method.can.orders_by_operator {
            let name = &method.name;
            let text = format!("access method \"{name}\" does not support ordering operators");
            return Err(invalid(text));
        }
    } else if form.oprresult != BOOLOID {
        return Err(invalid("index search operators must return boolean"));
    }
    Ok((form.oprleft, form.oprright))
}

/// What is wrong with a function that has to take some arguments and give a type, when it is not for several types.
struct Shape<'a> {
    arguments: Vec<Oid>,
    result: Oid,
    member: &'a Member,
}

impl Shape<'_> {
    fn takes(&self, count: usize, text: &str) -> SqlResult<()> {
        if self.arguments.len() == count { Ok(()) } else { Err(invalid(text)) }
    }

    fn takes_internal(&self, text: &str) -> SqlResult<()> {
        if self.arguments[..] == [INTERNALOID] { Ok(()) } else { Err(invalid(text)) }
    }

    fn gives(&self, result: Oid, text: &str) -> SqlResult<()> {
        if self.result == result { Ok(()) } else { Err(invalid(text)) }
    }

    fn one_type(&self, text: &str) -> SqlResult<()> {
        if self.member.left == self.member.right { Ok(()) } else { Err(invalid(text)) }
    }
}

/// The types a function takes from its arguments, 0 when they do not say them.
fn function_types(
    s: &mut Session,
    method: &Method,
    member: &Member,
    class_type: Option<Oid>,
) -> SqlResult<(Oid, Oid)> {
    let (result, arguments) = get_func_signature(s, member.object)?;
    let of = Shape { arguments, result, member };
    let none = (Oid::INVALID, Oid::INVALID);
    if member.number == method.can.options_function {
        return options_function(&of, class_type).map(|()| none);
    }
    if method.can.ordered {
        return match member.number {
            1 => {
                of.takes(2, "ordering comparison functions must have two arguments")?;
                of.gives(INT4OID, "ordering comparison functions must return integer")?;
                Ok((of.arguments[0], of.arguments[1]))
            }
            2 => {
                of.takes_internal("ordering sort support functions must accept type \"internal\"")?;
                of.gives(VOIDOID, "ordering sort support functions must return void")?;
                Ok(none)
            }
            3 => {
                of.takes(5, "ordering in_range functions must have five arguments")?;
                of.gives(BOOLOID, "ordering in_range functions must return boolean")?;
                Ok((of.arguments[0], of.arguments[2]))
            }
            4 => {
                of.takes(1, "ordering equal image functions must have one argument")?;
                of.gives(BOOLOID, "ordering equal image functions must return boolean")?;
                of.one_type("ordering equal image functions must not be cross-type")?;
                Ok(none)
            }
            6 => {
                of.takes_internal("btree skip support functions must accept type \"internal\"")?;
                of.gives(VOIDOID, "btree skip support functions must return void")?;
                of.one_type("btree skip support functions must not be cross-type")?;
                Ok(none)
            }
            _ => Ok(none),
        };
    }
    if method.can.hashes {
        match member.number {
            1 => {
                of.takes(1, "hash function 1 must have one argument")?;
                of.gives(INT4OID, "hash function 1 must return integer")?;
            }
            2 => {
                of.takes(2, "hash function 2 must have two arguments")?;
                of.gives(INT8OID, "hash function 2 must return bigint")?;
            }
            _ => {}
        }
        let first = of.arguments.first().copied().unwrap_or_default();
        return Ok((first, first));
    }
    Ok(none)
}

fn options_function(of: &Shape<'_>, class_type: Option<Oid>) -> SqlResult<()> {
    let (left, right) = (of.member.left, of.member.right);
    match class_type {
        Some(class) => {
            if [left, right].into_iter().any(|t| t.is_valid() && t != class) {
                return Err(invalid(
                    "associated data types for operator class options parsing functions must match opclass input type",
                ));
            }
        }
        None => of.one_type(
            "left and right associated data types for operator class options parsing functions must match",
        )?,
    }
    if of.result != VOIDOID || of.arguments[..] != [INTERNALOID] {
        let error = invalid("invalid operator class options parsing function");
        return Err(error.hint(
            "Valid signature of operator class options parsing function is (internal) RETURNS void.",
        ));
    }
    Ok(())
}

/// A member with its types, for the messages.
fn types_text(s: &mut Session, member: &Member) -> SqlResult<String> {
    let left = format_type_be(s, member.left)?;
    Ok(format!("({left},{})", format_type_be(s, member.right)?))
}

/// Adds a member to those of a command, where it can be only once.
pub(super) fn push(s: &mut Session, list: &mut Vec<Member>, member: Member) -> SqlResult<()> {
    let key = |m: &Member| (m.kind, m.number, m.left, m.right);
    if list.iter().any(|m| key(m) == key(&member)) {
        let types = types_text(s, &member)?;
        let (noun, number) = (member.kind.noun(), member.number);
        return Err(invalid(format!("{noun} number {number} for {types} appears more than once")));
    }
    list.push(member);
    Ok(())
}

/// The row of a member of a family, or 0.
fn stored(s: &mut Session, family: Oid, member: &Member) -> SqlResult<Oid> {
    let cache = match member.kind {
        Kind::Operator => CacheId::Amopstrategy,
        Kind::Function => CacheId::Amprocnum,
    };
    let keys = [family.into(), member.left.into(), member.right.into(), member.number.into()];
    get_oid(s, cache, &keys)
}

/// The error of a member that a family has, or has not.
fn unexpected(
    s: &mut Session,
    family: &[Node],
    member: &Member,
    (state, what): (teseladb_rel_core::SqlState, &str),
) -> SqlResult<SqlError> {
    let (noun, number) = (member.kind.noun(), member.number);
    let (types, family) = (types_text(s, member)?, name_list_to_string(family));
    let text = format!("{noun} {number}{types} {what} in operator family \"{family}\"");
    Ok(SqlError::new(state, text))
}

/// Whether nothing else says that a member needs a type.
fn needs_type(s: &mut Session, of: Oid, member: &Member) -> SqlResult<bool> {
    if is_pinned(PgType::CATALOG, of) {
        return Ok(false);
    }
    Ok(match member.kind {
        Kind::Function => !get_func_signature(s, member.object)?.1.contains(&of),
        Kind::Operator => {
            let (left, right) = op_input_types(s, member.object)?;
            of != left && of != right
        }
    })
}

/// Puts the members in a family, the operators first. When they are added to it, they cannot be there.
pub(super) fn store(
    s: &mut Session,
    names: &[Node],
    method: Oid,
    family: Oid,
    members: &[Member],
    adding: bool,
) -> SqlResult<()> {
    for kind in [Kind::Operator, Kind::Function] {
        for member in members.iter().filter(|m| m.kind == kind) {
            if adding && stored(s, family, member)?.is_valid() {
                let what = (states::DUPLICATE_OBJECT, "already exists");
                return Err(unexpected(s, names, member, what)?);
            }
            store_one(s, method, family, member)?;
        }
    }
    Ok(())
}

fn store_one(s: &mut Session, method: Oid, family: Oid, m: &Member) -> SqlResult<()> {
    let (itself, needed) = match m.kind {
        Kind::Operator => {
            let oid = new_oid::<PgAmop>(s)?;
            let form = PgAmop {
                oid,
                amopfamily: family,
                amoplefttype: m.left,
                amoprighttype: m.right,
                amopstrategy: m.number,
                amoppurpose: if m.sort_family.is_valid() { AMOP_ORDER } else { AMOP_SEARCH },
                amopopr: m.object,
                amopmethod: method,
                amopsortfamily: m.sort_family,
            };
            add(s, &form)?;
            (ObjectAddress::new(PgAmop::CATALOG, oid), PgOperator::CATALOG)
        }
        Kind::Function => {
            let oid = new_oid::<PgAmproc>(s)?;
            let form = PgAmproc {
                oid,
                amprocfamily: family,
                amproclefttype: m.left,
                amprocrighttype: m.right,
                amprocnum: m.number,
                amproc: m.object,
            };
            add(s, &form)?;
            (ObjectAddress::new(PgAmproc::CATALOG, oid), PgProc::CATALOG)
        }
    };
    let (needs, part) = match m.hard {
        true => (DependencyType::Normal, DependencyType::Internal),
        false => (DependencyType::Auto, DependencyType::Auto),
    };
    record(s, itself, ObjectAddress::new(needed, m.object), needs)?;
    record(s, itself, m.on, part)?;
    if needs_type(s, m.left, m)? {
        record(s, itself, ObjectAddress::new(PgType::CATALOG, m.left), needs)?;
    }
    if m.left != m.right && needs_type(s, m.right, m)? {
        record(s, itself, ObjectAddress::new(PgType::CATALOG, m.right), needs)?;
    }
    if m.sort_family.is_valid() {
        record(s, itself, ObjectAddress::new(PgOpfamily::CATALOG, m.sort_family), needs)?;
    }
    Ok(())
}

/// Takes members out of a family.
pub(super) fn drop_members(
    s: &mut Session,
    names: &[Node],
    family: Oid,
    members: &[Member],
) -> SqlResult<()> {
    for kind in [Kind::Operator, Kind::Function] {
        for member in members.iter().filter(|m| m.kind == kind) {
            let oid = stored(s, family, member)?;
            if !oid.is_valid() {
                let what = (states::UNDEFINED_OBJECT, "does not exist");
                return Err(unexpected(s, names, member, what)?);
            }
            let catalog = match kind {
                Kind::Operator => PgAmop::CATALOG,
                Kind::Function => PgAmproc::CATALOG,
            };
            drop_object(s, ObjectAddress::new(catalog, oid), Deletion::default())?;
        }
    }
    Ok(())
}
