//! Translated from utils/misc/guc*.c and commands/variable.c of the reference (see NOTICE): the configuration variables of a
//! session. What the other crates read is in `Session::guc`, which this module fills in.

pub(crate) mod check;
mod effect;
mod functions;
mod generated;
mod lent;
mod library;
mod own;
mod settings;
mod show;
mod state;
mod statement;
mod system;
pub(crate) mod table;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_kept;
pub(crate) mod units;
mod value;
mod zone;

use teseladb_rel_core::{Libraries, Oid, Session, SqlResult};
use teseladb_rel_nodes::hooks::{Settings, WrittenNumbers};

pub(crate) use check::{clean_ascii, split};
pub(crate) use effect::severity;
pub use functions::FUNCTIONS;
pub use lent::Lent;
pub use library::load;
pub(crate) use settings::{of_another, of_database};
pub use show::{by_name, show, show_desc, show_of_plans};
pub use state::{Action, Change, begin_level, check_name, end_level, reset_all, set};
pub(crate) use state::{boot_values, borrow, lend};
pub use statement::{report_changes, set_from_client, set_statement, set_transaction_modes};
pub use system::{alter, reload};
pub use table::{Context, Source};

/// The role that connected, which `SET SESSION AUTHORIZATION` does not change.
#[derive(Default)]
struct Authenticated(Option<Oid>);

fn authenticated(s: &mut Session) -> Oid {
    let session_user = s.session_user;
    *s.slot::<Authenticated>().0.get_or_insert(session_user)
}

/// Sets a variable while the session starts.
pub(crate) fn set_at_start(
    s: &mut Session,
    name: &str,
    value: &str,
    context: Context,
    source: Source,
) -> SqlResult<()> {
    set(s, Change { name, value: Some(value), context, source, action: Action::Set }, true)?;
    Ok(())
}

/// The numbers in the values of the options of the relations.
pub const WRITTEN: WrittenNumbers = WrittenNumbers {
    int: |text| Ok(units::parse_int(text, None).ok()),
    real: |text| Ok(units::parse_real(text, None).ok()),
};

/// Gives the variables to the other crates, with the values they have when nobody says others.
pub(crate) fn install(s: &mut Session) {
    s.slot::<Libraries>().on_load = Some(library::on_load);
    *s.slot::<Settings>() = settings::SETTINGS;
}

/// The variables of the cluster, before the client says who it is.
pub fn start_cluster(s: &mut Session) -> SqlResult<()> {
    install(s);
    system::start(s)
}

/// How many seconds a client has to prove who it is, by the settings of the cluster (`authentication_timeout`).
#[must_use]
pub fn login_seconds(settings: &[(String, String)]) -> u64 {
    const USUAL: i32 = 60;
    const MOST: i32 = 600;
    let given =
        settings.iter().find(|(name, _)| name.eq_ignore_ascii_case("authentication_timeout"));
    let seconds = given.and_then(|(_, value)| units::parse_int(value, Some(table::Unit::S)).ok());
    seconds.unwrap_or(USUAL).clamp(1, MOST).unsigned_abs().into()
}

/// The variables of a session that starts, for a role that is already authenticated: those of the cluster, those the client
/// asked for, first the ones of `options`, and those kept for the role and the database. From here on they are the ones they
/// go back to. The client is told of the variables that concern it before the first statement.
///
/// It reads the catalogs, so the session has to be in a transaction.
pub fn start(s: &mut Session, role: &str, client: &[(String, String)]) -> SqlResult<()> {
    start_cluster(s)?;
    let connected = authenticated(s);
    let (context, source) = (Context::Internal, Source::Override);
    set_at_start(s, "session_authorization", role, context, source)?;
    let is_superuser = check::is_superuser(s, connected)?;
    let context = if is_superuser { Context::SuBackend } else { Context::Backend };
    for (name, value) in client {
        set_at_start(s, name, value, context, Source::Client)?;
    }
    settings::apply(s)?;
    library::preload_own(s)?;
    state::report_all(s);
    Ok(())
}
