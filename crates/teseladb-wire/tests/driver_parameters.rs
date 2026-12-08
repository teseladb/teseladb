//! The parameters the drivers' test runners read with `getParameter` before they run a test (006 FR-017):
//! `authenticationMechanisms` (the runners of four drivers read it for the OIDC requirements of a test),
//! `requireApiVersion` and `acceptApiVersion2` (the versioned API requirements). Without them `getParameter`
//! answered «no option found to get» and the runners stopped.

mod common;

use common::{Mem, doc, field};
use teseladb_auth::sasl::SaslMechanism;
use teseladb_bson::Value;

fn get(m: &mut Mem, name: &str) -> Value {
    let r = m.run("admin", doc(&[("getParameter", Value::Int32(1)), (name, Value::Int32(1))]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{name}: {r:?}");
    field(&r, name).clone()
}

fn names(list: &[&str]) -> Value {
    Value::Array(list.iter().map(|n| Value::from(*n)).collect())
}

#[test]
fn authentication_mechanisms_lists_the_default_ones() {
    let mut m = Mem::new();
    let default: Vec<&str> = {
        let mut v: Vec<&str> = SaslMechanism::ALL
            .into_iter()
            .filter(|s| s.enabled())
            .map(SaslMechanism::name)
            .collect();
        v.sort_unstable();
        v
    };
    assert_eq!(default.len(), 3, "SCRAM-SHA-1, SCRAM-SHA-256 and X.509");
    assert_eq!(get(&mut m, "authenticationMechanisms"), names(&default));
}

#[test]
fn authentication_mechanisms_lists_the_configured_ones_in_their_order() {
    let mut m = Mem::new();
    m.shared.lock().unwrap().mechanisms = vec![SaslMechanism::ScramSha256, SaslMechanism::Plain];
    assert_eq!(
        get(&mut m, "authenticationMechanisms"),
        names(&[SaslMechanism::ScramSha256.name(), SaslMechanism::Plain.name()])
    );
}

#[test]
fn api_version_parameters_are_off() {
    let mut m = Mem::new();
    assert_eq!(get(&mut m, "requireApiVersion"), Value::Boolean(false));
    assert_eq!(get(&mut m, "acceptApiVersion2"), Value::Boolean(false));
}

#[test]
fn api_version_parameters_do_not_change_at_runtime() {
    let mut m = Mem::new();
    for name in ["requireApiVersion", "acceptApiVersion2", "authenticationMechanisms"] {
        let r =
            m.run("admin", doc(&[("setParameter", Value::Int32(1)), (name, Value::Boolean(true))]));
        assert_eq!(field(&r, "code"), &Value::Int32(20), "{name}: {r:?}");
    }
}
