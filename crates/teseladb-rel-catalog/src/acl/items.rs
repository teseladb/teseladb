//! Translated from the functions of `aclitem` of utils/adt/acl.c of the reference (see NOTICE).

use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{
    Attribute, Datum, FnCall, Oid, PgFn, Row, Session, SqlError, SqlResult, TupleDesc, functions,
    record, states,
};
use teseladb_rel_nodes::*;

use super::{
    ALL_LETTERS, Acl, AclItem, PUBLIC, acl_default, grant_option_for, role_name_opt, role_oid,
};
use crate::bootstrap::BOOTSTRAP_SUPERUSER;
use crate::lsyscache::get_typcollation;

/// The longest name, with the zero the reference puts at its end.
const NAME_LENGTH: usize = 64;

/// The privileges by the order of their bits.
const NAMES: [&str; 15] = [
    "INSERT",
    "SELECT",
    "UPDATE",
    "DELETE",
    "TRUNCATE",
    "REFERENCES",
    "TRIGGER",
    "EXECUTE",
    "USAGE",
    "CREATE",
    "TEMPORARY",
    "CONNECT",
    "SET",
    "ALTER SYSTEM",
    "MAINTAIN",
];

/// How a privilege, which is one bit, is written in a command.
pub fn privilege_name(bit: u64) -> SqlResult<&'static str> {
    let place = usize::try_from(bit.trailing_zeros()).ok().filter(|_| bit.is_power_of_two());
    place
        .and_then(|n| NAMES.get(n).copied())
        .ok_or_else(|| SqlError::internal(format!("unrecognized aclright: {bit}")))
}

fn malformed(text: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_TEXT_REPRESENTATION, text)
}

fn is_space(c: u8) -> bool {
    c.is_ascii_whitespace() || c == 0x0b
}

/// What is left to read.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn spaces(&mut self) {
        let end = self.0.iter().position(|c| !is_space(*c)).unwrap_or(self.0.len());
        self.0 = &self.0[end..];
    }

    fn takes(&mut self, c: u8) -> bool {
        let found = self.0.first() == Some(&c);
        if found {
            self.0 = &self.0[1..];
        }
        found
    }

    /// A name, whole or in part between quotes; empty when there is none.
    fn name(&mut self) -> Result<String, SqlError> {
        self.spaces();
        let (mut out, mut quoted) = (Vec::new(), false);
        while let [c, rest @ ..] = self.0 {
            if !quoted && *c != b'"' && !(c.is_ascii_alphanumeric() || *c == b'_' || *c >= 0x80) {
                break;
            }
            self.0 = rest;
            // Two quotes inside the quotes are one of the name.
            if *c == b'"' && !(quoted && rest.first() == Some(&b'"')) {
                quoted = !quoted;
                continue;
            }
            if *c == b'"' {
                self.0 = &rest[1..];
            }
            if out.len() >= NAME_LENGTH - 1 {
                let detail = format!("Identifier must be less than {NAME_LENGTH} characters.");
                let error = SqlError::new(states::NAME_TOO_LONG, "identifier too long");
                return Err(error.detail(detail));
            }
            out.push(*c);
        }
        self.spaces();
        String::from_utf8(out).map_err(|_| malformed("invalid name"))
    }

    /// The letters after the `=`, each with a `*` when it can be granted.
    fn privileges(&mut self) -> Result<u64, SqlError> {
        let (mut bits, mut last) = (0, 0);
        while let [c, rest @ ..] = self.0 {
            if *c == b'*' {
                bits |= grant_option_for(last);
            } else if c.is_ascii_alphabetic() {
                let place = ALL_LETTERS.bytes().position(|l| l == *c).ok_or_else(|| {
                    let text = "invalid mode character: must be one of";
                    malformed(format!("{text} \"{ALL_LETTERS}\""))
                })?;
                last = 1 << place;
                bits |= last;
            } else {
                break;
            }
            self.0 = rest;
        }
        Ok(bits)
    }
}

/// A role that is there, or the error of the text.
fn grantee_of(s: &mut Session, name: &str) -> SqlResult<Result<Oid, SqlError>> {
    let oid = role_oid(s, name, true)?;
    let missing =
        || SqlError::new(states::UNDEFINED_OBJECT, format!("role \"{name}\" does not exist"));
    Ok(if oid.is_valid() { Ok(oid) } else { Err(missing()) })
}

/// The names and the privileges of `grantee=privileges/grantor`; the last one is `None` without its `/`.
fn split(text: &str) -> Result<(String, u64, Option<String>), SqlError> {
    let mut input = Reader(text.as_bytes());
    let mut name = input.name()?;
    if input.0.first() != Some(&b'=') {
        // There can be a word before the name that says what it is.
        if name != "group" && name != "user" {
            let hint = "ACL key word must be \"group\" or \"user\".";
            return Err(malformed(format!("unrecognized key word: \"{name}\"")).hint(hint));
        }
        name = input.name()?;
        if name.is_empty() {
            let hint = "A name must follow the \"group\" or \"user\" key word.";
            return Err(malformed("missing name").hint(hint));
        }
    }
    if !input.takes(b'=') {
        return Err(malformed("missing \"=\" sign"));
    }
    let bits = input.privileges()?;
    let grantor = if input.takes(b'/') { Some(input.name()?) } else { None };
    if grantor.as_ref().is_some_and(String::is_empty) {
        return Err(malformed("a name must follow the \"/\" sign"));
    }
    input.spaces();
    Ok((name, bits, grantor)).and_then(|found| match input.0 {
        [] => Ok(found),
        _ => Err(malformed("extra garbage at the end of the ACL specification")),
    })
}

/// Reads an entry of a list.
pub fn read_item(s: &mut Session, text: &str) -> SqlResult<Result<AclItem, SqlError>> {
    let (name, bits, grantor) = match split(text) {
        Ok(found) => found,
        Err(error) => return Ok(Err(error)),
    };
    let grantee = if name.is_empty() { Ok(PUBLIC) } else { grantee_of(s, &name)? };
    let grantee = match grantee {
        Ok(oid) => oid,
        Err(error) => return Ok(Err(error)),
    };
    let grantor = match grantor {
        Some(name) => match grantee_of(s, &name)? {
            Ok(oid) => oid,
            Err(error) => return Ok(Err(error)),
        },
        None => {
            let text = format!("defaulting grantor to user ID {BOOTSTRAP_SUPERUSER}");
            s.notice(SqlError::message(Severity::Warning, states::INVALID_GRANTOR, text));
            BOOTSTRAP_SUPERUSER
        }
    };
    Ok(Ok(AclItem { grantee, grantor, bits }))
}

fn quoted(name: &str) -> String {
    if name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
        return name.to_owned();
    }
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn role_text(s: &mut Session, role: Oid) -> SqlResult<String> {
    Ok(role_name_opt(s, role)?.map_or_else(|| role.to_string(), |n| quoted(&n)))
}

/// Writes an entry of a list.
pub fn write_item(s: &mut Session, item: AclItem) -> SqlResult<String> {
    let mut out = if item.grantee == PUBLIC { String::new() } else { role_text(s, item.grantee)? };
    out.push('=');
    for (place, letter) in ALL_LETTERS.chars().enumerate() {
        if item.privileges() & (1 << place) != 0 {
            out.push(letter);
        }
        if item.grant_options() & (1 << place) != 0 {
            out.push('*');
        }
    }
    out.push('/');
    Ok(out + &role_text(s, item.grantor)?)
}

fn item(call: &FnCall, n: usize) -> SqlResult<AclItem> {
    AclItem::from_bytes(call.arg_bytes(n)?)
}

fn aclitemin(s: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    match read_item(s, call.arg_str(0)?)? {
        Ok(item) => Ok(Some(item.to_bytes().into())),
        Err(error) => call.soft_fail(error),
    }
}

fn aclitemout(s: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    Ok(Some(write_item(s, item(call, 0)?)?.as_str().into()))
}

fn aclitem_eq(_: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    Ok(Some((item(call, 0)? == item(call, 1)?).into()))
}

fn hash(item: AclItem) -> i32 {
    (item.bits as u32).wrapping_add(item.grantee.0).wrapping_add(item.grantor.0) as i32
}

fn hash_aclitem(_: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    Ok(Some(hash(item(call, 0)?).into()))
}

fn hash_aclitem_extended(s: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    let (sum, seed) = (hash(item(call, 0)?), call.arg_i64(1)?);
    if seed == 0 {
        return Ok(Some(i64::from(sum as u32).into()));
    }
    s.call(functions::F_HASHINT4EXTENDED, Oid::INVALID, &[Some(sum.into()), Some(seed.into())])
}

fn acldefault(_: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    use ObjectType as K;
    let kind = match call.arg_char(0)? {
        b'c' => K::ObjectColumn,
        b'r' => K::ObjectTable,
        b's' => K::ObjectSequence,
        b'd' => K::ObjectDatabase,
        b'f' => K::ObjectFunction,
        b'l' => K::ObjectLanguage,
        b'L' => K::ObjectLargeobject,
        b'n' => K::ObjectSchema,
        b'p' => K::ObjectParameterAcl,
        b't' => K::ObjectTablespace,
        b'F' => K::ObjectFdw,
        b'S' => K::ObjectForeignServer,
        b'T' => K::ObjectType,
        other => {
            let text = format!("unrecognized object type abbreviation: {}", char::from(other));
            return Err(SqlError::internal(text));
        }
    };
    acl_default(kind, call.arg_oid(1)?)?.to_datum().map(Some)
}

fn aclinsert(_: &mut Session, _: &mut FnCall) -> SqlResult<Option<Datum>> {
    Err(SqlError::unsupported("aclinsert is no longer supported"))
}

fn aclremove(_: &mut Session, _: &mut FnCall) -> SqlResult<Option<Datum>> {
    Err(SqlError::unsupported("aclremove is no longer supported"))
}

fn aclcontains(_: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    let wanted = item(call, 1)?;
    let has = |i: &AclItem| {
        i.grantee == wanted.grantee
            && i.grantor == wanted.grantor
            && wanted.bits & i.bits == wanted.bits
    };
    Ok(Some(Acl::from_datum(call.arg(0)?)?.0.iter().any(has).into()))
}

fn makeaclitem(_: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    let bits = super::has::read_privileges(call.arg_str(2)?, |name| {
        let name = if name.eq_ignore_ascii_case("TEMP") { "TEMPORARY" } else { name };
        NAMES.iter().position(|n| n.eq_ignore_ascii_case(name)).map(|place| 1 << place)
    })?;
    let options = if call.arg_bool(3)? { grant_option_for(bits) } else { 0 };
    let item =
        AclItem { grantee: call.arg_oid(0)?, grantor: call.arg_oid(1)?, bits: bits | options };
    Ok(Some(item.to_bytes().into()))
}

fn aclexplode(s: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    let columns = [
        ("grantor", pg_type::OIDOID),
        ("grantee", pg_type::OIDOID),
        ("privilege_type", pg_type::TEXTOID),
        ("is_grantable", pg_type::BOOLOID),
    ];
    let mut described = Vec::with_capacity(columns.len());
    for (name, of) in columns {
        described.push(Attribute::new(name, of, -1, get_typcollation(s, of)?));
    }
    let mut rows = Vec::new();
    for item in Acl::from_datum(call.arg(0)?)?.0 {
        for (place, name) in NAMES.iter().enumerate() {
            if item.privileges() & (1 << place) == 0 {
                continue;
            }
            let grantable = item.grant_options() & (1 << place) != 0;
            rows.push(Row(vec![
                Some(item.grantor.into()),
                Some(item.grantee.into()),
                Some((*name).into()),
                Some(grantable.into()),
            ]));
        }
    }
    call.state.set.desc = Some(record::bless(s, &TupleDesc::new(described)));
    call.state.set.rows = Some(rows);
    Ok(None)
}

pub(super) const FUNCTIONS: &[(&str, PgFn)] = &[
    ("aclitemin", aclitemin),
    ("aclitemout", aclitemout),
    ("aclitem_eq", aclitem_eq),
    ("hash_aclitem", hash_aclitem),
    ("hash_aclitem_extended", hash_aclitem_extended),
    ("acldefault_sql", acldefault),
    ("aclinsert", aclinsert),
    ("aclremove", aclremove),
    ("aclcontains", aclcontains),
    ("makeaclitem", makeaclitem),
    ("aclexplode", aclexplode),
];
