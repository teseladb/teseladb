//! The segment files of a search index on a node that no longer holds its collection (011 FR-013, 026 FR-035,
//! FR-097): a node keeps one file per index, `<dbpath>/search/<id>.seg`, with the segments of the whole collection,
//! and its graph files beside it. A split and a merge of the collection's range leave that file on every node, and
//! the searches answer the same. A node that holds no range of the collection any longer (drained, its replica moved
//! to a fourth node) removes the file and its graph files, while the nodes that keep the data go on answering; and a
//! node that starts with such a file removes it too.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
mod cases {
    use std::net::SocketAddr;
    use std::path::{Path, PathBuf};

    use teseladb_bson::{Document, Value};
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeArgs, NodeProc, start_self};

    use super::common::{Client, READY, batch, config, ok, until};

    const DB: &str = "segleave";
    const COLL: &str = "c";
    /// The graphs planted beside the index's segment file.
    const GRAPHS: [u32; 2] = [0, 5];

    /// A node on files in the directory it is given, with an administration port.
    pub fn recipe(a: &NodeArgs) -> NodeConfig {
        NodeConfig {
            data_dir: a.dir.clone(),
            admin_listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
            ..config(a.join.clone())
        }
    }

    /// Runs `teseladb admin --node <at> <args>`: exit code, standard output and error.
    fn admin(at: &str, args: &[&str]) -> (i32, String, String) {
        let argv: Vec<String> =
            ["admin", "--node", at].iter().chain(args).map(|s| (*s).to_owned()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = teseladb_server::run(&argv, &mut out, &mut err, &|| true);
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    }

    fn ranges(at: &str) -> usize {
        admin(at, &["ranges"]).1.lines().count()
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

    /// The documents a `$search` for "mundo" finds; its answer while it cannot.
    fn found(c: &mut Client) -> Result<usize, Document> {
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
        if ok(&r) { Ok(batch(&r, "firstBatch").len()) } else { Err(r) }
    }

    /// Every node answers a search with `n` documents; past [`READY`] the test fails with the node's last answer.
    fn every_node_finds(nodes: &[&NodeProc], n: usize) {
        for node in nodes {
            let mut c = Client::new(node);
            let end = std::time::Instant::now() + READY;
            loop {
                let got = found(&mut c);
                if got.as_ref().is_ok_and(|k| *k == n) {
                    break;
                }
                let id = node.node_id();
                let at = nodes[0].admin_addr().unwrap().to_string();
                assert!(
                    std::time::Instant::now() < end,
                    "node {id:?}: {n} documents, got {got:?}; ranges {}",
                    admin(&at, &["--format", "json", "ranges"]).1
                );
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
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

    /// The name of the index's segment file, once it is on disk with no write under way.
    fn segment_written(dir: &Path) -> String {
        until("the index's segment file", || {
            let segs = files(dir, "seg");
            (segs.len() == 1 && files(dir, "tmp").is_empty()).then(|| segs[0].clone())
        })
    }

    /// Graph files of the index whose segment file is `seg`, as a campaign that keeps its graph in the store
    /// leaves them.
    fn plant_graphs(dir: &Path, seg: &str) {
        let stem = seg.trim_end_matches(".seg");
        for n in GRAPHS {
            std::fs::write(dir.join("search").join(format!("{stem}-{n}.hnsw")), b"graph").unwrap();
        }
    }

    fn no_index_files(dir: &Path, after: &str) {
        until(&format!("no segment or graph file after {after}"), || {
            (files(dir, "seg").is_empty() && files(dir, "hnsw").is_empty()).then_some(())
        });
    }

    pub fn a_node_that_no_longer_holds_the_collection_removes_its_files() {
        let root: PathBuf =
            std::env::temp_dir().join(format!("teseladb-segleave-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dirs: Vec<PathBuf> = (1..=4).map(|i| root.join(format!("n{i}"))).collect();
        for d in &dirs {
            std::fs::create_dir_all(d).unwrap();
        }
        let n1 = start_self("node", &[], Some(&dirs[0]), &[]);
        assert!(n1.wait_ready(READY));
        let seed = vec![n1.peer_addr().to_string()];
        let n2 = start_self("node", &seed, Some(&dirs[1]), &[]);
        let n3 = start_self("node", &seed, Some(&dirs[2]), &[]);
        assert!(n2.wait_ready(READY) && n3.wait_ready(READY));
        let three = [n1.node_id(), n2.node_id(), n3.node_id()];
        until("three replicas", || {
            let d = n1.view(READY)?.data_range?;
            (d.nodes() == three && !d.settling).then_some(())
        });
        let at = n1.admin_addr().unwrap().to_string();
        let mut c = Client::new(&n1);
        insert(&mut c, 0..10);
        let def = Document::new().with("mappings", Document::new().with("dynamic", true));
        let spec = Document::new().with("name", "default").with("definition", def);
        let cmd = Document::new()
            .with("createSearchIndexes", COLL)
            .with("indexes", Value::Array(vec![Value::Document(spec)]));
        assert!(ok(&c.run(DB, cmd)));
        every_node_finds(&[&n1, &n2, &n3], 10);
        let seg = segment_written(&dirs[0]);
        for d in &dirs[..3] {
            assert_eq!(segment_written(d), seg);
        }

        // A split and a merge of the collection's range: every node still holds the collection, and keeps the file.
        let (code, _, err) =
            admin(&at, &["range", "split", "1", "--at", r#"{"ns": "segleave.c", "_id": 5}"#]);
        assert_eq!(code, 0, "{err}");
        until("the split", || (ranges(&at) == 2).then_some(()));
        insert(&mut c, 10..20);
        every_node_finds(&[&n1, &n2, &n3], 20);
        let (code, _, err) = admin(&at, &["range", "merge", "1"]);
        assert_eq!(code, 0, "{err}");
        until("the merge", || (ranges(&at) == 1).then_some(()));
        insert(&mut c, 20..30);
        every_node_finds(&[&n1, &n2, &n3], 30);
        for d in &dirs[..3] {
            assert_eq!(segment_written(d), seg, "{}", d.display());
        }

        // The range moves from node 3 to a fourth node: node 3 removes the index's file and its graph files; the
        // others keep theirs, the fourth gets the index with the range, and all answer.
        let n4 = start_self("node", &seed, Some(&dirs[3]), &[]);
        assert!(n4.wait_ready(READY));
        plant_graphs(&dirs[2], &seg);
        let kept = std::fs::read(dirs[2].join("search").join(&seg)).unwrap();
        let id = n3.node_id().0.to_string();
        let (code, _, err) = admin(&at, &["node", "drain", &id]);
        assert_eq!(code, 0, "{err}");
        let moved = [n1.node_id(), n2.node_id(), n4.node_id()];
        until("the range moves from node 3 to node 4", || {
            let d = n1.view(READY)?.data_range?;
            let nodes = d.nodes();
            (moved.iter().all(|n| nodes.contains(n))
                && !nodes.contains(&n3.node_id())
                && !d.settling)
                .then_some(())
        });
        no_index_files(&dirs[2], "the range left");
        insert(&mut c, 30..40);
        every_node_finds(&[&n1, &n2, &n4], 40);
        for d in [&dirs[0], &dirs[1], &dirs[3]] {
            assert_eq!(segment_written(d), seg, "{}", d.display());
        }

        // A start with the file put back removes it again: the node holds no range of the collection.
        assert!(n3.stop().success());
        std::fs::write(dirs[2].join("search").join(&seg), &kept).unwrap();
        plant_graphs(&dirs[2], &seg);
        let n3 = start_self("node", &seed, Some(&dirs[2]), &[]);
        no_index_files(&dirs[2], "a start");
        every_node_finds(&[&n1, &n2, &n4], 40);

        drop(c);
        for n in [n4, n3, n2, n1] {
            n.stop();
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "a_node_that_no_longer_holds_the_collection_removes_its_files",
            cases::a_node_that_no_longer_holds_the_collection_removes_its_files,
        )],
        &[("node", cases::recipe)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
