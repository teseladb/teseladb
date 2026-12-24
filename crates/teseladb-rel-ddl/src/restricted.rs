//! What a command of the maintenance of a table runs for its owner: `RestrictSearchPath` of utils/misc/guc.c of the reference
//! (see NOTICE) with the change of user that always goes with it.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::TEXTOID;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::security::{SecurityContext, as_user};
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::hooks::Settings;

/// The path no function can be hidden in: `GUC_SAFE_SEARCH_PATH`.
const SAFE_PATH: &str = "search_path=pg_catalog, pg_temp";

/// Runs something as the owner of a table, with a path that has nothing of other users: the expressions of its indexes are
/// of others. What it changes of the variables goes with it; when it fails, the transaction that is undone does that.
pub fn as_owner<T>(
    s: &mut Session,
    owner: Oid,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let limits = SecurityContext { restricted: true, ..SecurityContext::default() };
    as_user(s, owner, limits, |s| {
        let layout = ElementLayout::builtin(TEXTOID)
            .ok_or_else(|| SqlError::internal("the texts have no layout"))?;
        let path = Array::vector(TEXTOID, vec![Some(Datum::text(SAFE_PATH))]);
        let settings = *s.slot::<Settings>();
        let level = (settings.enter)(s, &path.to_datum(layout)?)?;
        let done = run(s)?;
        (settings.leave)(s, level)?;
        Ok(done)
    })
}
