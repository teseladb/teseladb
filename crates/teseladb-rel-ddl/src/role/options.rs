//! The options of `CREATE ROLE` and `ALTER ROLE`.

use teseladb_rel_core::functions::F_TIMESTAMPTZ_IN;
use teseladb_rel_core::{Datum, Oid, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::{DefElem, Node};
use teseladb_sqlwire::rel::password::{PasswordType, encrypt_password, verify_password};

use crate::define;

/// The options that are given, each of them once.
#[derive(Default)]
pub(super) struct Options<'a> {
    pub(super) password: Option<&'a DefElem>,
    pub(super) superuser: Option<&'a DefElem>,
    pub(super) inherit: Option<&'a DefElem>,
    pub(super) createrole: Option<&'a DefElem>,
    pub(super) createdb: Option<&'a DefElem>,
    pub(super) login: Option<&'a DefElem>,
    pub(super) replication: Option<&'a DefElem>,
    pub(super) bypassrls: Option<&'a DefElem>,
    pub(super) limit: Option<&'a DefElem>,
    pub(super) until: Option<&'a DefElem>,
    /// The roles it will be a member of.
    pub(super) of: Option<&'a DefElem>,
    pub(super) members: Option<&'a DefElem>,
    pub(super) admins: Option<&'a DefElem>,
}

impl<'a> Options<'a> {
    /// Reads a list. `makes` is for a role that is new, and `members` for a list that can have members.
    pub(super) fn read(
        s: &mut Session,
        list: &'a [Node],
        text: &str,
        (makes, members): (bool, bool),
    ) -> SqlResult<Options<'a>> {
        let mut o = Options::default();
        for option in define::options(list)? {
            let place = match define::name(option) {
                "sysid" if makes => {
                    s.notice(SqlError::notice("SYSID can no longer be specified".to_owned()));
                    continue;
                }
                "password" => &mut o.password,
                "superuser" => &mut o.superuser,
                "inherit" => &mut o.inherit,
                "createrole" => &mut o.createrole,
                "createdb" => &mut o.createdb,
                "canlogin" => &mut o.login,
                "isreplication" => &mut o.replication,
                "bypassrls" => &mut o.bypassrls,
                "connectionlimit" => &mut o.limit,
                "validUntil" => &mut o.until,
                "rolemembers" if members => &mut o.members,
                "addroleto" if makes => &mut o.of,
                "adminmembers" if makes => &mut o.admins,
                other => {
                    let text = format!("option \"{other}\" not recognized");
                    return Err(SqlError::internal(text));
                }
            };
            define::once(place, option, text)?;
        }
        Ok(o)
    }

    /// The password, if one is given and it is not `NULL`.
    pub(super) fn password(&self) -> Option<&'a str> {
        self.password?.arg.as_ref()?.as_string()
    }

    /// How many connections the role can have.
    pub(super) fn limit(&self) -> SqlResult<Option<i32>> {
        let limit = self.limit.map(define::int32).transpose()?;
        match limit {
            Some(limit) if limit < -1 => {
                let text = format!("invalid connection limit: {limit}");
                Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text))
            }
            limit => Ok(limit),
        }
    }

    /// Until when the password is valid.
    pub(super) fn until(&self, s: &mut Session) -> SqlResult<Option<i64>> {
        let Some(text) = self.until.and_then(|o| o.arg.as_ref()?.as_string()) else {
            return Ok(None);
        };
        let args = [Some(Datum::text(text)), Some(Oid::INVALID.into()), Some((-1_i32).into())];
        s.call(F_TIMESTAMPTZ_IN, Oid::INVALID, &args)?.map(|at| at.as_i64()).transpose()
    }
}

/// Whether an attribute is asked for.
pub(super) fn on(option: Option<&DefElem>) -> Option<bool> {
    option.map(|o| matches!(o.arg, Some(Node::Boolean(true))))
}

/// A list of roles.
pub(super) fn list(option: Option<&DefElem>) -> &[Node] {
    match option.map(|o| &o.arg) {
        Some(Some(Node::List(list))) => list,
        _ => &[],
    }
}

/// What the catalog keeps of a password. An empty one is as none: many clients would not even try it.
pub(super) fn kept(s: &mut Session, role: &str, password: &str) -> SqlResult<Option<String>> {
    if password.is_empty() || verify_password(role, password, "") {
        let text = "empty string is not a valid password, clearing password";
        s.notice(SqlError::message(Severity::Notice, states::SUCCESSFUL_COMPLETION, text));
        return Ok(None);
    }
    let kind = PasswordType::of_setting(s.guc.get("password_encryption").unwrap_or_default());
    encrypt_password(s, kind, role, password).map(Some)
}
