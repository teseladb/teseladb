//! Translated from `define_custom_variable` and `MarkGUCPrefixReserved` of utils/misc/guc.c and from `LOAD` of
//! utils/fmgr/dfmgr.c, from `load_libraries` of utils/init/miscinit.c and from `SplitDirectoriesString` of
//! utils/adt/varlena.c of the reference (see NOTICE): the variables an extension brings when its library is loaded.

use std::borrow::Cow;

use teseladb_rel_core::{
    Extension, Session, Setting, SettingKind, Severity, SqlError, SqlResult, states,
};

use teseladb_rel_ext::stat_statements;

use super::table::{Context, Kind, Variable};
use super::{check, state};
use crate::channel;
use crate::stat::statements;

/// Where a client that is not a superuser can load libraries from.
const PLUGINS: &str = "$libdir/plugins/";
/// The directory of the libraries.
const LIBRARIES: &str = "$libdir";

fn variable(setting: &'static Setting) -> SqlResult<Variable> {
    let context = Context::named(setting.context).ok_or_else(|| {
        SqlError::internal(format!("\"{}\" has an unknown context", setting.name))
    })?;
    Ok(Variable {
        name: Cow::Borrowed(setting.name),
        context,
        group: "Customized Options",
        short: setting.short,
        long: setting.long,
        flags: 0,
        unit: None,
        kind: match setting.kind {
            SettingKind::Bool(on) => Kind::Bool(on),
            SettingKind::Int { default, min, max } => Kind::Int(default, min, max),
            SettingKind::Real { default, min, max } => Kind::Real(default, min, max),
            SettingKind::Enum { default, values } => Kind::Named(default, values),
            SettingKind::Text(default) => Kind::Text(Some(default)),
        },
    })
}

/// Adds the variables of an extension, whose first name nobody else can use from now on.
pub(super) fn on_load(s: &mut Session, extension: &'static Extension) -> SqlResult<()> {
    // One with variables of the start of the node does nothing unless the node loads it.
    if extension.settings.iter().any(|v| v.context == "postmaster") && !s.slot::<Preloading>().0 {
        return Ok(());
    }
    if std::ptr::eq(extension, &raw const stat_statements::EXTENSION) {
        statements::install(s);
    }
    let mut prefixes: Vec<&str> = Vec::new();
    for setting in extension.settings {
        state::define(s, variable(setting)?)?;
        let prefix = setting.name.split('.').next().unwrap_or_default();
        if !prefixes.contains(&prefix) {
            prefixes.push(prefix);
        }
    }
    for prefix in prefixes {
        for name in state::reserve(s, prefix) {
            let message = format!("invalid configuration parameter name \"{name}\", removing it");
            let detail = format!("\"{prefix}\" is now a reserved prefix.");
            let warning = SqlError::message(Severity::Warning, states::INVALID_NAME, message);
            s.notice(warning.detail(detail));
        }
    }
    Ok(())
}

/// `LOAD`.
pub fn load(s: &mut Session, file: &str) -> SqlResult<()> {
    let user = s.user;
    let restricted = !check::is_superuser(s, user)?;
    open(s, file, restricted)
}

fn open(s: &mut Session, file: &str, restricted: bool) -> SqlResult<()> {
    if restricted {
        let inside = file.strip_prefix(PLUGINS).is_some_and(|name| !name.contains('/'));
        if !inside {
            let message = format!("access to library \"{file}\" is not allowed");
            return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
        }
    }
    // A name with a directory has no other macro at its start.
    if file.starts_with('$')
        && let Some((name, _)) = file.split_once('/')
        && name != LIBRARIES
    {
        let message = format!("invalid macro name in path: {file}");
        return Err(SqlError::new(states::INVALID_NAME, message));
    }
    if s.load_library(file)? {
        return Ok(());
    }
    let message = format!("could not access file \"{file}\": No such file or directory");
    Err(SqlError::new(states::UNDEFINED_FILE, message))
}

/// Whether the libraries of `shared_preload_libraries` are being loaded.
#[derive(Default)]
struct Preloading(bool);

/// Loads the libraries of the node, `shared_preload_libraries`, which every session has.
pub(super) fn preload_shared(s: &mut Session) -> SqlResult<()> {
    s.slot::<Preloading>().0 = true;
    let loaded = preload(s, "shared_preload_libraries", false);
    s.slot::<Preloading>().0 = false;
    loaded
}

/// Loads those that the session starts with.
pub(super) fn preload_own(s: &mut Session) -> SqlResult<()> {
    preload(s, "session_preload_libraries", false)?;
    preload(s, "local_preload_libraries", true)
}

fn preload(s: &mut Session, name: &str, restricted: bool) -> SqlResult<()> {
    let Some(given) = s.guc.get(name).map(str::to_owned) else { return Ok(()) };
    let Some(files) = split_directories(&given) else {
        let message = format!("invalid list syntax in parameter \"{name}\"");
        let port = channel::of(s)?.port().clone();
        port.log(&SqlError::new(states::SYNTAX_ERROR, message));
        return Ok(());
    };
    for file in files {
        let plugin = restricted && !file.contains('/');
        let file = if plugin { format!("{PLUGINS}{file}") } else { file };
        open(s, &file, restricted)?;
    }
    Ok(())
}

/// The names of a list, which keep their capital letters. `None` if it is not well written.
fn split_directories(text: &str) -> Option<Vec<String>> {
    const SPACE: [char; 6] = [' ', '\t', '\n', '\r', '\x0b', '\x0c'];
    let mut rest = text.trim_start_matches(SPACE);
    let mut names = Vec::new();
    if rest.is_empty() {
        return Some(names);
    }
    loop {
        if let Some(quoted) = rest.strip_prefix('"') {
            let mut name = String::new();
            rest = quoted;
            loop {
                let (part, after) = rest.split_once('"')?;
                name.push_str(part);
                match after.strip_prefix('"') {
                    Some(after) => {
                        name.push('"');
                        rest = after;
                    }
                    None => {
                        rest = after;
                        break;
                    }
                }
            }
            names.push(name);
        } else {
            let end = rest.find(',').unwrap_or(rest.len());
            let name = rest[..end].trim_end_matches(SPACE);
            if name.is_empty() {
                return None;
            }
            names.push(name.to_owned());
            rest = &rest[end..];
        }
        rest = rest.trim_start_matches(SPACE);
        if rest.is_empty() {
            return Some(names);
        }
        rest = rest.strip_prefix(',')?.trim_start_matches(SPACE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_of_libraries_keeps_its_capital_letters() {
        let split = |text| split_directories(text).map(|names| names.join("|"));
        assert_eq!(split("  ").as_deref(), Some(""));
        assert_eq!(
            split(" $libdir/One , \"a \"\"b, c\" ").as_deref(),
            Some("$libdir/One|a \"b, c")
        );
        for wrong in ["a,", ",a", "\"a", "\"a\"b"] {
            assert_eq!(split(wrong), None, "{wrong}");
        }
    }
}
