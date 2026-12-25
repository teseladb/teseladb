//! What a command of the maintenance of a table runs for its owner: `RestrictSearchPath` of utils/misc/guc.c of the reference
//! (see NOTICE) with the change of user that goes with it.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::security::{SecurityContext, as_user};
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::hooks::Settings;

/// The path no function can be hidden in: `GUC_SAFE_SEARCH_PATH`.
const SAFE_PATH: &str = "pg_catalog, pg_temp";

/// Runs something with another path. When it fails, the transaction that is undone puts back the path there was.
pub(crate) fn with_path<T>(
    s: &mut Session,
    path: &str,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let layout = ElementLayout::builtin(pg_type::TEXTOID)
        .ok_or_else(|| SqlError::internal("the texts have no layout"))?;
    let setting = Datum::text(format!("search_path={path}"));
    let path = Array::vector(pg_type::TEXTOID, vec![Some(setting)]);
    let settings = *s.slot::<Settings>();
    let level = (settings.enter)(s, &path.to_datum(layout)?)?;
    let result = run(s)?;
    (settings.leave)(s, level)?;
    Ok(result)
}

/// Runs something with a path that has nothing of other users.
pub(crate) fn with_safe_path<T>(
    s: &mut Session,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    with_path(s, SAFE_PATH, run)
}

/// Runs something as the owner of a table, with a path that has nothing of other users: the expressions of its indexes are
/// of others. What it changes of the variables goes with it; when it fails, the transaction that is undone does that.
pub fn as_owner<T>(
    s: &mut Session,
    owner: Oid,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let limits = SecurityContext { restricted: true, ..SecurityContext::default() };
    as_user(s, owner, limits, |s| with_safe_path(s, run))
}
