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

/// Sets the path, one level inside. When what follows fails, the transaction that is undone puts back the one there was.
fn enter(s: &mut Session, path: &str) -> SqlResult<usize> {
    let layout = ElementLayout::builtin(pg_type::TEXTOID)
        .ok_or_else(|| SqlError::internal("the texts have no layout"))?;
    let setting = Datum::text(format!("search_path={path}"));
    let path = Array::vector(pg_type::TEXTOID, vec![Some(setting)]);
    let settings = *s.slot::<Settings>();
    (settings.enter)(s, &path.to_datum(layout)?)
}

/// Runs something with another path. What it sets of the variables stays.
pub(crate) fn with_path<T>(
    s: &mut Session,
    path: &str,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let level = enter(s, path)?;
    let result = run(s)?;
    let settings = *s.slot::<Settings>();
    (settings.leave)(s, level)?;
    Ok(result)
}

/// Runs something with a path that has nothing of other users. What it sets of the variables goes with it.
pub fn with_safe_path<T>(
    s: &mut Session,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let level = enter(s, SAFE_PATH)?;
    let result = run(s)?;
    let settings = *s.slot::<Settings>();
    (settings.undo)(s, level)?;
    Ok(result)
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
