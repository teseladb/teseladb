//! The upgrade of 026 (FR-012, FR-017, FR-115, FR-118; tasks T116 and T321), `--scenario embed`: three nodes of
//! the previous published version, which has no embeddings, are replaced one by one by this checkout's binary.
//!
//! - While a node of the previous version runs, the built-in model is not in the catalog (that node does not announce
//!   it, FR-012), an `autoEmbed` index over it is refused (`BadValue`, FR-030), and a `graph` model, which needs the
//!   binary's operator set, does not load: the previous version announces no operator set (FR-118).
//! - Once every node runs the new binary the built-in model enters `READY`, the same `autoEmbed` index is created and
//!   answers a text query on every node, and the `graph` model loads, reaches `READY` and serves its own index.
//! - Then the next upgrade: each node in turn is stopped and started again on the new image. While it is down and
//!   once it is back, both indexes answer on the nodes that run, the built-in model stays `READY` with the version and
//!   SHA-256 it had, and the definitions the indexes pinned (model, dimensions) do not change. A node that lacked a
//!   built-in model or a tokenizer or chunker version an index pins would not join again (FR-017).

use std::time::{Duration, Instant};

use teseladb_bson::{Document, Value};
use teseladb_embed::executor::PARAM_MEMORY_BYTES;
use teseladb_embed::weights::descriptor::ParamValue;
use teseladb_embed::weights::model_file::ModelFile;

use crate::client::{Client, Reply};
use crate::docker::{self, Node};
use crate::scenario::{addr, nodes, ready};

/// The database and collection of the documents the indexes embed.
const DB: &str = "up";
const COLL: &str = "texts";
/// The documents' texts: the built-in model is multilingual.
const TEXTS: [&str; 6] = [
    "el gato negro duerme en la casa",
    "un perro blanco corre por el parque",
    "the black cat sleeps in the house",
    "a white dog runs in the park",
    "gato",
    "perro",
];
/// The database of the commands of the catalog of models.
const MODELS_DB: &str = "admin";
/// The built-in model of the binary and the alias an index names it by.
const BUILTIN: &str = "teseladb/static-multilingual-1";
const DEFAULT: &str = "teseladb/default";
/// The `graph` model the scenario loads, written by the importer.
pub const GRAPH: &str = "acme/upgrade-graph";
/// The indexes over the built-in model and over the `graph` model.
const AUTO_INDEX: &str = "auto_default";
const GRAPH_INDEX: &str = "auto_graph";
/// `BadValue`: an index over a model the catalog does not hold.
const BAD_VALUE: i32 = 2;
/// The options of `teseladb start` of the new binary: one inference thread, which the `graph` model needs.
const NEW_OPTIONS: [&str; 2] = ["--inference-threads", "1"];
/// The label of each image in the report.
const OLD_LABEL: &str = "previous";
const NEW_LABEL: &str = "new";
/// A model's `READY`, an index's build or a node's catching up.
const SETTLE: Duration = Duration::from_secs(180);
/// Bytes of each portion of a load.
const PORTION: usize = 64 << 10;

/// What the run takes.
#[derive(Clone, Debug)]
pub struct Config {
    /// The previous published version, by digest.
    pub old: String,
    /// This checkout's image.
    pub new: String,
}

/// What the built-in model and the indexes look like before the next upgrade, compared after each node's restart.
#[derive(Debug, PartialEq)]
struct Kept {
    builtin: Vec<(String, String)>,
    definitions: Vec<Document>,
}

/// Every step, in order; the time of each is printed.
pub fn all(cfg: &Config, graph_file: &[u8]) -> Result<(), String> {
    let start = Instant::now();
    docker::create()?;
    for (k, node) in nodes().into_iter().enumerate() {
        up(node, &cfg.old, OLD_LABEL, k > 0)?;
    }
    seed()?;
    say(start, "three nodes of the previous version, documents written");
    up_again(Node(1), &cfg.new, NEW_LABEL)?;
    mixed(graph_file)?;
    say(start, "node 1 new: no built-in model, the index and the graph model refused");
    up_again(Node(2), &cfg.new, NEW_LABEL)?;
    mixed(graph_file)?;
    say(start, "nodes 1 and 2 new: still refused");
    up_again(Node(3), &cfg.new, NEW_LABEL)?;
    for node in nodes() {
        settle(&format!("{BUILTIN} READY on node {}", node.0), || model_state(node, BUILTIN))?;
    }
    say(start, "every node new: the built-in model is READY");
    create_index(Node(2), AUTO_INDEX, DEFAULT)?;
    load_graph(Node(1), graph_file)?;
    settle(&format!("{GRAPH} READY"), || model_state(Node(1), GRAPH))?;
    create_index(Node(3), GRAPH_INDEX, GRAPH)?;
    answer_everywhere(&nodes())?;
    say(start, "both indexes answer on every node; the graph model READY");
    let kept = kept(Node(1))?;
    for node in nodes() {
        docker::stop(node)?;
        let others: Vec<Node> = nodes().into_iter().filter(|n| *n != node).collect();
        answer_everywhere(&others)?;
        up(node, &cfg.new, NEW_LABEL, false)?;
        answer_everywhere(&nodes())?;
        for n in nodes() {
            let now = kept_after(n)?;
            if now != kept {
                return Err(format!("node {}: {now:?} after its restart, {kept:?} before", n.0));
            }
        }
        say(start, &format!("next upgrade: node {} again, the models and indexes kept", node.0));
    }
    Ok(())
}

fn say(start: Instant, what: &str) {
    println!("== upgrade embed [{:>4} s] {what}", start.elapsed().as_secs());
}

fn new_options(image_is_new: bool) -> Vec<String> {
    if image_is_new { NEW_OPTIONS.map(str::to_owned).to_vec() } else { Vec::new() }
}

/// Starts `node` on `image` and waits until it answers and takes a write.
fn up(node: Node, image: &str, label: &str, join: bool) -> Result<(), String> {
    docker::start(node, image, join, &[], &new_options(label == NEW_LABEL))?;
    println!("   node {} started on the {label} image", node.0);
    ready(node)
}

/// `node` stopped and started again on `image`, on its own data.
fn up_again(node: Node, image: &str, label: &str) -> Result<(), String> {
    docker::stop(node)?;
    up(node, image, label, false)
}

fn seed() -> Result<(), String> {
    let docs: Vec<Value> = TEXTS
        .iter()
        .enumerate()
        .map(|(i, t)| Value::from(Document::new().with("_id", i as i32 + 1).with("t", *t)))
        .collect();
    let mut c = Client::connect(addr(Node(1)), SETTLE)?;
    c.ok(DB, Document::new().with("insert", COLL).with("documents", docs)).map(drop)
}

/// The checks while a node of the previous version runs, through every node of the new binary.
fn mixed(graph_file: &[u8]) -> Result<(), String> {
    for node in new_nodes()? {
        if model_state(node, BUILTIN) {
            return Err(format!("node {}: {BUILTIN} READY while a previous node runs", node.0));
        }
        let mut c = Client::connect(addr(node), SETTLE)?;
        match c.run(DB, index_command(AUTO_INDEX, DEFAULT))? {
            Reply::Failed(BAD_VALUE, _) => {}
            other => {
                return Err(format!("node {}: the index answered {other:?}, not BadValue", node.0));
            }
        }
        match load(&mut c, graph_file)? {
            Reply::Failed(..) => {}
            Reply::Ok(d) => return Err(format!("node {}: the graph model loaded: {d:?}", node.0)),
        }
        if model_state(node, GRAPH) {
            return Err(format!("node {}: {GRAPH} READY while a previous node runs", node.0));
        }
    }
    Ok(())
}

/// The nodes that answer `listEmbeddingModels`: those of the new binary.
fn new_nodes() -> Result<Vec<Node>, String> {
    let mut out = Vec::new();
    for node in nodes() {
        let mut c = Client::connect(addr(node), SETTLE)?;
        if let Reply::Ok(_) = c.run(MODELS_DB, Document::new().with("listEmbeddingModels", 1))? {
            out.push(node);
        }
    }
    Ok(out)
}

/// The models `node` lists.
fn models(node: Node) -> Result<Vec<Document>, String> {
    let mut c = Client::connect(addr(node), SETTLE)?;
    let r = c.ok(MODELS_DB, Document::new().with("listEmbeddingModels", 1))?;
    Ok(docs(r.get("models")))
}

fn docs(v: Option<&Value>) -> Vec<Document> {
    match v {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| match x {
                Value::Document(d) => Some(d.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn text(d: &Document, field: &str) -> String {
    match d.get(field) {
        Some(Value::String(s)) => s.clone(),
        Some(other) => format!("{other:?}"),
        None => String::new(),
    }
}

/// Whether `node` lists `name` as `READY`.
fn model_state(node: Node, name: &str) -> bool {
    models(node)
        .is_ok_and(|m| m.iter().any(|d| text(d, "name") == name && text(d, "state") == "READY"))
}

/// Waits up to [`SETTLE`] until `f` holds.
fn settle(what: &str, mut f: impl FnMut() -> bool) -> Result<(), String> {
    let until = Instant::now() + SETTLE;
    while !f() {
        if Instant::now() >= until {
            return Err(format!("timed out waiting for {what}"));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Ok(())
}

/// `createSearchIndexes` of an `autoEmbed` index `name` over `t` with `model`.
pub fn index_command(name: &str, model: &str) -> Document {
    let field = Document::new()
        .with("type", "autoEmbed")
        .with("path", "t")
        .with("model", model)
        .with("modality", "text");
    let def = Document::new().with("fields", vec![Value::from(field)]);
    let spec =
        Document::new().with("name", name).with("type", "vectorSearch").with("definition", def);
    Document::new().with("createSearchIndexes", COLL).with("indexes", vec![Value::from(spec)])
}

fn create_index(node: Node, name: &str, model: &str) -> Result<(), String> {
    Client::connect(addr(node), SETTLE)?.ok(DB, index_command(name, model))?;
    for n in nodes() {
        settle(&format!("{name} READY on node {}", n.0), || index_status(n, name) == "READY")?;
    }
    Ok(())
}

/// The listings of the indexes of the collection on `node`.
fn listings(node: Node) -> Result<Vec<Document>, String> {
    let mut c = Client::connect(addr(node), SETTLE)?;
    let r = c.ok(DB, Document::new().with("listSearchIndexes", COLL))?;
    match r.get("cursor") {
        Some(Value::Document(cur)) => Ok(docs(cur.get("firstBatch"))),
        _ => Ok(Vec::new()),
    }
}

fn index_status(node: Node, name: &str) -> String {
    listings(node)
        .ok()
        .and_then(|l| l.into_iter().find(|d| text(d, "name") == name))
        .map(|d| text(&d, "status"))
        .unwrap_or_default()
}

/// `$vectorSearch` with text `q` over index `name`: the `_id`s it gives.
fn search(node: Node, name: &str, q: &str) -> Result<Vec<i64>, String> {
    let spec = Document::new()
        .with("index", name)
        .with("path", "t")
        .with("query", Document::new().with("text", q))
        .with("numCandidates", 100)
        .with("limit", 10);
    let cmd = Document::new()
        .with("aggregate", COLL)
        .with("pipeline", vec![Value::from(Document::new().with("$vectorSearch", spec))])
        .with("cursor", Document::new())
        .with("maxTimeMS", 20_000);
    let r = Client::connect(addr(node), SETTLE)?.ok(DB, cmd)?;
    let batch = match r.get("cursor") {
        Some(Value::Document(cur)) => docs(cur.get("firstBatch")),
        _ => Vec::new(),
    };
    Ok(batch.iter().filter_map(|d| crate::client::number(d, "_id")).collect())
}

/// The documents about a white dog, in Spanish and in English: what the built-in model puts first for [`DOG`].
const ABOUT_DOGS: [i64; 3] = [2, 4, 6];
const DOG: &str = "perro blanco";

/// Both indexes answer on each of `on`: the built-in model puts a document about dogs first, and the `graph` model
/// gives documents.
fn answer_everywhere(on: &[Node]) -> Result<(), String> {
    for &node in on {
        settle(&format!("the indexes answering on node {}", node.0), || {
            let built_in = search(node, AUTO_INDEX, DOG);
            let graph = search(node, GRAPH_INDEX, "gato negro");
            let first = built_in.as_ref().ok().and_then(|ids| ids.first().copied());
            first.is_some_and(|id| ABOUT_DOGS.contains(&id)) && graph.is_ok_and(|g| !g.is_empty())
        })?;
    }
    Ok(())
}

/// The built-in models (name, version, SHA-256, state) and the indexes' definitions `node` lists.
fn kept(node: Node) -> Result<Kept, String> {
    let builtin = models(node)?
        .iter()
        .filter(|d| text(d, "source") == "builtin")
        .map(|d| {
            (
                text(d, "name"),
                format!("{}:{}:{}", text(d, "version"), text(d, "sha256"), text(d, "state")),
            )
        })
        .collect();
    let mut definitions: Vec<(String, Document)> = listings(node)?
        .into_iter()
        .map(|d| match d.get("latestDefinition") {
            Some(Value::Document(def)) => (text(&d, "name"), def.clone()),
            _ => (text(&d, "name"), Document::new()),
        })
        .collect();
    definitions.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Kept { builtin, definitions: definitions.into_iter().map(|(_, d)| d).collect() })
}

/// [`kept`] of `node`, waiting while the node that just started reads its catalog.
fn kept_after(node: Node) -> Result<Kept, String> {
    let mut last = Err(String::new());
    let _ = settle(&format!("the catalog of node {}", node.0), || {
        last = kept(node);
        last.as_ref().is_ok_and(|k| k.builtin.len() == 1 && k.definitions.len() == 2)
    });
    last
}

/// The memory the descriptor of the `graph` model's file declares.
pub fn declared(file: &[u8]) -> Result<u64, String> {
    let m = ModelFile::parse(file).map_err(|e| e.to_string())?;
    m.descriptor()
        .parameter(PARAM_MEMORY_BYTES)
        .and_then(ParamValue::as_uint)
        .ok_or_else(|| format!("the file declares no {PARAM_MEMORY_BYTES}"))
}

/// Sends the `graph` model's file by portions; the last answer or the first refusal.
fn load(c: &mut Client, file: &[u8]) -> Result<Reply, String> {
    let sha = file[file.len() - 32..].to_vec();
    let memory = i64::try_from(declared(file)?).map_err(|e| e.to_string())?;
    let total = i64::try_from(file.len()).map_err(|e| e.to_string())?;
    let mut at = 0;
    loop {
        let end = (at + PORTION).min(file.len());
        let portion = Document::new()
            .with("loadEmbeddingModel", GRAPH)
            .with("offset", Value::Int64(i64::try_from(at).map_err(|e| e.to_string())?))
            .with("totalBytes", Value::Int64(total))
            .with("sha256", Value::Binary { subtype: 0, bytes: sha.clone() })
            .with("memoryBytes", Value::Int64(memory))
            .with("data", Value::Binary { subtype: 0, bytes: file[at..end].to_vec() });
        let r = c.run(MODELS_DB, portion)?;
        if matches!(r, Reply::Failed(..)) || end >= file.len() {
            return Ok(r);
        }
        at = end;
    }
}

fn load_graph(node: Node, file: &[u8]) -> Result<(), String> {
    let mut c = Client::connect(addr(node), SETTLE)?;
    match load(&mut c, file)? {
        Reply::Ok(_) => Ok(()),
        Reply::Failed(code, msg) => Err(format!("the graph model did not load: {code} {msg}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_index_names_its_model_over_the_text_field() {
        let c = index_command(AUTO_INDEX, DEFAULT);
        assert_eq!(c.get("createSearchIndexes"), Some(&Value::from(COLL)));
        let Some(Value::Array(indexes)) = c.get("indexes") else { panic!("{c:?}") };
        let Value::Document(spec) = &indexes[0] else { panic!() };
        assert_eq!(spec.get("type"), Some(&Value::from("vectorSearch")));
        let Some(Value::Document(def)) = spec.get("definition") else { panic!() };
        let fields = docs(def.get("fields"));
        assert_eq!(fields[0].get("model"), Some(&Value::from(DEFAULT)));
        assert_eq!(fields[0].get("type"), Some(&Value::from("autoEmbed")));
    }

    #[test]
    fn only_the_new_binary_gets_the_inference_threads() {
        assert_eq!(new_options(true), ["--inference-threads", "1"]);
        assert!(new_options(false).is_empty(), "the previous version does not know the option");
    }

    #[test]
    fn the_graph_model_declares_its_memory() {
        let file = crate::graph_model::graph_file(GRAPH);
        assert!(declared(&file).is_ok_and(|m| m > 0));
        assert!(declared(b"not a model file").is_err());
    }
}
