//! 026 T111 (FR-018): a backup carries the segment files of an `autoEmbed` index of `vectorSearch` with their
//! vectors (011 `segment-format.md`, version 2), and a restore into an empty cluster brings them back: the restored
//! node answers `$vectorSearch` with a text as the node backed up did, with the model of the catalog the backup
//! carries, and its embedding counter (`teseladb_embed_passages_total`) stays at zero until a new write is embedded.

#[cfg(target_os = "linux")]
#[path = "common/mod.rs"]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/embed.rs"]
mod embed;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use common::{Client, until};
#[cfg(target_os = "linux")]
use embed::{
    MEMORY, create, found, index_ready, insert, listed, load, model_ready, passages_embedded,
    settle, static_file, status, texts, top_two,
};
#[cfg(target_os = "linux")]
use teseladb_bson::Document;
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, start_self};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "a_restore_brings_the_vectors_back_with_the_segments",
            a_restore_brings_the_vectors_back_with_the_segments,
        )],
        &[("one", node)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn node(a: &NodeArgs) -> NodeConfig {
    NodeConfig {
        cores: Some(1),
        data_dir: a.dir.clone(),
        join_deadline: Duration::from_secs(30),
        inference: teseladb_server::node_versions::inference(&[], MEMORY),
        ..common::config(a.join.clone())
    }
}

/// Runs `teseladb admin --node <at> <args>`: its exit code and what it wrote.
#[cfg(target_os = "linux")]
fn admin(at: &str, args: &[&str]) -> (i32, String) {
    let argv: Vec<String> =
        ["admin", "--node", at].iter().chain(args).map(|s| (*s).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = teseladb_server::run(&argv, &mut out, &mut err, &|| true);
    let said = format!("{}{}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&err));
    (code, said)
}

#[cfg(target_os = "linux")]
fn a_restore_brings_the_vectors_back_with_the_segments() {
    let first = common::DataDir::new("embed-backup-from");
    let second = common::DataDir::new("embed-backup-to");
    let out = common::DataDir::new("embed-backup-out");
    let n = start_self("one", &[], Some(&first.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    insert(&mut c, texts());
    create(&mut c, "whole", 4);
    until("the index READY", || (status(&listed(&mut c, "whole")) == "READY").then_some(()));
    let want = found(&mut c, "whole", "gato");
    assert_eq!(want, [3, 1, 2, 4]);
    assert_eq!(passages_embedded(&n, "whole"), 4);
    let at = n.admin_addr().expect("an administration port").to_string();
    let backup = out.0.join("backup");
    let (code, said) = admin(&at, &["backup", "--at", "now", "--out", backup.to_str().unwrap()]);
    assert_eq!(code, 0, "{said}");
    assert!(n.stop().success());

    // An empty cluster takes the backup: the catalog with its models and the index, the documents and the segments.
    let fresh = start_self("one", &[], Some(&second.0), &[]);
    assert!(fresh.wait_ready(common::READY));
    let at = fresh.admin_addr().expect("an administration port").to_string();
    let (code, said) = admin(&at, &["restore", "--from", backup.to_str().unwrap()]);
    assert_eq!(code, 0, "{said}");
    let mut c = Client::new(&fresh);
    settle("the restored model READY", || model_ready(&mut c));
    until("the restored index READY", || index_ready(&mut c, "whole").then_some(()));
    settle("the restored answer", || {
        let r = embed::search(&mut c, "whole", "gato");
        common::ok(&r) && embed::ids(&r) == want
    });
    assert_eq!(passages_embedded(&fresh, "whole"), 0, "the vectors came back with the segments");
    // A write after the restore is embedded with the restored model, and only it.
    insert(&mut c, vec![Document::new().with("_id", 6).with("t", "gato gato")]);
    assert_eq!(top_two(&found(&mut c, "whole", "gato")), [3, 6]);
    assert_eq!(passages_embedded(&fresh, "whole"), 1);
    assert!(fresh.stop().success());
}
