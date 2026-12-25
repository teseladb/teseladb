//! Translated from `AlterSystemSetConfigFile` of utils/misc/guc.c and from utils/misc/guc-file.l of the reference (see
//! NOTICE): the settings of the cluster, which every node has. They take the place of the configuration file.

use teseladb_rel_core::{Datum, Oid, Session, Severity, SqlError, SqlResult, functions, states};
use teseladb_rel_nodes::{AlterSystemStmt, VariableSetKind};

use super::settings::set_or_tell;
use super::state::{self, Action, Change};
use super::table::{Context, Source, flag};
use super::{check, library, settings, value};
use crate::channel::{self, Moment, Port};

fn may_alter(s: &mut Session, name: Option<&str>) -> SqlResult<()> {
    let user = s.user;
    if check::is_superuser(s, user)? {
        return Ok(());
    }
    let code = states::INSUFFICIENT_PRIVILEGE;
    let Some(name) = name else {
        let message = "permission denied to perform ALTER SYSTEM RESET ALL";
        return Err(SqlError::new(code, message));
    };
    let args = [Some(user.into()), Some(Datum::text(name)), Some(Datum::text("ALTER SYSTEM"))];
    let function = functions::F_HAS_PARAMETER_PRIVILEGE_OID_TEXT_TEXT;
    if s.call(function, Oid::INVALID, &args)?.map(|v| v.as_bool()).transpose()? == Some(true) {
        return Ok(());
    }
    Err(SqlError::new(code, format!("permission denied to set parameter \"{name}\"")))
}

fn check_setting(s: &mut Session, name: &str, given: Option<&str>) -> SqlResult<()> {
    match state::find(s, name).filter(|v| !v.has(flag::CUSTOM)) {
        Some(v) => {
            if v.context == Context::Internal
                || v.has(flag::DISALLOW_IN_FILE | flag::DISALLOW_IN_AUTO_FILE)
            {
                let message = format!("parameter \"{name}\" cannot be changed");
                return Err(SqlError::new(states::CANT_CHANGE_RUNTIME_PARAM, message));
            }
            if let Some(given) = given {
                let parsed = value::parse(&v, given)?;
                check::check(s, &v, parsed, Source::File)?;
            }
        }
        None if given.is_some() || !state::is_custom_name(name) => {
            state::check_custom_name(s, name)?;
        }
        None => {}
    }
    if given.is_some_and(|text| text.contains('\n')) {
        let message = "parameter value for ALTER SYSTEM must not contain a newline";
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    }
    Ok(())
}

/// `ALTER SYSTEM`.
pub fn alter(s: &mut Session, command: &AlterSystemStmt) -> SqlResult<()> {
    if !s.guc.on("allow_alter_system", true) {
        let message = "ALTER SYSTEM is not allowed in this environment";
        return Err(SqlError::unsupported(message));
    }
    let Some(command) = &command.setstmt else {
        return Err(SqlError::internal("ALTER SYSTEM came without its setting"));
    };
    let given = settings::value(s, command)?;
    let all = command.kind == VariableSetKind::VarResetAll;
    let name = command.name.as_deref().filter(|_| !all);
    may_alter(s, name)?;
    if let Some(name) = name {
        check_setting(s, name, given.as_deref())?;
    }
    channel::of(s)?.port().alter_system(name, given.as_deref())
}

/// The locale of every cluster.
const LOCALE: &str = "C.UTF-8";

/// What is written when a cluster is created, as `setup_config` of the reference does with its locale. The time zone
/// goes with them.
const CREATED: [(&str, &str); 6] = [
    ("datestyle", "iso, mdy"),
    ("lc_messages", LOCALE),
    ("lc_monetary", LOCALE),
    ("lc_numeric", LOCALE),
    ("lc_time", LOCALE),
    ("default_text_search_config", "pg_catalog.english"),
];
/// The variables that start with the time zone of the cluster.
const OF_ZONE: [&str; 2] = ["log_timezone", "timezone"];
/// The most that `max_connections` can say.
const MOST_SESSIONS: usize = 262_143;

/// The settings of the cluster at some moment. What was written later goes before what it was created with.
fn settings_at(port: &dyn Port, at: Moment) -> Vec<(String, String)> {
    let written = port.settings(at);
    let is_written = |of: &str| written.iter().any(|(name, _)| name.eq_ignore_ascii_case(of));
    let zone = port.zone();
    let of_zone = OF_ZONE.into_iter().filter_map(|name| Some((name, zone.as_deref()?)));
    let created = CREATED.into_iter().chain(of_zone).filter(|(name, _)| !is_written(name));
    let created = created.map(|(name, value)| (name.to_owned(), value.to_owned()));
    created.collect::<Vec<_>>().into_iter().chain(written).collect()
}

/// The version of the settings of the cluster the session has.
#[derive(Default)]
struct Version(u64);

/// The end of `InitializeGUCOptionsFromEnvironment`: a statement can use the stack there is, up to 2 MB.
fn stack_from_platform(s: &mut Session) -> SqlResult<()> {
    const LEAST: usize = 100;
    const USUAL: usize = 2048;
    let Some(most) = s.deepest_stack().filter(|most| *most > LEAST) else { return Ok(()) };
    let source = if most < USUAL { Source::EnvVar } else { Source::DynamicDefault };
    let value = most.min(USUAL).to_string();
    super::set_at_start(s, "max_stack_depth", &value, Context::Postmaster, source)
}

/// Sets the variables of the cluster in a session that starts.
pub(super) fn start(s: &mut Session) -> SqlResult<()> {
    let port = channel::of(s)?.port().clone();
    s.slot::<Version>().0 = port.settings_version();
    stack_from_platform(s)?;
    for (name, value) in settings_at(&*port, Moment::Started) {
        set_silently(s, &name, &value, Context::Postmaster);
    }
    if let Some(most) = port.most_sessions() {
        // Each node has its own, whatever the settings of the cluster say.
        let most = most.clamp(1, MOST_SESSIONS).to_string();
        super::set_at_start(s, "max_connections", &most, Context::Postmaster, Source::Argv)?;
    }
    // Before what was read again, so that their variables know which ones wait for the node to start again.
    library::preload_shared(s)?;
    use_settings(s, &settings_at(&*port, Moment::Reloaded))
}

/// Sets them again if they were read again since the last time. The ones that need the node to start again wait for it.
pub fn reload(s: &mut Session) -> SqlResult<()> {
    let port = channel::of(s)?.port().clone();
    let version = port.settings_version();
    if s.slot::<Version>().0 == version {
        return Ok(());
    }
    s.slot::<Version>().0 = version;
    use_settings(s, &settings_at(&*port, Moment::Reloaded))
}

/// The settings as `ALTER SYSTEM` left them, in use or not.
pub(super) fn written(s: &mut Session) -> SqlResult<Vec<(String, String)>> {
    Ok(channel::of(s)?.port().settings(Moment::Written))
}

/// Why a setting cannot be used, if it cannot.
pub(super) fn why_not(s: &mut Session, name: &str, given: &str) -> Option<&'static str> {
    const REFUSED: &str = "setting could not be applied";
    let Some(v) = state::find(s, name) else {
        let is_good = state::check_custom_name(s, name).is_ok();
        return (!is_good).then_some("unrecognized configuration parameter");
    };
    let Ok(parsed) = value::parse(&v, given) else { return Some(REFUSED) };
    if v.context == Context::Postmaster && state::current(s, &v).value.as_ref() != Some(&parsed) {
        return Some(REFUSED);
    }
    check::check(s, &v, parsed, Source::File).is_err().then_some(REFUSED)
}

fn set_silently(s: &mut Session, name: &str, value: &str, context: Context) {
    let (source, action) = (Source::File, Action::Set);
    let change = Change { name, value: Some(value), context, source, action };
    set_or_tell(s, change, Severity::Debug(3));
}

fn use_settings(s: &mut Session, settings: &[(String, String)]) -> SqlResult<()> {
    state::clear_waiting(s);
    for v in state::from_file(s) {
        if settings.iter().any(|(name, _)| name.eq_ignore_ascii_case(&v.name)) {
            continue;
        }
        if v.context == Context::Postmaster {
            state::wait_for_restart(s, &v);
        } else {
            state::back_to_default(s, &v)?;
        }
    }
    for (name, value) in settings {
        match state::find(s, name).filter(|v| v.context == Context::Postmaster) {
            Some(v) => {
                if value::parse(&v, value).ok() != state::current(s, &v).value {
                    state::wait_for_restart(s, &v);
                }
            }
            None => set_silently(s, name, value, Context::Sighup),
        }
    }
    Ok(())
}
