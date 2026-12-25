//! Translated from commands/variable.c of the reference and the other checks of single variables (see NOTICE).

use std::rc::Rc;

use teseladb_names::rel as names;
use teseladb_rel_catalog::acl;
use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_catalog::namespace::{by_name, split_identifiers};
use teseladb_rel_core::extension::SettingChecks;
use teseladb_rel_core::ids::{pg_am, pg_authid, pg_tablespace, pg_ts_config};
use teseladb_rel_core::quote::quote_qualified_identifier;
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{
    CacheId, Datum, Oid, Session, Severity, SqlError, SqlResult, functions, states,
};
use teseladb_rel_ddl::tablespace::{of_database, tablespace_oid};
use teseladb_rel_nodes::{ACL_CREATE, Node, ObjectType};

use super::state::{self, Extra};
use super::table::{Choice, Kind, Source, Variable};
use super::{value, zone};
use crate::encoding::Encoding;
use crate::{limits, txn};

type Checked = SqlResult<(Option<Rc<str>>, Extra)>;

/// The elements of a list of names, in lower case but for those between quotes; `None` if it is not one.
pub(crate) fn split(text: &str) -> Option<Vec<String>> {
    let mut rest = text.trim_ascii_start();
    let mut all = Vec::new();
    if rest.is_empty() {
        return Some(all);
    }
    loop {
        let name;
        if let Some(quoted) = rest.strip_prefix('"') {
            let mut end = 0;
            loop {
                end += quoted[end..].find('"')?;
                if !quoted[end + 1..].starts_with('"') {
                    break;
                }
                end += 2;
            }
            name = quoted[..end].replace("\"\"", "\"");
            rest = &quoted[end + 1..];
        } else {
            let end = rest.find(|c: char| c == ',' || c.is_ascii_whitespace());
            let end = end.unwrap_or(rest.len());
            if end == 0 {
                return None;
            }
            name = rest[..end].to_ascii_lowercase();
            rest = &rest[end..];
        }
        all.push(name);
        rest = rest.trim_ascii_start();
        if rest.is_empty() {
            return Some(all);
        }
        rest = rest.strip_prefix(',')?.trim_ascii_start();
    }
}

/// Whether a role is a superuser.
pub(crate) fn is_superuser(s: &mut Session, role: Oid) -> SqlResult<bool> {
    match s.lookup(CacheId::Authoid, &[role.into()])? {
        Some(row) => row.bool(pg_authid::ROLSUPER),
        None => Ok(false),
    }
}

/// Fails if a role was not granted the right to set a variable.
pub(super) fn may_set(s: &mut Session, name: &str, role: Oid) -> SqlResult<()> {
    let function = functions::F_HAS_PARAMETER_PRIVILEGE_OID_TEXT_TEXT;
    let args = [Some(role.into()), Some(Datum::text(name)), Some(Datum::text("SET"))];
    if s.call(function, Oid::INVALID, &args)?.map(|v| v.as_bool()).transpose()? == Some(true) {
        return Ok(());
    }
    let message = format!("permission denied to set parameter \"{name}\"");
    Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message))
}

fn list(v: &Variable, given: &str) -> SqlResult<Vec<String>> {
    split(given).ok_or_else(|| value::wrong(v, given).detail("List syntax is invalid."))
}

fn unrecognized(v: &Variable, given: &str, word: &str) -> SqlError {
    value::wrong(v, given).detail(format!("Unrecognized key word: \"{word}\"."))
}

fn is_on(s: &mut Session, name: &str) -> bool {
    s.guc.on(name, false)
}

/// Checks a value read by [`value::parse`], and gives the one to keep.
pub(super) fn check(s: &mut Session, v: &Variable, given: Rc<str>, source: Source) -> Checked {
    let name = v.name.to_ascii_lowercase();
    let same = |given: Rc<str>| Ok((Some(given), Extra::None));
    match &*name {
        "datestyle" => same(Rc::from(date_style(s, v, &given)?)),
        "timezone" | "log_timezone" => same(Rc::from(zone::check(s, v, &given)?)),
        "client_encoding" => {
            let encoding = Encoding::named(&given).ok_or_else(|| value::wrong(v, &given))?;
            same(Rc::from(encoding.name()))
        }
        "application_name" | "cluster_name" => same(Rc::from(clean_ascii(&given))),
        "role" => role(s, &given, source),
        "session_authorization" => session_role(s, &given, source),
        "seed" => {
            let set = source >= Source::Interactive;
            Ok((Some(given), if set { Extra::Seed } else { Extra::None }))
        }
        "standard_conforming_strings" if &*given == "off" => {
            Err(SqlError::unsupported("non-standard string literals are not supported"))
        }
        "default_with_oids" if &*given == "on" => {
            Err(SqlError::unsupported("tables declared WITH OIDS are not supported"))
        }
        "log_parser_stats" | "log_planner_stats" | "log_executor_stats"
            if &*given == "on" && is_on(s, "log_statement_stats") =>
        {
            Err(refused_bool(v)
                .detail("Cannot enable parameter when \"log_statement_stats\" is true."))
        }
        "log_statement_stats"
            if &*given == "on"
                && ["log_parser_stats", "log_planner_stats", "log_executor_stats"]
                    .iter()
                    .any(|name| is_on(s, name)) =>
        {
            Err(refused_bool(v).detail(
                "Cannot enable \"log_statement_stats\" when \"log_parser_stats\", \
                 \"log_planner_stats\", or \"log_executor_stats\" is true.",
            ))
        }
        "search_path"
        | "local_preload_libraries"
        | "output_plugin_libraries"
        | "session_preload_libraries" => {
            list(v, &given)?;
            same(given)
        }
        "log_min_messages" => same(Rc::from(log_levels(v, &given)?)),
        "log_connections" => {
            connections(v, &given)?;
            same(given)
        }
        "max_stack_depth" => {
            let most = s.deepest_stack().unwrap_or(usize::MAX);
            if given.parse::<usize>().is_ok_and(|kilobytes| kilobytes > most) {
                let hint = "Increase the platform's stack depth limit via \"ulimit -s\" or local equivalent.";
                return Err(refused(v, &given)
                    .detail(format!("\"max_stack_depth\" must not exceed {most}kB."))
                    .hint(hint));
            }
            same(given)
        }
        limits::NETWORKS => match limits::check_networks(&given) {
            Ok(()) => same(given),
            Err(why) => Err(value::wrong(v, &given).detail(why)),
        },
        "createrole_self_grant" => words(v, given, &["set", "inherit"]),
        "restrict_nonsystem_relation_kind" => words(v, given, &["view", "foreign-table"]),
        "default_text_search_config" => search_config(s, v, given, source),
        "default_table_access_method" => {
            named(s, v, given, is_table_method, "Table access method", source)
        }
        "default_tablespace" if given.is_empty() => same(given),
        "default_tablespace" => {
            let exists = |s: &mut Session, name: &str| {
                let filter = [(pg_tablespace::SPCNAME, Datum::text(name))];
                Ok(!s
                    .catalog()
                    .scan(s, pg_tablespace::TABLE_SPACE_RELATION_ID, &filter)?
                    .is_empty())
            };
            named(s, v, given, exists, "Tablespace", source)
        }
        "temp_tablespaces" => {
            temporary_spaces(s, v, &given, source)?;
            same(given)
        }
        "transaction_isolation" | "transaction_read_only" | "transaction_deferrable" => {
            check_mode(s, &name, &given)?;
            same(given)
        }
        _ => {
            let own = s.slot::<SettingChecks>().0.iter().find(|(n, _)| *n == name).map(|c| c.1);
            match own.map_or(Ok(()), |check| check(&given)) {
                Ok(()) => same(given),
                Err(why) if why.is_empty() => Err(refused(v, &given)),
                Err(why) => Err(refused(v, &given).detail(why)),
            }
        }
    }
}

/// The error of a value that the check of an extension refuses. The numbers go without quotes.
fn refused(v: &Variable, given: &str) -> SqlError {
    let shown = match v.kind {
        Kind::Text(_) | Kind::Enum(..) | Kind::Named(..) => return value::wrong(v, given),
        Kind::Bool(_) => {
            if given == "on" {
                "1"
            } else {
                "0"
            }
        }
        Kind::Int(..) | Kind::Real(..) => given,
    };
    let message = format!("invalid value for parameter \"{}\": {shown}", v.name);
    SqlError::new(states::INVALID_PARAMETER_VALUE, message)
}

/// The error of a boolean that a check refuses, which shows it as a number.
fn refused_bool(v: &Variable) -> SqlError {
    let message = format!("invalid value for parameter \"{}\": 1", v.name);
    SqlError::new(states::INVALID_PARAMETER_VALUE, message)
}

fn words(v: &Variable, given: Rc<str>, good: &[&str]) -> Checked {
    for word in list(v, &given)? {
        if !good.contains(&&*word) {
            return Err(unrecognized(v, &given, &word));
        }
    }
    Ok((Some(given), Extra::None))
}

/// Says that something a value names is not there yet, which is good for a value that is kept for later.
fn missing(s: &mut Session, kind: &str, name: &str) {
    let text = format!("{kind} \"{name}\" does not exist");
    s.notice(SqlError::message(Severity::Notice, states::UNDEFINED_OBJECT, text));
}

/// Whether there is an access method of tables with a name. Fails if it is one of indexes.
fn is_table_method(s: &mut Session, name: &str) -> SqlResult<bool> {
    let Some(row) = s.lookup(CacheId::Amname, &[Datum::text(name)])? else { return Ok(false) };
    if row.need(pg_am::AMTYPE)?.as_char()? == pg_am::AMTYPE_TABLE {
        return Ok(true);
    }
    let text = format!("access method \"{name}\" is not of type TABLE");
    Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text))
}

/// The tablespaces of the temporary objects: `check_temp_tablespaces`.
fn temporary_spaces(s: &mut Session, v: &Variable, given: &str, source: Source) -> SqlResult<()> {
    let names = list(v, given)?;
    if s.txn().depth(s) == 0 || !s.database.is_valid() {
        return Ok(());
    }
    for name in names.iter().filter(|name| !name.is_empty()) {
        let space = tablespace_oid(s, name, source <= Source::Test)?;
        if !space.is_valid() {
            if source == Source::Test {
                missing(s, "tablespace", name);
            }
            continue;
        }
        // The one of the database needs no right.
        if source < Source::Interactive || space == of_database(s)? {
            continue;
        }
        let (user, catalog) = (s.user, pg_tablespace::TABLE_SPACE_RELATION_ID);
        let may = acl::object_check(s, catalog, space, user, ACL_CREATE)?;
        acl::require(may, ObjectType::ObjectTablespace, name)?;
    }
    Ok(())
}

/// The name of something that has to be in a catalog.
fn named(
    s: &mut Session,
    v: &Variable,
    given: Rc<str>,
    exists: fn(&mut Session, &str) -> SqlResult<bool>,
    kind: &str,
    source: Source,
) -> Checked {
    if given.is_empty() {
        let detail = format!("\"{}\" cannot be empty.", v.name);
        return Err(value::wrong(v, &given).detail(detail));
    }
    if s.txn().depth(s) > 0 && !exists(s, &given)? {
        if source != Source::Test {
            let detail = format!("{kind} \"{given}\" does not exist.");
            return Err(value::wrong(v, &given).detail(detail));
        }
        missing(s, &kind.to_ascii_lowercase(), &given);
    }
    Ok((Some(given), Extra::None))
}

#[derive(Clone, Copy, Default)]
struct DateStyle {
    style: Option<&'static str>,
    order: Option<&'static str>,
}

fn read_date_style(
    s: &mut Session,
    v: &Variable,
    given: &str,
) -> SqlResult<(&'static str, &'static str)> {
    let mut read = DateStyle::default();
    // What a style or the default brings, which a word of its own wins over; the last one stays.
    let (mut loose_style, mut loose_order) = (None, None);
    let mut fits = true;
    let mut take = |slot: &mut Option<&'static str>, new: &'static str| {
        fits &= slot.is_none_or(|old| old == new);
        *slot = Some(new);
    };
    for word in list(v, given)? {
        match &*word {
            "iso" => take(&mut read.style, "ISO"),
            "sql" => take(&mut read.style, "SQL"),
            "german" => {
                take(&mut read.style, "German");
                if read.order.is_none() {
                    loose_order = Some("DMY");
                }
            }
            "ymd" => take(&mut read.order, "YMD"),
            "dmy" => take(&mut read.order, "DMY"),
            "mdy" | "us" => take(&mut read.order, "MDY"),
            "default" => {
                let reset = state::reset_value(s, v).value.unwrap_or_default();
                if !reset.eq_ignore_ascii_case("default") {
                    let (style, order) = read_date_style(s, v, &reset)?;
                    (loose_style, loose_order) = (Some(style), Some(order));
                }
            }
            w if w.starts_with(names::PRODUCT_LOWER) => take(&mut read.style, names::PRODUCT_SHORT),
            w if w.starts_with("euro") => take(&mut read.order, "DMY"),
            w if w.starts_with("noneuro") => take(&mut read.order, "MDY"),
            _ => return Err(unrecognized(v, given, &word)),
        }
    }
    if !fits {
        let detail = "Conflicting \"DateStyle\" specifications.";
        return Err(value::wrong(v, given).detail(detail));
    }
    let now = state::current(s, v).value.unwrap_or_default();
    let (style, order) = now.split_once(", ").unwrap_or(("ISO", "MDY"));
    let known = |all: [&'static str; 4], name: &str| all.into_iter().find(|n| *n == name);
    let style = known(["ISO", "SQL", "German", names::PRODUCT_SHORT], style).unwrap_or("ISO");
    let order = known(["YMD", "DMY", "MDY", "MDY"], order).unwrap_or("MDY");
    Ok((read.style.or(loose_style).unwrap_or(style), read.order.or(loose_order).unwrap_or(order)))
}

fn date_style(s: &mut Session, v: &Variable, given: &str) -> SqlResult<String> {
    let (style, order) = read_date_style(s, v, given)?;
    Ok(format!("{style}, {order}"))
}

/// A text with only the printable characters of ASCII; the bytes of the others are written in base 16.
pub(crate) fn clean_ascii(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    for b in text.bytes() {
        if (b' '..=b'~').contains(&b) {
            clean.push(char::from(b));
        } else {
            clean.push_str(&format!("\\x{b:02x}"));
        }
    }
    clean
}

/// A configuration of text search, whose name is kept with its schema: `check_default_text_search_config`.
fn search_config(s: &mut Session, v: &Variable, given: Rc<str>, source: Source) -> Checked {
    if s.txn().depth(s) == 0 || !s.database.is_valid() {
        return Ok((Some(given), Extra::None));
    }
    let names = split_identifiers(&given, '.').unwrap_or_default();
    let names: Vec<Node> = names.into_iter().map(Node::string).collect();
    let catalog = pg_ts_config::TSCONFIG_RELATION_ID;
    let oid = if names.is_empty() { Oid::INVALID } else { by_name(s, catalog, &names, true)? };
    if !oid.is_valid() {
        if source != Source::Test {
            return Err(value::wrong(v, &given));
        }
        missing(s, "text search configuration", &given);
        return Ok((Some(given), Extra::None));
    }
    let row = s.lookup(CacheId::Tsconfigoid, &[oid.into()])?.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for text search configuration {oid}"))
    })?;
    let schema = get_namespace_name(s, row.oid(pg_ts_config::CFGNAMESPACE)?)?;
    let name = row.need(pg_ts_config::CFGNAME)?.as_str()?;
    let whole = quote_qualified_identifier(s, schema.as_deref(), name);
    Ok((Some(Rc::from(whole)), Extra::None))
}

/// The levels of the log of each kind of process, in their order. A node has one kind for its sessions.
/// What `log_connections` names: the parts of a start, or one of the values it had when it was only whether.
fn connections(v: &Variable, given: &str) -> SqlResult<()> {
    const ALONE: [&str; 8] = ["off", "false", "no", "0", "on", "true", "yes", "1"];
    const PARTS: [&str; 5] =
        ["receipt", "authentication", "authorization", "setup_durations", "all"];
    let fail = |detail: String| Err(value::wrong(v, given).detail(detail));
    let is = |word: &str, all: &[&str]| all.iter().any(|one| one.eq_ignore_ascii_case(word));
    let Some(words) = split(given) else {
        return fail(format!("Invalid list syntax in parameter \"{}\".", v.name));
    };
    match words.first() {
        Some(first) if is(first, &ALONE) => {
            if words.len() == 1 {
                return Ok(());
            }
            return fail(format!(
                "Cannot specify log_connections option \"{first}\" in a list with other options."
            ));
        }
        _ => {}
    }
    match words.iter().find(|word| !is(word, &PARTS)) {
        Some(word) => fail(format!("Invalid option \"{word}\".")),
        None => Ok(()),
    }
}

fn log_levels(v: &Variable, given: &str) -> SqlResult<String> {
    let is_level = |word: &str| {
        let levels: &[Choice] = match state::known("log_min_error_statement").map(|v| v.kind) {
            Some(Kind::Enum(_, levels)) => levels,
            _ => &[],
        };
        levels.iter().any(|l| l.name == word)
    };
    let fail = |detail: String| Err(value::wrong(v, given).detail(detail));
    let mut default = false;
    let mut seen = Vec::new();
    let mut words = list(v, given)?;
    for word in &words {
        match word.split_once(':') {
            None if default => {
                return fail("Redundant specification of default log level.".to_owned());
            }
            None if !is_level(word) => {
                return fail(format!("Unrecognized log level: \"{word}\"."));
            }
            None => default = true,
            Some((kind, level)) if !is_level(level) => {
                return fail(format!(
                    "Unrecognized log level for process type \"{kind}\": \"{level}\"."
                ));
            }
            Some((kind, _)) if !PROCESS_KINDS.contains(&kind) => {
                return fail(format!("Unrecognized process type \"{kind}\"."));
            }
            Some((kind, _)) if seen.iter().any(|k| k == kind) => {
                return fail(format!(
                    "Redundant log level specification for process type \"{kind}\"."
                ));
            }
            Some((kind, _)) => seen.push(kind.to_owned()),
        }
    }
    if !default {
        return fail("Default log level was not defined.".to_owned());
    }
    // The level of the rest goes first.
    words.sort_by(|a, b| (a.contains(':'), a).cmp(&(b.contains(':'), b)));
    Ok(words.join(", "))
}

/// The kinds of processes the reference has, which `log_min_messages` can name.
const PROCESS_KINDS: [&str; 15] = [
    "archiver",
    "autovacuum",
    "backend",
    "bgworker",
    "bgwriter",
    "checkpointer",
    "ioworker",
    "postmaster",
    "slotsyncworker",
    "startup",
    "syslogger",
    "walreceiver",
    "walsender",
    "walsummarizer",
    "walwriter",
];

struct Role {
    oid: Oid,
}

fn find_role(s: &mut Session, name: &str, source: Source) -> SqlResult<Option<Role>> {
    if let Some(row) = s.lookup(CacheId::Authname, &[Datum::text(name)])? {
        return Ok(Some(Role { oid: row.oid(pg_authid::OID)? }));
    }
    let message = format!("role \"{name}\" does not exist");
    if source == Source::Test {
        s.notice(SqlError::message(Severity::Notice, states::UNDEFINED_OBJECT, message));
        return Ok(None);
    }
    Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message))
}

fn denied(s: &mut Session, what: &str, name: &str, source: Source) -> SqlResult<()> {
    let code = states::INSUFFICIENT_PRIVILEGE;
    if source == Source::Test {
        let message = format!("permission will be denied to set {what} \"{name}\"");
        s.notice(SqlError::message(Severity::Notice, code, message));
        return Ok(());
    }
    Err(SqlError::new(code, format!("permission denied to set {what} \"{name}\"")))
}

fn role(s: &mut Session, name: &str, source: Source) -> Checked {
    let kept = Some(Rc::from(name));
    if name == "none" {
        return Ok((kept, Extra::Role(Oid::INVALID)));
    }
    let Some(role) = find_role(s, name, source)? else { return Ok((kept, Extra::None)) };
    let args = [Some(s.session_user.into()), Some(role.oid.into()), Some(Datum::text("SET"))];
    let may = s.call(functions::F_PG_HAS_ROLE_OID_OID_TEXT, Oid::INVALID, &args)?;
    if may.map(|v| v.as_bool()).transpose()? != Some(true) {
        denied(s, "role", name, source)?;
        return Ok((kept, Extra::None));
    }
    Ok((kept, Extra::Role(role.oid)))
}

fn session_role(s: &mut Session, name: &str, source: Source) -> Checked {
    let kept = Some(Rc::from(name));
    let Some(role) = find_role(s, name, source)? else { return Ok((kept, Extra::None)) };
    let connected = super::authenticated(s);
    if role.oid != connected && !is_superuser(s, connected)? {
        denied(s, "session authorization", name, source)?;
        return Ok((kept, Extra::None));
    }
    Ok((kept, Extra::Role(role.oid)))
}

/// The level of isolation of a value of `transaction_isolation`.
pub(super) fn isolation(name: &str) -> Isolation {
    match name {
        "serializable" => Isolation::Serializable,
        "repeatable read" => Isolation::RepeatableRead,
        "read uncommitted" => Isolation::ReadUncommitted,
        _ => Isolation::ReadCommitted,
    }
}

/// The rules of `SET TRANSACTION`.
fn check_mode(s: &mut Session, name: &str, given: &str) -> SqlResult<()> {
    let depth = s.txn().depth(s);
    let (inside, reads) = (depth > 1, txn::has_read(s));
    let active = |message: &str| Err(SqlError::new(states::ACTIVE_SQL_TRANSACTION, message));
    if depth == 0 {
        return Ok(());
    }
    match name {
        "transaction_isolation" if isolation(given) != s.txn().isolation(s) => {
            if reads {
                active("SET TRANSACTION ISOLATION LEVEL must be called before any query")
            } else if inside {
                active("SET TRANSACTION ISOLATION LEVEL must not be called in a subtransaction")
            } else {
                Ok(())
            }
        }
        "transaction_read_only" if given == "off" && s.txn().read_only(s) => {
            if inside {
                active("cannot set transaction read-write mode inside a read-only transaction")
            } else if reads {
                active("transaction read-write mode must be set before any query")
            } else {
                Ok(())
            }
        }
        "transaction_deferrable" if inside => {
            active("SET TRANSACTION [NOT] DEFERRABLE cannot be called within a subtransaction")
        }
        "transaction_deferrable" if reads => {
            active("SET TRANSACTION [NOT] DEFERRABLE must be called before any query")
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_goes_to_the_log_of_a_connection_is_a_list_of_its_parts() {
        let v = state::known("log_connections").expect("a variable");
        let said = |given: &str| {
            connections(v, given).map_err(|e| (e.message, e.fields.detail.unwrap_or_default()))
        };
        for good in ["", "on", "No", "all", "receipt, Authorization", "setup_durations"] {
            assert_eq!(said(good), Ok(()), "{good}");
        }
        for (given, detail) in [
            (
                "on, receipt",
                "Cannot specify log_connections option \"on\" in a list with other options.",
            ),
            ("receipt, on", "Invalid option \"on\"."),
            ("tr", "Invalid option \"tr\"."),
            ("receipt,,all", "Invalid list syntax in parameter \"log_connections\"."),
        ] {
            let message = format!("invalid value for parameter \"log_connections\": \"{given}\"");
            assert_eq!(said(given), Err((message, detail.to_owned())), "{given}");
        }
    }

    #[test]
    fn a_list_of_names_is_split_as_in_the_reference() {
        let names = |t: &str| split(t).map(|v| v.join("|"));
        assert_eq!(names("\"a b\", \"C\", PG_catalog").as_deref(), Some("a b|C|pg_catalog"));
        assert_eq!(names("\"\"").as_deref(), Some(""));
        assert_eq!(names("  ").as_deref(), Some(""));
        assert_eq!(names("\"a\"\"b\"").as_deref(), Some("a\"b"));
        for bad in ["a,,b", "iso,", "a b", ",a", "\"a"] {
            assert_eq!(names(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_name_of_an_application_is_ascii() {
        assert_eq!(clean_ascii("a\t\u{f1}"), "a\\x09\\xc3\\xb1");
    }
}
