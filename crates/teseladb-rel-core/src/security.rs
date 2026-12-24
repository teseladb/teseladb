//! The user something runs as, and what it cannot do meanwhile: `SetUserIdAndSecContext` of the reference.

use crate::datum::Oid;
use crate::error::SqlResult;
use crate::session::Session;

/// What cannot be done while something runs as another user. In a slot of the session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SecurityContext {
    /// `SECURITY_LOCAL_USERID_CHANGE`: the user cannot be changed.
    pub local_user: bool,
    /// `SECURITY_RESTRICTED_OPERATION`: nothing that outlives what runs can be done, such as a temporary table.
    pub restricted: bool,
    /// `SECURITY_NOFORCE_RLS`: the policies of a table do not apply to its owner, even forced.
    pub no_force_rls: bool,
}

/// Runs something as a user, with these limits added to the ones there are.
pub fn as_user<T>(
    s: &mut Session,
    user: Oid,
    add: SecurityContext,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let place = s.slot::<SecurityContext>();
    let now = SecurityContext {
        local_user: place.local_user || add.local_user,
        restricted: place.restricted || add.restricted,
        no_force_rls: place.no_force_rls || add.no_force_rls,
    };
    let before = std::mem::replace(place, now);
    let user = std::mem::replace(&mut s.user, user);
    let result = run(s);
    s.user = user;
    *s.slot::<SecurityContext>() = before;
    result
}
