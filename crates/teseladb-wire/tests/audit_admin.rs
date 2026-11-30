//! 025 lane R47: what the node's administration port runs (a restore, a `setClusterParameter`
//! through `/admin/config`) goes to the audit log with the port's caller, the user of its client
//! certificate, or as the node itself for a node of the cluster or a node without TLS.

use std::sync::{Arc, Mutex, RwLock};

use teseladb_auth::audit::{AuditType, Auditor, Config, Options};
use teseladb_auth::users::{EXTERNAL_DB, UserName};
use teseladb_bson::Document;
use teseladb_wire::commands::audit::{Audit, Sink, admin_client, record_for};
use teseladb_wire::commands::{NodeSessions, Timeouts};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Sink for Capture {
    fn write(&mut self, bytes: &[u8]) {
        self.0.lock().unwrap().extend_from_slice(bytes);
    }
}

fn audited() -> (Mutex<NodeSessions>, Capture) {
    let mut sessions = NodeSessions::new(Timeouts::default());
    let o = Options { destination: Some("console"), ..Options::default() };
    let capture = Capture::default();
    let auditor = Auditor::new(Config::from_options(&o).unwrap().unwrap());
    sessions.audit = Some(Audit::new(Arc::new(RwLock::new(auditor)), Box::new(capture.clone())));
    (Mutex::new(sessions), capture)
}

#[test]
fn the_admin_ports_events_name_the_certificates_user() {
    let (shared, capture) = audited();
    let user = UserName::new("CN=operator,O=TeselaDB", EXTERNAL_DB);
    let param = Document::new()
        .with("originalClusterServerParameter", Document::new().with("seconds", 60_i64))
        .with("updatedClusterServerParameter", Document::new().with("seconds", 600_i64));
    let events = vec![(AuditType::SetClusterParameter, param)];
    record_for(&shared, &admin_client(Some(&user)), 1_700_000_000_000, events, 0);
    let text = String::from_utf8(std::mem::take(&mut *capture.0.lock().unwrap())).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains("setClusterParameter"), "{text}");
    assert!(text.contains("CN=operator,O=TeselaDB"), "{text}");
    assert!(text.contains("\"seconds\""), "{text}");

    // A node of the cluster or a node without TLS: the node itself, no user.
    let client = admin_client(None);
    assert!(client.users.is_empty());
    assert_eq!(admin_client(Some(&user)).users, vec![user]);
    // Nothing to write writes nothing.
    record_for(&shared, &client, 1, Vec::new(), 0);
    assert!(capture.0.lock().unwrap().is_empty());
}
