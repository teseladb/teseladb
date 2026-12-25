//! What the sessions of the relational layer leave in the audit of the node (013 FR-016, 036 FR-011): who came in or could
//! not, the statements with their values taken out, and who left.

use core::net::SocketAddr;
use std::cell::{Cell, RefCell};

use teseladb_auth::audit::{AuditType, Client, Endpoint};
use teseladb_auth::audit_param::{self as param, Transport};
use teseladb_auth::users::UserName;
use teseladb_bson::Document;
use teseladb_rel_core::SqlState;

use crate::audit_log::{AuditLog, Pending};
use crate::clock::wall_ms;

/// The result of a client that could not prove who it is: `AuthenticationFailed`.
const AUTHENTICATION_FAILED: i32 = 18;
/// The database of the users of the cluster, whose names are those of its roles.
pub(crate) const ADMIN: &str = "admin";

/// What a connection leaves in the audit.
pub(super) struct Trail {
    log: AuditLog,
    client: RefCell<Client>,
    user: UserName,
    database: String,
    /// When its client proved who it is.
    since: Cell<Option<u64>>,
}

fn endpoint(address: Option<SocketAddr>) -> Endpoint {
    address.map_or(Endpoint::SystemUser, |a| Endpoint::Address {
        ip: a.ip().to_canonical().to_string(),
        port: a.port(),
    })
}

/// The random bits of an identifier, with those that say which kind it is.
fn identifier(mut bytes: [u8; 16]) -> [u8; 16] {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    bytes
}

/// Who sends a request of the HTTP port, before anybody knows its role.
pub(crate) fn client_of(remote: Option<SocketAddr>, bytes: [u8; 16]) -> Client {
    Client {
        uuid: identifier(bytes),
        local: Endpoint::SystemUser,
        remote: endpoint(remote),
        users: Vec::new(),
        roles: Vec::new(),
    }
}

impl Trail {
    /// That of a connection that asks for a role and a database; `None` in a node without an audit.
    pub(super) fn new(
        log: Option<&AuditLog>,
        (user, database): (&str, &str),
        (local, remote): (Option<SocketAddr>, Option<SocketAddr>),
        bytes: [u8; 16],
    ) -> Option<Trail> {
        log.map(|log| Trail {
            log: log.clone(),
            client: RefCell::new(Client { local: endpoint(local), ..client_of(remote, bytes) }),
            user: UserName { db: ADMIN.to_owned(), user: user.to_owned() },
            database: database.to_owned(),
            since: Cell::new(None),
        })
    }

    fn leave(&self, kind: AuditType, param: Document, result: i32) {
        self.log.record(&self.client.borrow(), wall_ms(), &vec![(kind, param)], result);
    }

    /// The client proved who it is, or could not.
    pub(super) fn authenticated(&self, mechanism: &str, went_well: bool) {
        if went_well {
            self.client.borrow_mut().users = vec![self.user.clone()];
            self.since.set(Some(wall_ms()));
        }
        let result = if went_well { 0 } else { AUTHENTICATION_FAILED };
        self.leave(AuditType::Authenticate, param::authenticate(&self.user, mechanism), result);
    }

    /// The client is known by what brought it, and what it asks for is in the audit of the HTTP port.
    pub(super) fn known(self) -> Trail {
        self.client.borrow_mut().users = vec![self.user.clone()];
        self
    }

    /// Texts went to a provider of models (026 FR-078).
    pub(super) fn used(&self, events: &Pending) {
        self.log.record(&self.client.borrow(), wall_ms(), events, 0);
    }

    /// A statement ended.
    pub(super) fn statement(&self, text: &str, failed: Option<SqlState>) {
        let redacted = teseladb_rel_parse::lexer::without_values(text);
        let code = failed.as_ref().map(SqlState::as_str);
        let param = param::sql_statement(Transport::Sql, &self.database, &redacted, code);
        self.leave(AuditType::SqlStatement, param, i32::from(failed.is_some()));
    }

    /// The connection ends.
    pub(super) fn left(&self) {
        let Some(since) = self.since.take() else { return };
        self.client.borrow_mut().users.clear();
        let since = i64::try_from(since).unwrap_or(i64::MAX);
        let users = [self.user.clone()];
        self.leave(AuditType::Logout, param::logout(param::DISCONNECTED, &users, &[], since), 0);
    }
}
