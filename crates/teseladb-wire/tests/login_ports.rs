//! The logins other ports run with their own credentials (019 FR-015, FR-017, 025 FR-071): an API key, and a SCRAM
//! proof a port checked itself. Every failure is `Authentication failed.`, and a login fixes the connection's user.

mod common;

use common::{Mem, doc, field};
use teseladb_auth::scram::{Credentials, Mechanism};
use teseladb_auth::users::{RoleName, User, UserName};
use teseladb_bson::Value;
use teseladb_meta::security::{Expect, Principal, SecurityOp};
use teseladb_wire::commands::auth::{
    AuthState, api_key_login, scram_proven_login, scram_sha256_credentials,
};
use teseladb_wire::commands::{NodeSessions, Timeouts};

const ADMIN: &str = "admin";
const FAILED: &str = "Authentication failed.";

fn add_user(m: &mut Mem, name: &str) {
    let mut u = User::new(UserName::new(name, ADMIN));
    u.roles = vec![RoleName::new("read", "test")];
    let m256 = Mechanism::ScramSha256;
    u.scram_sha256 = Some(Credentials::derive(m256, b"pw", &vec![1; m256.salt_len()], 4096));
    let doc = Some(u.to_document().to_bytes().unwrap());
    let op = SecurityOp::named(Principal::User, ADMIN, name, Expect::Absent, doc);
    m.security.apply(&[op]).unwrap();
}

fn node() -> Mem {
    let mut m = Mem::new();
    m.shared = std::sync::Mutex::new(NodeSessions::new(Timeouts::default()));
    add_user(&mut m, "alice");
    m
}

fn name(user: &str) -> UserName {
    UserName::new(user, ADMIN)
}

#[test]
fn a_scram_proof_checked_by_a_port_logs_the_user_in() {
    let mut m = node();
    let credentials = scram_sha256_credentials(&mut m, &name("alice"));
    assert_eq!(credentials.map(|c| c.iterations), Some(4096));
    assert!(scram_sha256_credentials(&mut m, &name("ghost")).is_none());
    let mut state = AuthState::default();
    let e = scram_proven_login(&mut state, name("alice"), false, &mut m).unwrap_err();
    assert_eq!((e.code.code, e.errmsg.as_str()), (18, FAILED));
    assert!(state.user.is_none());
    let e = scram_proven_login(&mut state, name("ghost"), true, &mut m).unwrap_err();
    assert_eq!(e.errmsg, FAILED);
    scram_proven_login(&mut state, name("alice"), true, &mut m).unwrap();
    assert_eq!(state.user.as_ref().map(|u| u.name.clone()), Some(name("alice")));
}

#[test]
fn an_api_key_logs_its_user_in_with_the_key_s_roles() {
    let mut m = node();
    let made = m.run(ADMIN, doc(&[("createApiKey", "alice".into()), ("db", ADMIN.into())]));
    let Value::String(key) = field(&made, "key").clone() else { panic!("{made:?}") };
    let mut state = AuthState::default();
    for wrong in ["not a key", &format!("{key}x")] {
        let e = api_key_login(&mut state, wrong, &mut m).unwrap_err();
        assert_eq!((e.code.code, e.errmsg.as_str()), (18, FAILED), "{wrong}");
    }
    let found = api_key_login(&mut state, &key, &mut m).unwrap();
    assert_eq!(found.user, "alice");
    let user = state.user.as_ref().unwrap();
    assert_eq!(user.name, name("alice"));
    assert_eq!(user.roles, Some(vec![RoleName::new("read", "test")]));
    // A key whose user is gone logs nobody in.
    let r = m.run(ADMIN, doc(&[("dropUser", "alice".into())]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let e = api_key_login(&mut AuthState::default(), &key, &mut m).unwrap_err();
    assert_eq!(e.errmsg, FAILED);
}
