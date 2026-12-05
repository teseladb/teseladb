//! 026 FR-017 and `contracts/embed-index.md` (`numDimensions`: the model's when the field names none) on a node in a
//! process of its own: an `autoEmbed` index created without `numDimensions` is stored with the dimensions of its
//! model, embeds the documents of the collection and finds them by text, as one that names them does.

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
use embed::{MEMORY, create_with, found, index_ready, insert, listed, load, static_file, texts};
#[cfg(target_os = "linux")]
use teseladb_bson::Value;
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, start_self};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "an_auto_embed_field_without_dimensions_takes_the_model_s",
            an_auto_embed_field_without_dimensions_takes_the_model_s,
        )],
        &[("one", node)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

/// The dimensions of the test model ([`embed::static_file`]).
#[cfg(target_os = "linux")]
const MODEL_DIMENSIONS: i32 = 4;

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

#[cfg(target_os = "linux")]
fn an_auto_embed_field_without_dimensions_takes_the_model_s() {
    let d = common::DataDir::new("embed-dimensions");
    let n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    insert(&mut c, texts());
    create_with(&mut c, "plain", None);
    let ready =
        until("the index READY", || index_ready(&mut c, "plain").then(|| listed(&mut c, "plain")));
    let Some(Value::Document(def)) = ready.get("latestDefinition") else { panic!("{ready:?}") };
    let Some(Value::Array(fields)) = def.get("fields") else { panic!("{def:?}") };
    let Some(Value::Document(field)) = fields.first() else { panic!("{fields:?}") };
    assert_eq!(field.get("numDimensions"), Some(&Value::Int32(MODEL_DIMENSIONS)), "{field:?}");
    // By the cosine of the normalized sums, as with `numDimensions: 4` (`embed_build.rs`): «gato» is [0.6, 0.8, 0, 0].
    assert_eq!(found(&mut c, "plain", "gato"), [3, 1, 2, 4]);
    // A write after the build is embedded as it is applied.
    insert(&mut c, vec![teseladb_bson::Document::new().with("_id", 6).with("t", "perro")]);
    let perro = found(&mut c, "plain", "perro");
    assert_eq!(embed::top_two(&perro), [4, 6], "{perro:?}");
    assert!(n.stop().success());
}
