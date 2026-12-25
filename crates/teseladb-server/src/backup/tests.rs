use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use teseladb_meta::group0::ReplicaRole;

use super::manifest::{Manifest, OLD_MANIFEST};
use super::*;

const MARK: Hlc = Hlc { physical: 1_700_000_000_123, logical: 4 };
const LATER: Hlc = Hlc { physical: 1_700_000_000_456, logical: 0 };

fn req(method: Method, target: &str, body: &Document) -> HttpRequest {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let query = query
        .split('&')
        .filter(|q| !q.is_empty())
        .map(|q| {
            let (k, v) = q.split_once('=').unwrap_or((q, ""));
            (k.to_owned(), v.to_owned())
        })
        .collect();
    let body = teseladb_rest::media::encode(body, teseladb_rest::media::Format::Relaxed).unwrap();
    HttpRequest { method, path: path.to_owned(), query, body }
}

fn op(method: Method, target: &str, body: Document) -> Option<Result<Op, AdminError>> {
    parse(&req(method, target, &body))
}

fn bin(b: &[u8]) -> Value {
    Value::Binary { subtype: 0, bytes: b.to_vec() }
}

fn none() -> Document {
    Document::new()
}

#[test]
fn each_route_reads_its_operation() {
    let (get, post) = (Method::Get, Method::Post);
    let at = mark_text(MARK);
    let (range, node) = (GroupId(7), NodeId(2));
    let interval = (vec![6], vec![6, 0xab]);
    let sum = "0a".repeat(32);
    let models = models_text(&RestoredModels::default());
    for (method, target, body, want) in [
        (post, BACKUP.to_owned(), none(), Op::Start(None)),
        (post, "/admin/backup?at=now".to_owned(), none(), Op::Start(None)),
        (post, format!("/admin/backup?at={at}"), none(), Op::Start(Some(MARK))),
        (post, format!("/admin/backup/end?at={at}"), none(), Op::End(MARK)),
        (
            get,
            format!("/admin/backup/7/3?at={at}&start=06&end=06ab&offset=9"),
            none(),
            Op::Fetch { range, at: MARK, interval, file: 3, offset: 9 },
        ),
        (
            post,
            "/admin/restore/prepare".to_owned(),
            none().with("backup", sum).with(COLUMNS, 15),
            Op::Prepare { backup: [10; 32], columns: 15 },
        ),
        (get, "/admin/restore/7/2".to_owned(), none(), Op::Held(range, node)),
        (
            post,
            "/admin/restore/7/2/3?offset=5".to_owned(),
            none().with("data", bin(&[9])),
            Op::Piece { range, node, file: 3, offset: 5, data: vec![9] },
        ),
        (
            post,
            "/admin/restore/7/2/ingest".to_owned(),
            none().with("files", 4).with("taken", at.clone()),
            Op::Ingest { range, node, files: 4, taken: MARK },
        ),
        (
            post,
            "/admin/restore/finish".to_owned(),
            none().with("models", models),
            Op::Finish(Box::default()),
        ),
    ] {
        assert_eq!(op(method, &target, body), Some(Ok(want)), "{target}");
    }
}

#[test]
fn what_is_not_a_route_of_theirs_goes_elsewhere_and_what_does_not_read_is_refused() {
    let (get, post) = (Method::Get, Method::Post);
    for (method, target) in [
        (get, "/admin/ranges"),
        (get, BACKUP),
        (get, "/admin/backup/end?at=1.1"),
        (get, "/admin/backup/7"),
        (post, "/admin/backup/7/0?at=1.1&start=06&end=07"),
        (post, "/admin/restore/7"),
        (post, "/admin/restore/7/2"),
        (get, "/admin/restore/7/2/0"),
    ] {
        assert_eq!(op(method, target, none()), None, "{target}");
    }
    let good = || none().with("backup", "0a".repeat(32)).with(COLUMNS, 0);
    for (method, target, body) in [
        (post, "/admin/backup?at=x", none()),
        (post, "/admin/backup/end", none()),
        (get, "/admin/backup/x/0?at=1.1&start=06&end=07", none()),
        (get, "/admin/restore/prepare/x", none()),
        (get, "/admin/backup/7/x?at=1.1&start=06&end=07", none()),
        (get, "/admin/backup/7/0?start=06&end=07", none()),
        (get, "/admin/backup/7/0?at=1.1&start=6&end=07", none()),
        (get, "/admin/backup/7/0?at=1.1&start=06", none()),
        (get, "/admin/backup/7/0?at=1.1&start=06&end=07&offset=-1", none()),
        (get, "/admin/restore/7/x", none()),
        (post, "/admin/restore/prepare", none()),
        (post, "/admin/restore/prepare", good().with("backup", "0a")),
        (post, "/admin/restore/prepare", none().with("backup", "0a".repeat(32)).with(COLUMNS, 300)),
        (post, "/admin/restore/finish", none().with("models", "ff")),
        (post, "/admin/restore/7/2/x?offset=0", none().with("data", bin(&[1]))),
        (post, "/admin/restore/7/2/0", none().with("data", "x")),
        (post, "/admin/restore/7/2/ingest", none().with("files", 1)),
    ] {
        assert!(matches!(op(method, target, body), Some(Err(e)) if e.status == 400), "{target}");
    }
    let mut broken = req(post, "/admin/restore/finish", &none());
    broken.body = b"{".to_vec();
    assert!(matches!(parse(&broken), Some(Err(_))));
    let answered = route(&req(post, BACKUP, &none()), |_| Ok(none()));
    assert_eq!(answered.map(|r| r.status), Some(200));
}

fn desc(group: u64, start: &[u8], end: &[u8], nodes: &[(u64, ReplicaRole)]) -> RangeDesc {
    RangeDesc {
        group: GroupId(group),
        start: start.to_vec(),
        end: end.to_vec(),
        core: 0,
        replicas: nodes.iter().map(|(n, r)| (NodeId(*n), *r)).collect(),
        replica_epoch: 1,
        generation: 1,
        leader_hint: None,
        leader_term: 0,
        pending_split: None,
        settling: true,
        moved_ms: 0,
    }
}

#[test]
fn a_restore_goes_to_every_replica_of_both_ranges_learners_too() {
    let roles = [(1, ReplicaRole::Voter), (2, ReplicaRole::Learner), (3, ReplicaRole::Voter)];
    let (first, rows) = (desc(1, &[1], &[4], &roles), desc(2, &[6], &[7], &roles[..1]));
    let all = targets(&[rows.clone(), first.clone()]).unwrap();
    assert_eq!(
        all,
        [
            (
                GroupId(1),
                (RECORDS.to_vec(), WEIGHTS.to_vec()),
                vec![NodeId(1), NodeId(2), NodeId(3)]
            ),
            (GroupId(2), (ROWS.0.to_vec(), ROWS.1.to_vec()), vec![NodeId(1)]),
        ]
    );
    // The one of the rows comes a moment after the first.
    assert_eq!(targets(&[first]), None);
    assert_eq!(targets(&[rows]), None);
    assert_eq!(targets(&[]), None);
}

#[test]
fn only_the_same_backup_goes_on_in_a_cluster_that_waits() {
    let (mine, other) = ([1; 32], [2; 32]);
    assert_eq!(other_backup(None, &mine), Some(not_waiting()));
    assert_eq!(other_backup(Some(&vec![1]), &mine), None, "nothing began");
    assert_eq!(other_backup(Some(&mine.to_vec()), &mine), None);
    let refused = other_backup(Some(&other.to_vec()), &mine).unwrap();
    assert!(refused.message.contains(&"02".repeat(32)), "{refused:?}");
}

#[test]
fn a_cluster_that_waits_shows_its_ranges_and_another_none() {
    let mut sm = Group0Sm::default();
    sm.ranges.insert(GroupId(1), desc(1, &[1], &[4], &[]));
    let part = Group0Part::of(&sm);
    assert_eq!((part.waits, part.ranges.len()), (None, 0));
    sm.settings.insert(RESTORE_WAIT.to_vec(), vec![1]);
    let part = Group0Part::of(&sm);
    assert_eq!((part.waits, part.ranges.len()), (Some(vec![1]), 1));
}

#[test]
fn the_log_says_who_asked_and_how_it_went() {
    let line = |op: Op, caller, done: Answer| {
        let p = audit_line(audited(&op).unwrap(), caller, &done);
        (p.msg, p.attr)
    };
    let at = mark_text(MARK);
    assert_eq!(
        line(Op::Start(Some(MARK)), Some("CN=ann"), Ok(none())),
        ("A backup begins".to_owned(), format!(r#"{{"user":"CN=ann","of":"{at}","result":"ok"}}"#))
    );
    assert_eq!(
        line(Op::Finish(Box::default()), None, Err(AdminError::bad("no \"wait\""))),
        ("A restore ends".to_owned(), r#"{"user":null,"result":"no \"wait\""}"#.to_owned())
    );
    assert!(audited(&Op::Start(None)).unwrap().1.contains(NOW));
    assert!(audited(&Op::End(MARK)).is_some());
    assert!(audited(&Op::Prepare { backup: [0; 32], columns: 0 }).is_some());
    assert!(audited(&Op::Held(GroupId(1), NodeId(1))).is_none());
}

/// A range of [`FakeNode`]: its number, its interval and its files.
type FakeRange = (u64, Interval, Vec<Vec<u8>>);

/// A cluster behind the port: what it gives to a backup, and what its replicas get of a restore.
struct FakeNode {
    ranges: RefCell<Vec<FakeRange>>,
    /// The nodes with a replica.
    nodes: RefCell<Vec<u64>>,
    /// Bytes of a piece of a backup.
    piece: usize,
    /// How many times an export is asked for until it is ready.
    slow: Cell<usize>,
    /// Whether an ingestion ends as soon as it is asked for.
    at_once: bool,
    waits: RefCell<Option<Vec<u8>>>,
    /// The files that came to each replica, by range and node.
    held: RefCell<BTreeMap<(u64, u64), Vec<Vec<u8>>>>,
    ingested: RefCell<BTreeMap<(u64, u64), Hlc>>,
    log: RefCell<Vec<String>>,
}

fn rows(from: u8, to: u8) -> Interval {
    let edge = |b: u8| if b == 0 { vec![] } else { vec![b] };
    ([&ROWS.0[..], &edge(from)].concat(), if to == 0 { ROWS.1.to_vec() } else { vec![6, to] })
}

fn cluster() -> FakeNode {
    let records = (RECORDS.to_vec(), WEIGHTS.to_vec());
    let ranges = vec![
        (1, records, vec![b"records".to_vec()]),
        (2, rows(0, 0), vec![b"some rows".to_vec(), Vec::new(), b"more".to_vec()]),
    ];
    FakeNode {
        ranges: RefCell::new(ranges),
        nodes: RefCell::new(vec![1, 2]),
        piece: 4,
        slow: Cell::new(2),
        at_once: false,
        waits: RefCell::new(Some(vec![1])),
        held: RefCell::default(),
        ingested: RefCell::default(),
        log: RefCell::default(),
    }
}

/// One that has everything ready when it is asked for.
fn ready_cluster() -> FakeNode {
    FakeNode { slow: Cell::new(0), at_once: true, ..cluster() }
}

impl FakeNode {
    fn shown(&self, nodes: bool) -> Value {
        let one = |(range, interval, _): &FakeRange| {
            let d = range_document(GroupId(*range), interval);
            let all = self.nodes.borrow().iter().map(|n| number(*n)).collect();
            Value::Document(if nodes { d.with("nodes", Value::Array(all)) } else { d })
        };
        Value::Array(self.ranges.borrow().iter().map(one).collect())
    }

    fn call(&self, method: Method, target: &str, body: &[u8]) -> Answer {
        self.log.borrow_mut().push(format!("{method:?} {target}"));
        let mut req = req(method, target, &none());
        req.body = body.to_vec();
        match parse(&req).expect("a route")? {
            Op::Start(at) => Ok(none()
                .with("cluster", hex(&[0xcc; 16]))
                .with("mark", mark_text(at.unwrap_or(MARK)))
                .with("catalogs", number(u64::from(teseladb_rel_catalog::CATALOG_VERSION)))
                .with(COLUMNS, 3)
                .with("models", models_text(&RestoredModels::default()))
                .with("ranges", self.shown(false))),
            Op::End(_) => Ok(none().with("taken", mark_text(LATER))),
            Op::Fetch { range, interval, file, offset, .. } => {
                let ranges = self.ranges.borrow();
                let Some((_, _, files)) = ranges
                    .iter()
                    .find(|(r, i, _)| *r == range.0 && i.0 <= interval.0 && interval.1 <= i.1)
                else {
                    return Err(AdminError::bad(RANGE_CHANGED));
                };
                let ready = self.slow.get() == 0;
                self.slow.set(self.slow.get().saturating_sub(1));
                let sizes = files.iter().map(|f| f.len() as u64).collect();
                let data = match files.get(file as usize).filter(|_| ready) {
                    Some(f) => f[offset as usize..].iter().copied().take(self.piece).collect(),
                    None => Vec::new(),
                };
                piece(RemoteReply::Piece { ready, sizes: if ready { sizes } else { vec![] }, data })
            }
            Op::Prepare { backup, .. } => {
                if let Some(e) = other_backup(self.waits.borrow().as_ref(), &backup) {
                    return Err(e);
                }
                *self.waits.borrow_mut() = Some(backup.to_vec());
                Ok(none().with("ranges", self.shown(true)))
            }
            Op::Held(range, node) => {
                let key = (range.0, node.0);
                let ready = self.ingested.borrow().contains_key(&key);
                let held = self.held.borrow();
                let sizes = held.get(&key).into_iter().flatten().map(|f| f.len() as u64).collect();
                piece(RemoteReply::Piece { ready, sizes, data: Vec::new() })
            }
            Op::Piece { range, node, file, offset, data } => {
                let key = (range.0, node.0);
                let mut held = self.held.borrow_mut();
                let files = held.entry(key).or_default();
                if (file, offset) == (0, 0) {
                    files.clear();
                    self.ingested.borrow_mut().remove(&key);
                }
                if file as usize == files.len() && offset == 0 {
                    files.push(Vec::new());
                }
                match files.last_mut().filter(|f| f.len() as u64 == offset) {
                    Some(f) => f.extend(data),
                    None => return Err(AdminError::bad("a restore's piece came out of order")),
                }
                Ok(none().with("done", false))
            }
            Op::Ingest { range, node, files, taken } => {
                let key = (range.0, node.0);
                if self.held.borrow().get(&key).map(Vec::len) != Some(files as usize) {
                    return Err(AdminError::bad("the restore's files did not all come"));
                }
                // Done the second time, unless it is always ready.
                let again = self.ingested.borrow_mut().insert(key, taken).is_some();
                let done = again || self.at_once;
                Ok(none().with("done", done))
            }
            Op::Finish(_) => {
                *self.waits.borrow_mut() = None;
                Ok(none().with("done", true))
            }
        }
    }

    fn files(&self, range: u64) -> Vec<Vec<u8>> {
        self.ranges.borrow().iter().find(|(r, ..)| *r == range).unwrap().2.clone()
    }

    fn pieces(&self) -> usize {
        self.log
            .borrow()
            .iter()
            .filter(|l| l.contains("/restore/") && l.contains("offset="))
            .count()
    }
}

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let p = std::env::temp_dir()
            .join(format!("teseladb-backup-unit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Dir(p)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn cli<'a>(call: &'a dyn Fn(Method, &str, &[u8]) -> Answer) -> Cli<'a> {
    Cli { call, wait: Duration::from_secs(5) }
}

/// One that does not wait.
fn hasty<'a>(call: &'a dyn Fn(Method, &str, &[u8]) -> Answer) -> Cli<'a> {
    Cli { call, wait: Duration::ZERO }
}

/// A backup of `node` in a directory.
fn backed_up_of(node: &FakeNode, name: &str) -> (Dir, Manifest) {
    let dir = Dir::new(name);
    let call = |m: Method, t: &str, b: &[u8]| node.call(m, t, b);
    let manifest = cli(&call).backup(None, &dir.0).unwrap();
    (dir, manifest)
}

fn read_all(dir: &Path, range: &manifest::BackupRange) -> Vec<Vec<u8>> {
    range.files.iter().map(|f| std::fs::read(dir.join(&f.name)).unwrap()).collect()
}

#[test]
fn a_backup_writes_its_files_and_then_its_manifest_and_a_restore_gives_them_to_every_replica() {
    let node = cluster();
    let (dir, m) = backed_up_of(&node, "round");
    assert_eq!((m.mark, m.taken, m.cluster, m.columns), (MARK, LATER, [0xcc; 16], 3));
    assert_eq!(m.ranges.len(), 2);
    assert_eq!((&m.ranges[0].start[..], &m.ranges[0].end[..]), (&RECORDS[..], &WEIGHTS[..]));
    assert_eq!(read_all(&dir.0, &m.ranges[0]), node.files(1));
    assert_eq!(read_all(&dir.0, &m.ranges[1]), node.files(2));
    assert_eq!(Manifest::decode(&std::fs::read(dir.0.join(MANIFEST)).unwrap()), Ok(m.clone()));
    let left = std::fs::read_dir(&dir.0).unwrap().count();
    assert_eq!(left, 2, "the manifest and the ranges");

    let call = |m: Method, t: &str, b: &[u8]| node.call(m, t, b);
    assert_eq!(cli(&call).restore(&dir.0, false).unwrap(), m);
    for (range, replica) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
        assert_eq!(
            node.held.borrow()[&(range, replica)],
            node.files(range),
            "{range} on {replica}"
        );
        assert_eq!(
            node.ingested.borrow()[&(range, replica)],
            LATER,
            "the clock passes what came late"
        );
    }
    assert!(node.log.borrow().last().unwrap().ends_with("/finish"));
    // It does not wait any more.
    let again = cli(&call).restore(&dir.0, false).unwrap_err();
    assert!(again.contains("--wait-for-restore"), "{again}");
}

#[test]
fn a_range_that_splits_while_it_is_copied_leaves_nothing_out() {
    let node = cluster();
    let split = Cell::new(false);
    let dir = Dir::new("split");
    let call = |m: Method, t: &str, b: &[u8]| {
        // The rows split after the list was given and before the first piece of them.
        if t.starts_with("/admin/backup/2/") && !split.replace(true) {
            let left = (2, rows(0, 5), vec![b"left".to_vec()]);
            let right = (3, rows(5, 0), vec![b"right".to_vec()]);
            node.ranges.borrow_mut().splice(1.., [left, right]);
        }
        node.call(m, t, b)
    };
    let m = cli(&call).backup(None, &dir.0).unwrap();
    let edges: Vec<_> = m.ranges.iter().map(|r| (r.start.clone(), r.end.clone())).collect();
    assert_eq!(edges, [(RECORDS.to_vec(), WEIGHTS.to_vec()), rows(0, 5), rows(5, 0)]);
    assert_eq!(read_all(&dir.0, &m.ranges[1]), [b"left"]);
    assert_eq!(read_all(&dir.0, &m.ranges[2]), [b"right"]);
    // The cluster it goes back to has one range for both.
    let new = cluster();
    let call = |m: Method, t: &str, b: &[u8]| new.call(m, t, b);
    cli(&call).restore(&dir.0, false).unwrap();
    assert_eq!(new.held.borrow()[&(2, 1)], [b"left".to_vec(), b"right".to_vec()]);
}

#[test]
fn a_merge_while_a_range_is_copied_copies_nothing_twice() {
    let node = cluster();
    let halves =
        [(2, rows(0, 5), vec![b"left".to_vec()]), (3, rows(5, 0), vec![b"right".to_vec()])];
    node.ranges.borrow_mut().splice(1.., halves);
    let dir = Dir::new("merge");
    let call = |m: Method, t: &str, b: &[u8]| {
        if t.starts_with("/admin/backup/3/") {
            // The right one is not there any more: the left one has its keys.
            let whole = (2, rows(0, 0), vec![b"what the leader exports of the right".to_vec()]);
            node.ranges.borrow_mut().splice(1.., [whole]);
        }
        node.call(m, t, b)
    };
    let m = cli(&call).backup(None, &dir.0).unwrap();
    let asked = node
        .log
        .borrow()
        .iter()
        .filter(|l| l.contains("/2/0") && l.contains("start=0605&end=07"))
        .count();
    assert!(asked > 0, "only what was missing: {:?}", node.log.borrow());
    assert_eq!((m.ranges.len(), &m.ranges[2].start[..]), (3, &[6, 5][..]));
}

#[test]
fn an_export_that_is_another_one_is_copied_again_from_its_start() {
    let node = cluster();
    let moved = Cell::new(false);
    let dir = Dir::new("again");
    let call = |m: Method, t: &str, b: &[u8]| {
        // Another replica leads after the first piece, and its files are others.
        if t.contains("/2/0?") && t.ends_with("offset=4") && !moved.replace(true) {
            node.ranges.borrow_mut()[1].2 = vec![b"the same rows".to_vec()];
        }
        node.call(m, t, b)
    };
    let m = cli(&call).backup(None, &dir.0).unwrap();
    assert!(moved.get());
    assert_eq!(read_all(&dir.0, &m.ranges[1]), [b"the same rows"]);
    let files = std::fs::read_dir(dir.0.join("ranges/000001")).unwrap().count();
    assert_eq!(files, 1, "nothing of the first try is left");
}

#[test]
fn a_backup_that_does_not_end_has_no_manifest_and_one_that_did_is_not_written_over() {
    let node = ready_cluster();
    let dir = Dir::new("cut");
    let gone = |m: Method, t: &str, b: &[u8]| match t.contains("/backup/2/") {
        true => Err(AdminError::unavailable("range 2 did not answer")),
        false => node.call(m, t, b),
    };
    assert!(hasty(&gone).backup(None, &dir.0).unwrap_err().contains("range 2"));
    assert!(!dir.0.join(MANIFEST).exists());
    let refused = hasty(&gone).restore(&dir.0, false).unwrap_err();
    assert!(refused.contains("not a backup that ended"), "{refused}");
    // The same directory takes the next one.
    let call = |m: Method, t: &str, b: &[u8]| node.call(m, t, b);
    cli(&call).backup(None, &dir.0).unwrap();
    assert!(cli(&call).backup(None, &dir.0).unwrap_err().contains("already has a backup"));
}

#[test]
fn what_the_node_refuses_for_good_is_said_at_once() {
    let dir = Dir::new("refused");
    let node = ready_cluster();
    let asked = Cell::new(0);
    let old = |m: Method, t: &str, b: &[u8]| match t.contains("/backup/1/") {
        true => {
            asked.set(asked.get() + 1);
            Err(AdminError::bad("the history no longer reaches that mark"))
        }
        false => node.call(m, t, b),
    };
    let e = Cli { call: &old, wait: WAIT }.backup(Some("5.1"), &dir.0).unwrap_err();
    assert!(e.contains("history") && asked.get() == 1, "{e}");
    assert!(node.log.borrow()[0].ends_with("?at=5.1"));
    assert!(cli(&old).backup(Some("x"), &dir.0).unwrap_err().contains("not a mark"));
    // An answer without what a backup needs.
    let empty = |_: Method, _: &str, _: &[u8]| Ok(none());
    assert!(cli(&empty).backup(None, &dir.0).unwrap_err().contains("mark"));
    let hole = |m: Method, t: &str, b: &[u8]| node.call(m, t, b);
    node.ranges.borrow_mut().pop();
    assert!(hasty(&hole).backup(None, &dir.0).unwrap_err().contains("no range has the keys"));
    // An export that is never ready, and a piece without bytes.
    let never = cluster();
    never.slow.set(usize::MAX);
    let call = |m: Method, t: &str, b: &[u8]| never.call(m, t, b);
    assert!(hasty(&call).backup(None, &dir.0).unwrap_err().contains("in time"));
    let nothing = FakeNode { piece: 0, slow: Cell::new(0), ..cluster() };
    let call = |m: Method, t: &str, b: &[u8]| nothing.call(m, t, b);
    assert!(cli(&call).backup(None, &dir.0).unwrap_err().contains("data"));
}

#[test]
fn a_restore_checks_the_whole_backup_before_it_asks_for_anything() {
    let node = cluster();
    let (dir, m) = backed_up_of(&node, "check");
    node.log.borrow_mut().clear();
    let call = |m: Method, t: &str, b: &[u8]| node.call(m, t, b);
    let c = cli(&call);
    let write = |m: &Manifest| std::fs::write(dir.0.join(MANIFEST), m.encode().unwrap()).unwrap();
    let newer = Manifest { catalogs: teseladb_rel_catalog::CATALOG_VERSION + 1, ..m.clone() };
    write(&newer);
    assert!(c.restore(&dir.0, false).unwrap_err().contains("catalogs"));
    std::fs::write(dir.0.join(MANIFEST), b"x").unwrap();
    assert!(c.restore(&dir.0, false).unwrap_err().contains("does not read"));
    write(&m);
    let file = dir.0.join(&m.ranges[1].files[0].name);
    let bytes = std::fs::read(&file).unwrap();
    std::fs::write(&file, b"SOME ROWS").unwrap();
    assert!(c.restore(&dir.0, false).unwrap_err().contains("SHA-256"));
    std::fs::write(&file, &bytes[1..]).unwrap();
    assert!(c.restore(&dir.0, false).unwrap_err().contains("SHA-256"));
    std::fs::remove_file(&file).unwrap();
    assert!(c.restore(&dir.0, false).unwrap_err().contains("000000.sst"));
    std::fs::remove_file(dir.0.join(MANIFEST)).unwrap();
    std::fs::write(dir.0.join(OLD_MANIFEST), b"").unwrap();
    assert!(c.restore(&dir.0, false).unwrap_err().contains("before 1.0"));
    assert!(node.log.borrow().is_empty(), "nothing reached the node");
}

/// Cuts the restore of a backup after `after` pieces, and goes on with it.
fn cut_and_go_on(name: &str, after: usize, resume: bool) -> (FakeNode, usize, usize) {
    let node = ready_cluster();
    let (dir, _) = backed_up_of(&node, name);
    let call = |m: Method, t: &str, b: &[u8]| node.call(m, t, b);
    let cut = |m: Method, t: &str, b: &[u8]| match node.pieces() >= after {
        true => Err(AdminError::unavailable("cut")),
        false => node.call(m, t, b),
    };
    assert_eq!(hasty(&cut).restore(&dir.0, false).unwrap_err(), "cut");
    let before = node.pieces();
    cli(&call).restore(&dir.0, resume).unwrap();
    let sent = node.pieces() - before;
    (node, before, sent)
}

#[test]
fn a_restore_that_was_cut_sends_what_is_missing() {
    let whole = cut_and_go_on("whole", 5, false);
    let rest = cut_and_go_on("rest", 5, true);
    assert_eq!(whole.1, rest.1);
    assert!(rest.2 < whole.2, "{} of {}", rest.2, whole.2);
    for (range, replica) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
        for node in [&whole.0, &rest.0] {
            assert_eq!(node.held.borrow()[&(range, replica)], node.files(range));
        }
    }
}

#[test]
fn another_backup_does_not_go_on_with_a_restore_that_was_cut() {
    let node = cluster();
    let (dir, _) = backed_up_of(&node, "other");
    *node.waits.borrow_mut() = Some(vec![7; 32]);
    let call = |m: Method, t: &str, b: &[u8]| node.call(m, t, b);
    for resume in [false, true] {
        assert!(cli(&call).restore(&dir.0, resume).unwrap_err().contains("another backup"));
    }
    assert_eq!(node.pieces(), 0);
}

#[test]
fn a_replica_that_lost_its_files_gets_them_again_and_one_that_came_meanwhile_too() {
    let node = cluster();
    let (dir, _) = backed_up_of(&node, "lost");
    let lost = Cell::new(false);
    let call = |m: Method, t: &str, b: &[u8]| {
        if t.ends_with("/2/2/ingest") && !lost.replace(true) {
            node.held.borrow_mut().remove(&(2, 2));
            node.nodes.borrow_mut().push(3);
            return Err(AdminError::bad("no restore of this range is under way"));
        }
        node.call(m, t, b)
    };
    cli(&call).restore(&dir.0, false).unwrap();
    assert!(lost.get());
    for replica in [2, 3] {
        assert_eq!(node.held.borrow()[&(2, replica)], node.files(2), "{replica}");
        assert!(node.ingested.borrow().contains_key(&(2, replica)));
    }
}

#[test]
fn a_file_larger_than_a_piece_goes_in_several() {
    let node = FakeNode { piece: RESTORE_PIECE, ..cluster() };
    let big: Vec<u8> = (0..RESTORE_PIECE + 5).map(|i| (i % 251) as u8).collect();
    node.ranges.borrow_mut()[1].2 = vec![big];
    let (dir, _) = backed_up_of(&node, "big");
    let call = |m: Method, t: &str, b: &[u8]| node.call(m, t, b);
    cli(&call).restore(&dir.0, false).unwrap();
    assert_eq!(node.held.borrow()[&(2, 1)], node.files(2));
}

#[test]
fn a_restore_that_does_not_advance_ends() {
    let node = cluster();
    let (dir, _) = backed_up_of(&node, "stuck");
    let never = |m: Method, t: &str, b: &[u8]| match t.ends_with("/ingest") {
        true => Ok(none().with("done", false)),
        false => node.call(m, t, b),
    };
    assert!(hasty(&never).restore(&dir.0, false).unwrap_err().contains("in time"));
    // A cluster whose ranges are not those of one that waits.
    node.ranges.borrow_mut().pop();
    let call = |m: Method, t: &str, b: &[u8]| node.call(m, t, b);
    assert!(cli(&call).restore(&dir.0, false).unwrap_err().contains("no range of the cluster"));
}

#[test]
fn the_command_line_reads_its_options_and_says_what_it_cannot_do() {
    use crate::admin::AdminAction;
    // Its exchanges run on an engine of its own, in its turn.
    let _engine = crate::outbound::test_engine::scoped();
    let words = |w: &[&str]| -> Vec<String> { w.iter().map(|s| (*s).to_owned()).collect() };
    let action = |w: &[&str]| crate::admin::parse(&words(w)).map(|o| o.action);
    let restore = |resume| Ok(AdminAction::Restore { from: "x".to_owned(), resume });
    assert_eq!(action(&["restore", "--from", "x"]), restore(false));
    assert_eq!(action(&["restore", "--resume", "--from", "x"]), restore(true));
    assert!(action(&["restore", "--resume"]).is_err());
    assert!(action(&["backup", "--out", "x", "--at", "2026-12-25T10:30:00Z"]).is_ok());

    let dir = Dir::new("cli");
    let run_it = |w: &[&str]| {
        let o = crate::admin::parse(&words(w)).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = crate::admin::run(&o, &mut out, &mut err);
        (code, String::from_utf8(err).unwrap())
    };
    let at = |p: &Path| p.to_str().unwrap().to_owned();
    let (out, plain) = (dir.0.join("out"), dir.0.join("plain"));
    std::fs::write(&plain, b"").unwrap();
    for (words, says) in [
        (["backup", "--out", &at(&out)], "cannot reach"),
        (["backup", "--out", &at(&plain.join("x"))], "plain"),
        (["restore", "--from", &at(&dir.0)], MANIFEST),
    ] {
        let (code, err) = run_it(&[&["--node", "127.0.0.1:1"][..], &words].concat());
        assert!(code == 1 && err.contains(says), "{words:?}: {err}");
    }
    let doc = none().with("mark", "1.2");
    assert_eq!(cli::shown(false, "text".to_owned(), &doc).unwrap(), "text");
    assert_eq!(cli::shown(true, "text".to_owned(), &doc).unwrap(), r#"{"mark":"1.2"}"#);
}
