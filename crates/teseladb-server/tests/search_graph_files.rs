//! The graph files of a search index (026 FR-097), `<dbpath>/search/<id>-<n>.hnsw`, describe its segment file: a node
//! that writes the segment file again (enough changes for a query to write it, a redefinition the builder builds) or
//! removes it (a drop) removes them with it, and a node that starts removes the graph files of an index without a
//! segment file. None is left behind.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
mod cases {
    use std::path::{Path, PathBuf};

    use teseladb_bson::{Document, Value};
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeArgs, NodeProc, start_self};

    use super::common::{Client, READY, batch, config, ok, until};

    const DB: &str = "graphfiles";
    const COLL: &str = "a";
    /// Documents past the count that makes a query write the index's file again.
    const MANY: i32 = 1100;
    /// A graph file of no index the node has.
    const ORPHAN: &str = "0a0a0a0a0a0a0a0a0a0a0a0a-0.hnsw";

    /// A node on files in the directory it is given.
    pub fn recipe(a: &NodeArgs) -> NodeConfig {
        NodeConfig { data_dir: a.dir.clone(), ..config(a.join.clone()) }
    }

    fn start(dir: &Path) -> NodeProc {
        let node = start_self("node", &[], Some(dir), &[]);
        assert!(node.wait_ready(READY));
        node
    }

    fn insert(c: &mut Client, range: std::ops::Range<i32>) {
        let n = range.len();
        let docs = range
            .map(|i| Value::Document(Document::new().with("_id", i).with("t", "hola mundo")))
            .collect();
        let r =
            c.run(DB, Document::new().with("insert", COLL).with("documents", Value::Array(docs)));
        assert_eq!(r.get("n"), Some(&Value::Int32(i32::try_from(n).unwrap())), "{r:?}");
    }

    fn definition(dynamic: bool) -> Document {
        let fields = Document::new().with("t", Document::new().with("type", "string"));
        let mappings = Document::new().with("dynamic", dynamic);
        let mappings = if dynamic { mappings } else { mappings.with("fields", fields) };
        Document::new().with("mappings", mappings)
    }

    /// The definition version of the index, once the node serves it (`READY`).
    fn ready_version(c: &mut Client) -> Option<i32> {
        let r = c.run(DB, Document::new().with("listSearchIndexes", COLL));
        if !ok(&r) {
            return None;
        }
        batch(&r, "firstBatch").into_iter().find_map(|i| {
            let Value::Document(d) = i else { return None };
            if d.get("status") != Some(&Value::from("READY")) {
                return None;
            }
            match d.get("latestDefinitionVersion") {
                Some(Value::Document(v)) => match v.get("version") {
                    Some(Value::Int32(n)) => Some(*n),
                    _ => None,
                },
                _ => None,
            }
        })
    }

    /// The documents a `$search` for "mundo" finds; `None` while it cannot answer.
    fn found(c: &mut Client) -> Option<usize> {
        let spec =
            Document::new().with("text", Document::new().with("query", "mundo").with("path", "t"));
        let cmd = Document::new()
            .with("aggregate", COLL)
            .with(
                "pipeline",
                Value::Array(vec![Value::Document(Document::new().with("$search", spec))]),
            )
            .with("cursor", Document::new().with("batchSize", 100_000))
            .with("maxTimeMS", 20_000);
        let r = c.run(DB, cmd);
        ok(&r).then(|| batch(&r, "firstBatch").len())
    }

    /// The names of the files in `dir`'s search directory with extension `ext`.
    fn files(dir: &Path, ext: &str) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir.join("search"))
            .expect("the search directory")
            .filter_map(|e| {
                let p = e.ok()?.path();
                (p.extension()? == ext).then(|| p.file_name()?.to_str().map(str::to_string))?
            })
            .collect();
        names.sort();
        names
    }

    /// The stem of the index's segment file, once it is on disk with no write under way.
    fn segment_written(dir: &Path) -> String {
        until("the index's segment file", || {
            let segs = files(dir, "seg");
            (segs.len() == 1 && files(dir, "tmp").is_empty())
                .then(|| segs[0].trim_end_matches(".seg").to_owned())
        })
    }

    /// Graph files of index `stem`, as a campaign that keeps its graph in the store leaves them.
    fn plant(dir: &Path, stem: &str) {
        for n in [0, 5] {
            std::fs::write(dir.join("search").join(format!("{stem}-{n}.hnsw")), b"graph").unwrap();
        }
        assert_eq!(files(dir, "hnsw").len(), 2);
    }

    fn no_graph_files(dir: &Path, after: &str) {
        until(&format!("no graph file after {after}"), || {
            files(dir, "hnsw").is_empty().then_some(())
        });
    }

    pub fn no_graph_file_is_left_behind() {
        let dir: PathBuf =
            std::env::temp_dir().join(format!("teseladb-graphfiles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let node = start(&dir);
        let mut c = Client::new(&node);
        insert(&mut c, 0..3);
        let spec = Document::new().with("name", "default").with("definition", definition(true));
        let cmd = Document::new()
            .with("createSearchIndexes", COLL)
            .with("indexes", Value::Array(vec![Value::Document(spec)]));
        let r = c.run(DB, cmd);
        assert!(ok(&r), "{r:?}");
        until("a first query", || (found(&mut c) == Some(3)).then_some(()));
        let stem = segment_written(&dir);

        // A segment file written again after enough changes.
        plant(&dir, &stem);
        insert(&mut c, 3..MANY);
        let all = usize::try_from(MANY).unwrap();
        until("a query over every document", || (found(&mut c) == Some(all)).then_some(()));
        no_graph_files(&dir, "a rewrite");
        assert_eq!(segment_written(&dir), stem);

        // A redefinition the builder builds.
        plant(&dir, &stem);
        let before = until("the version served", || ready_version(&mut c));
        let cmd = Document::new()
            .with("updateSearchIndex", COLL)
            .with("name", "default")
            .with("definition", definition(false));
        let r = c.run(DB, cmd);
        assert!(ok(&r), "{r:?}");
        until("the new version served", || {
            ready_version(&mut c).filter(|v| *v > before).map(|_| ())
        });
        until("a query on the new version", || (found(&mut c) == Some(all)).then_some(()));
        no_graph_files(&dir, "a redefinition");

        // A drop.
        plant(&dir, &stem);
        let r = c.run(DB, Document::new().with("dropSearchIndex", COLL).with("name", "default"));
        assert!(ok(&r), "{r:?}");
        until("the segment file removed", || files(&dir, "seg").is_empty().then_some(()));
        no_graph_files(&dir, "a drop");

        // A start removes a graph file of no index.
        drop(c);
        std::fs::write(dir.join("search").join(ORPHAN), b"graph").unwrap();
        assert!(node.stop().success());
        let node = start(&dir);
        assert_eq!(files(&dir, "hnsw"), Vec::<String>::new(), "removed at start");
        assert!(node.stop().success());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[("no_graph_file_is_left_behind", cases::no_graph_file_is_left_behind)],
        &[("node", cases::recipe)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
