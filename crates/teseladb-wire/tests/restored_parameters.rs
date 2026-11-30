//! 025 lane R47: a restore sets the cluster parameters a backup carries only after checking each
//! one as the command that sets it checks it. What the commands stored goes through unchanged; a
//! value from a changed backup file (not BSON, an unknown name, a value the command refuses,
//! query settings that would make every `find` fail) is refused before anything changes.

#[allow(dead_code, reason = "the shared helpers this test does not call")]
mod common;

use common::Mem;
use teseladb_bson::{Document, Value, extjson};
use teseladb_meta::command::RESTORED_PARAMETERS;
use teseladb_wire::commands::parameters::restored_value;

fn cmd(text: &str) -> Document {
    extjson::parse(text).expect("a command")
}

fn ran_ok(r: &Document) {
    assert!(matches!(r.get("ok"), Some(Value::Double(x)) if *x == 1.0), "{r:?}");
}

fn bytes(text: &str) -> Vec<u8> {
    cmd(text).to_bytes().unwrap()
}

/// A stored value of a parameter of `setClusterParameter`: its time and its fields.
fn stored(fields: &str) -> Vec<u8> {
    let time = Value::Timestamp { time: 1_700_000_000, increment: 1 };
    let mut d = Document::new().with("clusterParameterTime", time);
    for (k, v) in cmd(fields).iter() {
        d.push(k, v.clone());
    }
    d.to_bytes().unwrap()
}

#[test]
fn what_the_commands_stored_is_restored_as_it_is() {
    let mut m = Mem::new();
    m.run("qsh", cmd(r#"{"insert":"c","documents":[{"_id":1,"a":1}]}"#));
    let sets = [
        r#"{"setClusterParameter":{"teselaHistoryRetention":{"seconds":600}}}"#,
        r#"{"setClusterParameter":{"teselaLoadSplitOpsPerSecond":{"opsPerSecond":40}}}"#,
        r#"{"setClusterParameter":{"teselaArchiveBackupRetention":{"seconds":86400}}}"#,
        r#"{"setClusterParameter":{"defaultMaxTimeMS":{"readOperations":250}}}"#,
        r#"{"setClusterParameter":{"changeStreamOptions":{"preAndPostImages":{"expireAfterSeconds":60}}}}"#,
        r#"{"setClusterParameter":{"httpOptions":{"cors":{"allowedOrigins":["https://a.example"]}}}}"#,
        r#"{"setClusterParameter":{"mcpOptions":{"readOnly":false,"maxDocuments":5}}}"#,
        r#"{"setDefaultRWConcern":1,"defaultReadConcern":{"level":"majority"},"defaultWriteConcern":{"w":"majority","wtimeout":10}}"#,
        r#"{"setQuerySettings":{"find":"c","filter":{"a":1},"$db":"qsh"},"settings":{"reject":true,"maxTimeMS":5}}"#,
    ];
    for s in sets {
        ran_ok(&m.run("admin", cmd(s)));
    }
    let mut seen = 0;
    for (name, value) in &m.params {
        if !RESTORED_PARAMETERS.contains(&name.as_str()) {
            continue;
        }
        seen += 1;
        assert_eq!(restored_value(name, value).as_ref(), Ok(value), "{name}");
    }
    assert_eq!(seen, 9, "{:?}", m.params.keys().collect::<Vec<_>>());
    // The audit configuration as setClusterParameter stores it (the test node has no audit log).
    let audit = stored(r#"{"filter":{"atype":"authenticate"},"auditAuthorizationSuccess":false}"#);
    assert_eq!(restored_value("auditConfig", &audit), Ok(audit));
}

#[test]
fn a_parameter_a_backup_does_not_carry_is_refused() {
    let value = stored(r#"{"seconds":600}"#);
    for name in [
        "featureCompatibilityVersion",
        "topologyPresentation",
        "topologyHold.n2:27017",
        "fsyncLock",
        "userWriteBlockMode",
        "someFutureParameter",
    ] {
        let e = restored_value(name, &value).unwrap_err();
        assert!(e.contains("does not carry"), "{name}: {e}");
    }
}

#[test]
fn a_value_the_command_would_refuse_is_refused() {
    let refused: [(&str, Vec<u8>); 16] = [
        ("teselaHistoryRetention", b"not bson".to_vec()),
        ("teselaHistoryRetention", bytes(r#"{"seconds":600}"#)),
        ("teselaHistoryRetention", stored(r#"{"seconds":0}"#)),
        ("teselaHistoryRetention", stored(r#"{"seconds":600,"extra":1}"#)),
        ("teselaHistoryRetention", stored(r#"{"_id":"x","seconds":600}"#)),
        ("defaultMaxTimeMS", stored(r#"{"readOperations":-1}"#)),
        ("changeStreamOptions", stored(r#"{"preAndPostImages":{"expireAfterSeconds":"on"}}"#)),
        ("httpOptions", stored(r#"{"cors":{"allowedOrigins":["*"]}}"#)),
        ("mcpOptions", stored(r#"{"resourceUri":"ftp://x#y"}"#)),
        (
            "auditConfig",
            stored(r#"{"filter":{"$noSuchOperator":1},"auditAuthorizationSuccess":false}"#),
        ),
        ("auditConfig", stored(r#"{"filter":{}}"#)),
        (
            "querySettings",
            bytes(r#"{"entries":[{"queryShapeHash":"ab","settings":{"reject":true}}]}"#),
        ),
        ("querySettings", bytes(r#"{"entries":[{"settings":{"reject":true}}]}"#)),
        ("querySettings", bytes(r#"{"entries":[1],"other":[]}"#)),
        ("ReadWriteConcernDefaults", bytes(r#"{"defaultWriteConcern":{"w":0}}"#)),
        ("ReadWriteConcernDefaults", bytes(r#"{"defaultReadConcern":{"level":"snapshot"}}"#)),
    ];
    for (name, value) in refused {
        let e = restored_value(name, &value).unwrap_err();
        assert!(e.contains(name), "{name}: {e}");
    }
    // Settings at their defaults, a negative time limit, a lower-case hash and a stray field.
    let hash = "90C79CCC0A5DBEF8ED895DECFDF91690CA4B2B0B1367EF1395D5155745FF33E9";
    for settings in [r#"{"reject":false}"#, r#"{"maxTimeMS":-3}"#] {
        let v = bytes(&format!(
            r#"{{"entries":[{{"queryShapeHash":"{hash}","settings":{settings}}}]}}"#
        ));
        assert!(restored_value("querySettings", &v).is_err(), "{settings}");
    }
    let lower = hash.to_ascii_lowercase();
    let v = bytes(&format!(
        r#"{{"entries":[{{"queryShapeHash":"{lower}","settings":{{"reject":true}}}}]}}"#
    ));
    assert!(restored_value("querySettings", &v).is_err());
    let v = bytes(r#"{"defaultReadConcern":{"level":"local"},"elsewhere":1}"#);
    assert!(restored_value("ReadWriteConcernDefaults", &v).is_err());
}
