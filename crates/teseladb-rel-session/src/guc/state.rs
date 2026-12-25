//! Translated from utils/misc/guc.c of the reference (see NOTICE): the values of a session, where each one came from and
//! what it goes back to when a transaction or a function ends.

use std::borrow::Cow;
use std::rc::Rc;

use teseladb_rel_core::security::SecurityContext;
use teseladb_rel_core::{HashMap, Oid, Session, Severity, SqlError, SqlResult, states};

use super::generated::VARIABLES;
use super::lent::Lent;
use super::own;
use super::table::{Context, Kind, Source, Variable, flag};
use super::{check, effect, value};

/// The names some variables had before.
const OLD_NAMES: [(&str, &str); 3] = [
    ("sort_mem", "work_mem"),
    ("vacuum_mem", "maintenance_work_mem"),
    ("ssl_ecdh_curve", "ssl_groups"),
];

/// How far a change goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// `SET`: it stays if the transaction commits.
    Set,
    /// `SET LOCAL`: until the transaction ends.
    Local,
    /// The option of a function: until the function ends.
    Save,
}

/// What a value was worked out to be when it was checked.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum Extra {
    #[default]
    None,
    /// The role it names; an invalid one for `none`.
    Role(Oid),
    /// The random numbers start from it when it is set, and not when it comes back.
    Seed,
}

/// A value with its origin. The text is in the unit of the variable; `None` is a text without value.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Held {
    pub value: Option<Rc<str>>,
    pub extra: Extra,
    pub source: Source,
    pub context: Context,
    pub role: Oid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark {
    Save,
    Set,
    Local,
    /// A `SET` and then a `SET LOCAL`: the value of the first one is kept apart.
    SetLocal,
}

#[derive(Debug)]
struct Level {
    nest: usize,
    mark: Mark,
    prior: Held,
    masked: Option<Held>,
}

/// A variable that has had a value of its own.
#[derive(Debug)]
struct Entry {
    now: Held,
    reset: Held,
    levels: Vec<Level>,
}

/// The variables of a session.
#[derive(Debug, Default)]
pub(super) struct State {
    entries: HashMap<Rc<str>, Entry>,
    /// The variables that are not in the table: those of the extensions, and those that exist since their name is used.
    custom: HashMap<Rc<str>, Variable>,
    /// What the names of the variables of the extensions start with.
    reserved: Vec<String>,
    /// The variables whose new value waits until the node starts again.
    waiting: Vec<Rc<str>>,
    /// Those with something to go back to.
    levelled: Vec<Rc<str>>,
    /// Those whose value is not their default one, in the order they left it.
    given: Vec<Rc<str>>,
    /// How many transactions and functions are open.
    nest: usize,
    /// Those the client has to be told of, and what it was told the last time.
    changed: Vec<Cow<'static, str>>,
    reported: HashMap<Cow<'static, str>, String>,
}

/// The variable of the table with a name in lower case.
pub(super) fn known(name: &str) -> Option<&'static Variable> {
    let old = OLD_NAMES.iter().find(|(old, _)| *old == name).map(|(_, new)| *new);
    let name = old.unwrap_or(name);
    let key = |v: &Variable| v.name.bytes().map(|b| b.to_ascii_lowercase()).cmp(name.bytes());
    let listed = VARIABLES.binary_search_by(key).ok().map(|i| &VARIABLES[i]);
    listed.or_else(|| own::VARIABLES.iter().find(|v| v.name == name))
}

/// A variable with a name, if the session has it.
pub(super) fn find(s: &mut Session, name: &str) -> Option<Variable> {
    let name = name.to_ascii_lowercase();
    known(&name).cloned().or_else(|| s.slot::<State>().custom.get(&*name).cloned())
}

/// The error of a name that is of no variable.
pub(super) fn unknown(name: &str) -> SqlError {
    let message = format!("unrecognized configuration parameter \"{name}\"");
    SqlError::new(states::UNDEFINED_OBJECT, message)
}

/// Whether a name can be of a variable that is not in the table.
pub(super) fn is_custom_name(name: &str) -> bool {
    let part = |part: &str| {
        let mut chars = part.chars();
        let first = |c: char| c.is_ascii_alphabetic() || c == '_' || !c.is_ascii();
        chars.next().is_some_and(first) && chars.all(|c| first(c) || c.is_ascii_digit() || c == '$')
    };
    name.contains('.') && name.split('.').all(part)
}

/// Fails if a client cannot make a variable with a name.
pub(super) fn check_custom_name(s: &mut Session, name: &str) -> SqlResult<()> {
    if !name.contains('.') {
        return Err(unknown(name));
    }
    if !is_custom_name(name) {
        let message = format!("invalid configuration parameter name \"{name}\"");
        let detail =
            "Custom parameter names must be two or more simple identifiers separated by dots.";
        return Err(SqlError::new(states::INVALID_NAME, message).detail(detail));
    }
    let reserved = s.slot::<State>().reserved.iter().map(String::as_str);
    let reserved = reserved.chain(own::PREFIXES).find(|prefix| starts_with(name, prefix));
    if let Some(prefix) = reserved {
        let message = format!("invalid configuration parameter name \"{name}\"");
        let detail = format!("\"{prefix}\" is a reserved prefix.");
        return Err(SqlError::new(states::INVALID_NAME, message).detail(detail));
    }
    Ok(())
}

fn starts_with(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('.'))
}

/// Fails for a name that is of no variable and that a client could not make: `check_GUC_name_for_parameter_acl`.
pub fn check_name(s: &mut Session, name: &str) -> SqlResult<()> {
    if find(s, name).is_some() { Ok(()) } else { check_custom_name(s, name) }
}

/// The variable of a name, made now if it can be one of a client.
pub(super) fn find_or_make(s: &mut Session, name: &str) -> SqlResult<Variable> {
    if let Some(variable) = find(s, name) {
        return Ok(variable);
    }
    check_custom_name(s, name)?;
    let variable = Variable {
        name: Cow::Owned(name.to_owned()),
        context: Context::Userset,
        group: "Customized Options",
        short: "GUC placeholder variable",
        long: None,
        flags: flag::NO_SHOW_ALL | flag::NOT_IN_SAMPLE | flag::CUSTOM,
        unit: None,
        kind: Kind::Text(None),
    };
    let key = Rc::from(name.to_ascii_lowercase());
    s.slot::<State>().custom.insert(key, variable.clone());
    Ok(variable)
}

/// What the variables of the table are before anybody changes them, for whoever reads them. Those that are worked out when
/// a session starts have nothing until then.
pub(crate) fn boot_values() -> HashMap<Rc<str>, Rc<str>> {
    const WORKED_OUT: [&str; 4] =
        ["client_encoding", "data_checksums", "max_stack_depth", "server_encoding"];
    let all = VARIABLES.iter().filter(|v| !WORKED_OUT.contains(&&*v.name));
    all.filter_map(|v| Some((Rc::from(v.name.to_ascii_lowercase()), value::boot(v)?))).collect()
}

fn boot(variable: &Variable) -> Held {
    Held {
        value: value::boot(variable),
        extra: Extra::None,
        source: Source::Default,
        context: Context::Internal,
        role: Oid::INVALID,
    }
}

/// The value of a variable, in its unit.
pub(super) fn current(s: &mut Session, variable: &Variable) -> Held {
    let name = variable.name.to_ascii_lowercase();
    let entry = s.slot::<State>().entries.get(&*name);
    entry.map_or_else(|| boot(variable), |e| e.now.clone())
}

/// The value a variable goes back to.
pub(super) fn reset_value(s: &mut Session, variable: &Variable) -> Held {
    let name = variable.name.to_ascii_lowercase();
    let entry = s.slot::<State>().entries.get(&*name);
    entry.map_or_else(|| boot(variable), |e| e.reset.clone())
}

/// A change of a variable.
#[derive(Clone, Copy, Debug)]
pub struct Change<'a> {
    /// The variable.
    pub name: &'a str,
    /// The new value; `None` for the one it goes back to.
    pub value: Option<&'a str>,
    /// Who changes it.
    pub context: Context,
    /// Where the value comes from.
    pub source: Source,
    /// How far it goes.
    pub action: Action,
}

fn runtime(message: String) -> SqlError {
    SqlError::new(states::CANT_CHANGE_RUNTIME_PARAM, message)
}

fn check_context(s: &mut Session, v: &Variable, change: &Change<'_>, role: Oid) -> SqlResult<()> {
    let (name, from) = (&*v.name, change.context);
    match v.context {
        Context::Internal if from != Context::Internal => {
            Err(runtime(format!("parameter \"{name}\" cannot be changed")))
        }
        Context::Postmaster if from != Context::Postmaster => Err(runtime(format!(
            "parameter \"{name}\" cannot be changed without restarting the server"
        ))),
        Context::Sighup if !matches!(from, Context::Sighup | Context::Postmaster) => {
            Err(runtime(format!("parameter \"{name}\" cannot be changed now")))
        }
        Context::SuBackend if from == Context::Backend => check::may_set(s, name, role),
        Context::SuBackend | Context::Backend
            if from > Context::Backend && change.source != Source::Client =>
        {
            let message = format!("parameter \"{name}\" cannot be set after connection start");
            Err(runtime(message))
        }
        Context::Suset if matches!(from, Context::Userset | Context::Backend) => {
            check::may_set(s, name, role)
        }
        _ => Ok(()),
    }
}

/// Changes a variable, or only checks that it could. `false` if a stronger value stays.
pub fn set(s: &mut Session, change: Change<'_>, really: bool) -> SqlResult<bool> {
    let role = s.user;
    set_as(s, change, role, really)
}

/// The same, with the rights of a role.
fn set_as(s: &mut Session, change: Change<'_>, role: Oid, really: bool) -> SqlResult<bool> {
    let v = find_or_make(s, change.name)?;
    check_context(s, &v, &change, role)?;
    if v.has(flag::NOT_WHILE_SEC_REST) {
        let place = *s.slot::<SecurityContext>();
        let within = match (place.local_user, place.restricted) {
            (true, _) => Some("function"),
            (false, true) => Some("operation"),
            (false, false) => None,
        };
        if let Some(what) = within {
            let kind = if place.local_user { "definer" } else { "restricted" };
            let message =
                format!("cannot set parameter \"{}\" within security-{kind} {what}", v.name);
            return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
        }
    }
    if v.has(flag::NO_RESET) {
        let refused = match (change.value, change.action) {
            (None, _) => Some("reset"),
            (_, Action::Save) => Some("set locally in functions"),
            _ => None,
        };
        if let Some(what) = refused {
            let message = format!("parameter \"{}\" cannot be {what}", v.name);
            return Err(SqlError::unsupported(message));
        }
    }
    let makes_default = really
        && change.source <= Source::Override
        && (change.value.is_some() || change.source == Source::Default);
    let now = current(s, &v);
    let really = if now.source > change.source {
        if really && !makes_default {
            return Ok(false);
        }
        false
    } else {
        really
    };
    let held = match change.value {
        Some(text) => {
            let parsed = value::parse(&v, text)?;
            let (value, extra) = check::check(s, &v, parsed, change.source)?;
            let (source, context) = (change.source, change.context);
            Held { value, extra, source, context, role }
        }
        None if change.source == Source::Default => boot(&v),
        None => reset_value(s, &v),
    };
    let key: Rc<str> = Rc::from(v.name.to_ascii_lowercase());
    if key.starts_with("transaction_") && v.has(flag::NO_RESET) {
        // The transaction keeps its own modes, and puts them back when one inside it is undone.
        if really {
            effect::set_mode(s, &key, held.value.as_deref().unwrap_or_default())?;
        }
        return Ok(really);
    }
    if really {
        if !makes_default {
            push(s, &v, &key, change.action);
        }
        assign(s, &v, &key, held.clone())?;
        // The role belongs to the session user, so it goes when that one changes.
        if &*key == "session_authorization" {
            let source = match change.source {
                Source::Override => Source::DynamicDefault,
                other => other,
            };
            let value = change.value.map(|_| "none");
            set(s, Change { name: "role", value, source, ..change }, true)?;
        }
    }
    if makes_default {
        let entry = entry(s, &v, &key);
        if entry.reset.source <= held.source {
            entry.reset = held.clone();
        }
        for level in entry.levels.iter_mut().filter(|l| l.prior.source <= held.source) {
            level.prior = held.clone();
        }
    }
    Ok(really)
}

fn entry<'a>(s: &'a mut Session, v: &Variable, key: &Rc<str>) -> &'a mut Entry {
    let entries = &mut s.slot::<State>().entries;
    entries.entry(key.clone()).or_insert_with(|| {
        let boot = boot(v);
        Entry { now: boot.clone(), reset: boot, levels: Vec::new() }
    })
}

/// Makes a value the one in use.
fn assign(s: &mut Session, v: &Variable, key: &Rc<str>, held: Held) -> SqlResult<()> {
    match &held.value {
        Some(text) => s.guc.set(key, text),
        None => s.guc.clear(key),
    }
    entry(s, v, key).now = held.clone();
    let state = s.slot::<State>();
    if held.source == Source::Default {
        state.given.retain(|name| name != key);
    } else if !state.given.contains(key) {
        state.given.push(key.clone());
    }
    if v.has(flag::REPORT) && !state.changed.contains(&v.name) {
        state.changed.push(v.name.clone());
    }
    effect::assign(s, key, &held)
}

/// Keeps the value a variable has before a change that may be undone.
fn push(s: &mut Session, v: &Variable, key: &Rc<str>, action: Action) {
    let nest = s.slot::<State>().nest;
    if nest == 0 {
        return;
    }
    let entry = entry(s, v, key);
    if let Some(level) = entry.levels.last_mut().filter(|l| l.nest >= nest) {
        match action {
            Action::Set => {
                level.masked = None;
                level.mark = Mark::Set;
            }
            Action::Local if level.mark == Mark::Set => {
                level.masked = Some(entry.now.clone());
                level.mark = Mark::SetLocal;
            }
            Action::Local | Action::Save => {}
        }
        return;
    }
    let mark = match action {
        Action::Set => Mark::Set,
        Action::Local => Mark::Local,
        Action::Save => Mark::Save,
    };
    let first = entry.levels.is_empty();
    entry.levels.push(Level { nest, mark, prior: entry.now.clone(), masked: None });
    if first {
        s.slot::<State>().levelled.push(key.clone());
    }
}

/// A transaction or a function starts. Gives its level, for [`end_level`].
pub fn begin_level(s: &mut Session) -> usize {
    let state = s.slot::<State>();
    state.nest += 1;
    state.nest
}

/// A transaction or a function ends, with those inside it.
pub fn end_level(s: &mut Session, commits: bool, nest: usize) -> SqlResult<()> {
    let mut result = Ok(());
    let names = std::mem::take(&mut s.slot::<State>().levelled);
    for key in names {
        let Some(v) = find(s, &key) else { continue };
        while let Some(back) = unwind(entry(s, &v, &key), commits, nest) {
            if let Some(held) = back.filter(|held| entry(s, &v, &key).now != *held) {
                let held = match held.extra {
                    Extra::Seed => Held { extra: Extra::None, ..held },
                    _ => held,
                };
                // One that cannot come back does not keep the others from it.
                result = result.and(assign(s, &v, &key, held));
            }
        }
        if !entry(s, &v, &key).levels.is_empty() {
            s.slot::<State>().levelled.push(key);
        }
    }
    s.slot::<State>().nest = nest.saturating_sub(1);
    result
}

/// Ends the last level of a variable that is of `nest` or inside it: `None` if there is none, and the value that comes back
/// if one does.
fn unwind(entry: &mut Entry, commits: bool, nest: usize) -> Option<Option<Held>> {
    let level = entry.levels.pop_if(|l| l.nest >= nest)?;
    if !commits || level.mark == Mark::Save {
        return Some(Some(level.prior));
    }
    if level.nest == 1 {
        return Some(match level.mark {
            Mark::SetLocal => level.masked,
            Mark::Set => None,
            Mark::Local | Mark::Save => Some(level.prior),
        });
    }
    let outer = level.nest - 1;
    let Some(before) = entry.levels.last_mut().filter(|l| l.nest >= outer) else {
        // Nothing changed it in the one that holds this one: the level is now of that one.
        entry.levels.push(Level { nest: outer, ..level });
        return if outer >= nest { Some(None) } else { None };
    };
    match level.mark {
        Mark::Set => {
            before.masked = None;
            before.mark = Mark::Set;
        }
        Mark::Local if before.mark == Mark::Set => {
            before.masked = Some(level.prior);
            before.mark = Mark::SetLocal;
        }
        Mark::SetLocal => {
            before.masked = level.masked;
            before.mark = Mark::SetLocal;
        }
        Mark::Local | Mark::Save => {}
    }
    Some(None)
}

/// `RESET ALL`.
pub fn reset_all(s: &mut Session) -> SqlResult<()> {
    let mut names: Vec<Rc<str>> = s.slot::<State>().entries.keys().cloned().collect();
    names.sort();
    for key in names {
        let Some(v) = find(s, &key) else { continue };
        let now = current(s, &v);
        let changes = matches!(v.context, Context::Suset | Context::Userset);
        if !changes || v.has(flag::NO_RESET_ALL) || now.source <= Source::Override {
            continue;
        }
        push(s, &v, &key, Action::Set);
        let reset = reset_value(s, &v);
        assign(s, &v, &key, reset)?;
    }
    Ok(())
}

/// The variables the client has to be told of, with what it is told, if it is not what it knows.
pub(super) fn take_changes(s: &mut Session) -> Vec<(Cow<'static, str>, String)> {
    let changed = std::mem::take(&mut s.slot::<State>().changed);
    let mut told = Vec::new();
    for name in changed {
        let Some(v) = find(s, &name) else { continue };
        let text = super::show::shown(s, &v, false);
        let reported = &mut s.slot::<State>().reported;
        if reported.get(&name) != Some(&text) {
            reported.insert(name.clone(), text.clone());
            told.push((name, text));
        }
    }
    told
}

/// Every variable the client is told of when it connects.
pub(super) fn report_all(s: &mut Session) {
    let names = VARIABLES.iter().filter(|v| v.has(flag::REPORT)).map(|v| v.name.clone());
    let state = s.slot::<State>();
    state.changed = names.collect();
    state.reported.clear();
}

/// Adds the variable of an extension. The value a client gave it before is given again, now that it is known what it can be.
pub(super) fn define(s: &mut Session, v: Variable) -> SqlResult<()> {
    let key: Rc<str> = Rc::from(v.name.to_ascii_lowercase());
    let taken = |v: &Variable| !v.has(flag::CUSTOM);
    if known(&key).is_some() || s.slot::<State>().custom.get(&key).is_some_and(taken) {
        let message = format!("attempt to redefine parameter \"{}\"", v.name);
        return Err(SqlError::internal(message));
    }
    let state = s.slot::<State>();
    let held = state.entries.remove(&key);
    state.levelled.retain(|name| *name != key);
    state.given.retain(|name| *name != key);
    state.custom.insert(key.clone(), v.clone());
    s.guc.clear(&key);
    // What reads it finds its default there.
    if let Some(value) = value::boot(&v) {
        s.guc.set(&key, &value);
    }
    let Some(held) = held else { return Ok(()) };
    if held.reset.value.is_some() {
        give_again(s, &v, &held.reset, Action::Set);
    }
    if held.levels.is_empty() {
        if held.now != held.reset {
            give_again(s, &v, &held.now, Action::Set);
            entry(s, &v, &key).levels.clear();
            s.slot::<State>().levelled.retain(|name| *name != key);
        }
        return Ok(());
    }
    for (at, level) in held.levels.iter().enumerate() {
        if at == 0 && level.prior != held.reset {
            give_again(s, &v, &level.prior, Action::Set);
            entry(s, &v, &key).levels.clear();
            s.slot::<State>().levelled.retain(|name| *name != key);
        }
        let now = held.levels.get(at + 1).map_or(&held.now, |next| &next.prior);
        let before = entry(s, &v, &key).levels.len();
        match (level.mark, &level.masked) {
            (Mark::SetLocal, Some(masked)) => {
                give_again(s, &v, masked, Action::Set);
                give_again(s, &v, now, Action::Local);
            }
            (Mark::Set | Mark::SetLocal, _) => give_again(s, &v, now, Action::Set),
            (Mark::Local, _) => give_again(s, &v, now, Action::Local),
            (Mark::Save, _) => give_again(s, &v, now, Action::Save),
        }
        let levels = &mut entry(s, &v, &key).levels;
        if levels.len() > before
            && let Some(last) = levels.last_mut()
        {
            last.nest = level.nest;
        }
    }
    Ok(())
}

/// Gives a variable a value it had. One it cannot have is a warning.
fn give_again(s: &mut Session, v: &Variable, held: &Held, action: Action) {
    let (value, context, source) = (held.value.as_deref(), held.context, held.source);
    let change = Change { name: &v.name, value, context, source, action };
    if let Err(e) = set_as(s, change, held.role, true) {
        s.notice(SqlError { severity: Severity::Warning, ..e });
    }
}

/// Keeps the names that start with a prefix for an extension. Gives the variables of clients that had it, which are no more.
pub(super) fn reserve(s: &mut Session, prefix: &str) -> Vec<String> {
    let state = s.slot::<State>();
    let taken = |v: &&Variable| v.has(flag::CUSTOM) && starts_with(&v.name, prefix);
    let mut gone: Vec<String> =
        state.custom.values().filter(taken).map(|v| v.name.to_string()).collect();
    gone.sort();
    for name in &gone {
        let key = &*name.to_ascii_lowercase();
        state.custom.remove(key);
        state.entries.remove(key);
        state.levelled.retain(|k| &**k != key);
        state.given.retain(|k| &**k != key);
    }
    state.reserved.push(prefix.to_owned());
    for name in &gone {
        s.guc.clear(&name.to_ascii_lowercase());
    }
    gone
}

/// The variables that are not as they are at first, for a session that works for this one: `SerializeGUCState`. Those of
/// the whole server are the same there.
pub(crate) fn lend(s: &mut Session) -> Vec<Lent> {
    let state = s.slot::<State>();
    let is_lent = |name: &str, held: &Held| {
        let of = known(name).or_else(|| state.custom.get(name)).map(|v| v.context);
        held.source != Source::Default
            && of.is_some_and(|of| !matches!(of, Context::Internal | Context::Postmaster))
    };
    let lent = state.entries.iter().filter(|(name, entry)| is_lent(name, &entry.now));
    let mut all: Vec<Lent> = lent.map(|(name, entry)| Lent::new(name, &entry.now)).collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

/// Gives a session the variables of the one it works for: `RestoreGUCState`.
pub(crate) fn borrow(s: &mut Session, all: Vec<Lent>) -> SqlResult<()> {
    for lent in all {
        let v = find_or_make(s, &lent.name)?;
        let (key, held): (Rc<str>, Held) = (Rc::from(&*lent.name), lent.held());
        assign(s, &v, &key, held.clone())?;
        entry(s, &v, &key).reset = held;
    }
    Ok(())
}

/// The variables that `SHOW ALL` and the view have, in their order.
pub(super) fn shown_in_lists(s: &mut Session) -> Vec<Variable> {
    let custom = &s.slot::<State>().custom;
    let all = VARIABLES.iter().chain(&own::VARIABLES).chain(custom.values());
    let mut all: Vec<Variable> = all.filter(|v| !v.has(flag::NO_SHOW_ALL)).cloned().collect();
    all.sort_by_cached_key(|v| v.name.to_ascii_lowercase());
    all
}

/// The variables that change the plans and are not as they are at first, in the order they changed.
pub(super) fn of_plans(s: &mut Session) -> Vec<Variable> {
    let given = s.slot::<State>().given.clone();
    let all = given.iter().filter_map(|name| find(s, name)).filter(|v| v.has(flag::EXPLAIN));
    let all: Vec<Variable> = all.collect();
    all.into_iter().filter(|v| current(s, v).value != value::boot(v)).collect()
}

/// The variables with a value of the settings of the cluster.
pub(super) fn from_file(s: &mut Session) -> Vec<Variable> {
    let entries = &s.slot::<State>().entries;
    let from_file = entries.iter().filter(|(_, e)| e.reset.source == Source::File);
    let mut names: Vec<Rc<str>> = from_file.map(|(name, _)| name.clone()).collect();
    names.sort();
    names.iter().filter_map(|name| find(s, name)).collect()
}

/// A setting of the cluster is gone: the variable has its default, where nothing else was set over it.
pub(super) fn back_to_default(s: &mut Session, v: &Variable) -> SqlResult<()> {
    let entry = entry(s, v, &Rc::from(v.name.to_ascii_lowercase()));
    let levels = entry.levels.iter_mut().map(|l| &mut l.prior);
    for held in [&mut entry.now, &mut entry.reset].into_iter().chain(levels) {
        if held.source == Source::File {
            held.source = Source::Default;
        }
    }
    let (context, source, action) = (Context::Sighup, Source::Default, Action::Set);
    set(s, Change { name: &v.name, value: None, context, source, action }, true)?;
    Ok(())
}

/// The variable has a new value that waits until the node starts again.
pub(super) fn wait_for_restart(s: &mut Session, v: &Variable) {
    s.slot::<State>().waiting.push(Rc::from(&*v.name));
}

/// Whether it has one.
pub(super) fn waits_for_restart(s: &mut Session, v: &Variable) -> bool {
    s.slot::<State>().waiting.iter().any(|name| **name == v.name)
}

/// None has.
pub(super) fn clear_waiting(s: &mut Session) {
    s.slot::<State>().waiting.clear();
}
