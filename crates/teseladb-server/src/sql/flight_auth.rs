//! Who a call of the port of Flight SQL is (025 FR-076, FR-079): the status of a refused credential, which refusals
//! count as failed attempts, the connection counted once per tenant, and who may cancel a `DoGet`.

use std::cell::RefCell;
use std::collections::BTreeSet;

use teseladb_http::grpc::{Code, Status};
use teseladb_http::http1::Request;

use crate::backend::NodeHandle;
use crate::rest_executor::{Credential, NodeExecutor};

/// The status of a refused credential of the HTTP port.
pub(super) fn refused(status: u16) -> Status {
    match status {
        401 => Status::new(Code::Unauthenticated, "the call carries no credential the node takes"),
        403 => Status::new(Code::PermissionDenied, "the credential may not use this port"),
        _ => Status::new(Code::Unavailable, "the node cannot sign the call in now"),
    }
}

/// Who signed a call in: its tenant and user, `None` on a node without credentials.
pub(super) type Signer = Option<(u32, teseladb_auth::users::UserName)>;

/// A `DoGet` streaming: its ticket and who signed it in.
pub(super) type Fetching = (Vec<u8>, Signer);

/// Whether a `CancelFlightInfo` of `caller` naming `tickets` stops the `DoGet` `streaming`. Only the connection's own
/// `DoGet` calls are looked at (the tickets are kept per connection), and among them only those signed in by the same
/// user of the same tenant: a ticket carries its statement's text, which anyone could guess, and the calls of one
/// connection may carry the credentials of different users, so the ticket alone does not let one stop another's
/// statement.
pub(super) fn may_cancel(fetching: &Fetching, tickets: &[Vec<u8>], caller: &Signer) -> bool {
    let (ticket, owner) = fetching;
    tickets.contains(ticket) && owner == caller
}

/// Whether a call signed in to `tenant` must count the connection among that tenant's: the default tenant counts
/// nothing, and a tenant the connection already counts for is not counted twice.
fn needs_count(counted: &BTreeSet<u32>, tenant: u32) -> bool {
    tenant != 0 && !counted.contains(&tenant)
}

/// Whether the call presents a credential: an `authorization` field or a client certificate.
pub(super) fn presents_credential(request: &Request, who: &Credential) -> bool {
    teseladb_rest::api::header(request, "authorization").is_some() || who.x509_user.is_some()
}

/// Whether a refused sign-in counts as a failed attempt of its address: a credential that was presented and did
/// not verify (`401`). A call with no credential at all guesses nothing and is not counted.
pub(super) fn counts_as_failed(status: u16, presented: bool) -> bool {
    status == 401 && presented
}

/// Counts the connection among the connections of the tenant of each call's own credential, once per tenant
/// (FR-079): a connection whose calls carry credentials of several tenants counts in each of them, so a second
/// tenant's credential cannot ride a connection the first one paid for.
pub(super) fn count_connection(
    counted: &RefCell<BTreeSet<u32>>,
    handle: &NodeHandle,
    exec: &mut NodeExecutor,
) -> Result<(), Status> {
    let Some((tenant, name)) = exec.signed_in() else { return Ok(()) };
    if !needs_count(&counted.borrow(), tenant) {
        return Ok(());
    }
    let limits = exec.tenant_state(tenant).map(|s| s.limits).unwrap_or_default();
    if crate::tenant_limits::is_service_user(&limits, &name) {
        return Ok(());
    }
    if !handle.routes.limiter().connect(tenant, limits.max_connections, crate::clock::wall_ms()) {
        return Err(Status::new(Code::ResourceExhausted, "too many connections for the tenant"));
    }
    counted.borrow_mut().insert(tenant);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_tenant_whose_credential_a_call_carries_counts_the_connection_once() {
        let mut counted = BTreeSet::new();
        assert!(needs_count(&counted, 7), "the first call of tenant 7 counts");
        counted.insert(7);
        assert!(!needs_count(&counted, 7), "its next calls do not count again");
        assert!(
            needs_count(&counted, 9),
            "a call of another tenant on the same connection counts in it"
        );
        assert!(!needs_count(&counted, 0), "the default tenant counts nothing");
    }

    #[test]
    fn only_a_presented_credential_that_does_not_verify_counts_as_a_failed_attempt() {
        assert!(counts_as_failed(401, true));
        assert!(!counts_as_failed(401, false), "no credential guesses nothing");
        assert!(
            !counts_as_failed(503, true),
            "the node could not sign it in: no guess was refused"
        );
        let mut r = Request::new("POST", "/arrow.flight.protocol.FlightService/DoGet");
        let nobody = Credential::default();
        assert!(!presents_credential(&r, &nobody));
        r.headers.push(("Authorization".to_owned(), "Bearer tdb_x".to_owned()));
        assert!(presents_credential(&r, &nobody));
        let certified =
            Credential { x509_user: Some("CN=ana".to_owned()), ..Credential::default() };
        assert!(presents_credential(&Request::new("POST", "/"), &certified));
    }

    /// A ticket carries its statement's text, which anyone could guess: `CancelFlightInfo` stops a `DoGet` of its
    /// connection only when the same user of the same tenant signed both in, never another user's or another
    /// tenant's of the same name, and never a `DoGet` of another ticket.
    #[test]
    fn cancel_flight_info_stops_only_the_callers_own_do_get() {
        use teseladb_auth::users::UserName;
        let user = |tenant: u32, name: &str| Some((tenant, UserName::new(name, "admin")));
        let ticket = b"SELECT * FROM orders".to_vec();
        let running = (ticket.clone(), user(7, "ana"));
        let named = [ticket.clone()];
        assert!(may_cancel(&running, &named, &user(7, "ana")), "the same user stops it");
        assert!(!may_cancel(&running, &named, &user(7, "eva")), "another user does not");
        assert!(
            !may_cancel(&running, &named, &user(9, "ana")),
            "nor the same name in another tenant"
        );
        assert!(!may_cancel(&running, &named, &None), "nor a call with no credential");
        assert!(
            !may_cancel(&running, &[b"SELECT 1".to_vec()], &user(7, "ana")),
            "nor another ticket"
        );
        let open_node = (ticket, None);
        assert!(
            may_cancel(&open_node, &named, &None),
            "a node without credentials: the connection's own"
        );
    }
}
