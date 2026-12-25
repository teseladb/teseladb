//! Physical backups at a mark and their restore into a cluster that waits for one (039 FR-006, contract
//! `backup-admin.md`).
//!
//! `teseladb admin backup --at <mark> --out <dir>` asks the node for the mark and the ranges ([`Op::Start`]), then the
//! files of each interval piece by piece from the leader of its range, through that node ([`Op::Fetch`], [`source`]).
//! At its end ([`Op::End`]) the node says the highest mark of what it gave, and the manifest is written ([`manifest`]).
//!
//! `teseladb admin restore --from <dir>` checks every file first. The cluster was founded with `--wait-for-restore`: it
//! has its ranges and nothing in them. [`Op::Prepare`] names the ranges and their replicas; every replica gets the files
//! of its range ([`Op::Piece`]) and ingests them ([`Op::Ingest`]); and [`Op::Finish`] ends the wait. What the cluster
//! waits with ([`RESTORE_WAIT`]) is the SHA-256 of the manifest once a restore began: only the same backup goes on.

mod cli;
pub mod manifest;
pub mod source;

#[cfg(test)]
mod fuzz;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use teseladb_bson::{Document, Value};
use teseladb_hlc::Hlc;
use teseladb_meta::command::{Group0Command, RESTORE_WAIT, RestoredModels};
use teseladb_meta::group0::{Group0Sm, RangeDesc};
use teseladb_types::{Decoder, Encoder, GroupId, NodeId};

use crate::admin::{AdminError, Answer, NodeAdmin};
use crate::admin_http::{HttpRequest, HttpResponse, Method};
use crate::catalog_ops::{CatalogAnswer, CatalogReq};
use crate::data::{DataReply, DataReq};
use crate::data_wire::{RemoteReply, RemoteReq};
use crate::log::{Level, Pending, defer_at, json_string};
use crate::logic::NodeMsg;

pub use cli::{Cli, Task, run};
pub use manifest::{MANIFEST, NOW, mark_text, parse_mark};

/// The first key of the records of the transactions, whose intents the rows may still have.
pub const RECORDS: [u8; 1] = [teseladb_keys::space::TXN];
/// The key past the records.
pub const PAST_RECORDS: [u8; 1] = [teseladb_keys::space::SYSTEM];
/// The key past the first system table, the weights of the loaded models (026 FR-018), which a backup copies with the
/// records: the other system tables are of the cluster that has them.
pub const WEIGHTS: [u8; 9] = [teseladb_keys::space::SYSTEM, 0, 0, 0, 0, 0, 0, 0, 1];
/// The rows of SQL, with their catalogs: the first key and the one past the last.
pub const ROWS: ([u8; 1], [u8; 1]) =
    (teseladb_meta::bootstrap::SQL_START, teseladb_meta::bootstrap::SQL_END);

/// Path of the port that starts a backup.
pub const BACKUP: &str = "/admin/backup";
/// Path of the port under which a restore goes.
pub const RESTORE: &str = "/admin/restore";
/// Bytes of a piece of a restore: its body, in Extended JSON, stays under the limit of the port.
pub const RESTORE_PIECE: usize = 512 * 1024;
/// How long the command line waits for something that does not advance.
pub const WAIT: Duration = Duration::from_secs(120);
/// Pause between two questions while waiting.
const PAUSE: Duration = Duration::from_millis(100);

/// What the leader of a range answers for an interval that is not all in it: the range was split, merged or moved.
pub const RANGE_CHANGED: &str = "the range does not have those keys any more";
/// What it answers for a piece of an export that is not there: another replica leads now, or nobody asked for long.
pub const EXPORT_GONE: &str = "the export of the backup is gone: it starts again";

/// The field of a `prepare` with the column pieces of the files of the backup (025 FR-056), as `Pieces::bits`.
const COLUMNS: &str = "columns";

/// An interval of keys, `[start, end)`.
pub type Interval = (Vec<u8>, Vec<u8>);

/// What the port does for a backup or a restore.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// The mark (`None`: now), the cluster, its models and the ranges of what a backup copies.
    Start(Option<Hlc>),
    /// A piece of the export at `at` of an interval of a range.
    Fetch {
        /// Range.
        range: GroupId,
        /// The mark of the backup.
        at: Hlc,
        /// The interval, all in the range.
        interval: Interval,
        /// File.
        file: u32,
        /// Where in the file.
        offset: u64,
    },
    /// The backup at a mark has everything: the highest mark of what it has.
    End(Hlc),
    /// Begins a restore, or goes on with it: the ranges that get the files, with their replicas.
    Prepare {
        /// The SHA-256 of the manifest.
        backup: [u8; 32],
        /// The column pieces that the files may have, which every node has to read.
        columns: u8,
    },
    /// What the replica on a node has of the files of its range.
    Held(GroupId, NodeId),
    /// A piece of a file for the replica on a node.
    Piece {
        /// Range.
        range: GroupId,
        /// The node of the replica.
        node: NodeId,
        /// File.
        file: u32,
        /// Where in the file.
        offset: u64,
        /// The bytes.
        data: Vec<u8>,
    },
    /// The replica on a node ingests its files.
    Ingest {
        /// Range.
        range: GroupId,
        /// The node of the replica.
        node: NodeId,
        /// How many files.
        files: u32,
        /// A mark not below that of anything in them.
        taken: Hlc,
    },
    /// Every replica has its files: the models go in and the cluster waits no more.
    Finish(Box<RestoredModels>),
}

/// What core 0 gives of Group 0 to a backup or a restore.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Group0Part {
    /// The models, their providers and the keys of these.
    pub models: RestoredModels,
    /// What the cluster waits for a backup with, if it waits.
    pub waits: Option<Vec<u8>>,
    /// The ranges of a cluster that waits.
    pub ranges: Vec<RangeDesc>,
}

impl Group0Part {
    /// The part of `sm`.
    #[must_use]
    pub fn of(sm: &Group0Sm) -> Group0Part {
        let waits = sm.settings.get(RESTORE_WAIT).cloned();
        let ranges = match waits {
            Some(_) => sm.ranges.values().cloned().collect(),
            None => Vec::new(),
        };
        Group0Part { models: RestoredModels::of(sm), waits, ranges }
    }
}

fn whole(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Int32(n) => Some(i64::from(*n)),
        Value::Int64(n) => Some(*n),
        Value::Double(f) if f.fract() == 0.0 => Some(*f as i64),
        _ => None,
    }
}

fn number(n: u64) -> Value {
    Value::Int64(i64::try_from(n).unwrap_or(i64::MAX))
}

fn binary(v: Option<&Value>) -> Option<Vec<u8>> {
    match v? {
        Value::Binary { bytes, .. } => Some(bytes.clone()),
        _ => None,
    }
}

fn text<'a>(d: &'a Document, name: &str) -> Option<&'a str> {
    match d.get(name) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}

fn keys(d: &Document, name: &str) -> Option<Vec<u8>> {
    text(d, name).and_then(manifest::unhex)
}

fn mark(d: &Document, name: &str) -> Option<Hlc> {
    text(d, name).and_then(|t| parse_mark(t).ok())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn models_text(models: &RestoredModels) -> String {
    let mut e = Encoder::new();
    models.encode(&mut e);
    hex(&e.finish())
}

fn models(d: &Document) -> Option<RestoredModels> {
    let bytes = keys(d, "models")?;
    let mut d = Decoder::new(&bytes);
    RestoredModels::decode(&mut d).ok().filter(|_| d.finish().is_ok())
}

fn body(req: &HttpRequest) -> Result<Document, AdminError> {
    teseladb_rest::media::decode(&req.body, teseladb_rest::media::Format::Relaxed)
        .map_err(|e| AdminError::bad(format!("the body is not an Extended JSON document: {e:?}")))
}

fn need<T>(value: Option<T>, what: &str) -> Result<T, AdminError> {
    value.ok_or_else(|| AdminError::bad(format!("{what} is missing or does not read")))
}

/// The operation of a request under [`BACKUP`] or [`RESTORE`]:
///
/// - `POST /admin/backup?at=`, `GET /admin/backup/<range>/<file>?at=&start=&end=&offset=` and
///   `POST /admin/backup/end?at=`;
/// - `POST /admin/restore/prepare` with `{backup, columns}`, `GET /admin/restore/<range>/<node>`,
///   `POST /admin/restore/<range>/<node>/<file>?offset=` with `{data}`,
///   `POST /admin/restore/<range>/<node>/ingest` with `{files, taken}` and `POST /admin/restore/finish` with `{models}`.
///
/// `None`: no such route.
pub fn parse(req: &HttpRequest) -> Option<Result<Op, AdminError>> {
    let path = req.path.as_str();
    if path == BACKUP {
        return (req.method == Method::Post).then(|| match req.param("at") {
            None | Some(NOW) => Ok(Op::Start(None)),
            Some(t) => parse_mark(t).map(|h| Op::Start(Some(h))).map_err(AdminError::bad),
        });
    }
    if let Some(rest) = path.strip_prefix(BACKUP).and_then(|r| r.strip_prefix('/')) {
        return parse_backup(req, rest);
    }
    parse_restore(req, path.strip_prefix(RESTORE)?.strip_prefix('/')?)
}

fn parse_backup(req: &HttpRequest, rest: &str) -> Option<Result<Op, AdminError>> {
    let at = || parse_mark(req.param("at").unwrap_or_default()).map_err(AdminError::bad);
    if rest == "end" {
        return (req.method == Method::Post).then(|| at().map(Op::End));
    }
    let (range, file) = rest.split_once('/').filter(|_| req.method == Method::Get)?;
    let key = |name: &str| need(req.param(name).and_then(manifest::unhex), name);
    let fetch = || {
        Ok(Op::Fetch {
            range: GroupId(need(range.parse().ok(), "the range")?),
            at: at()?,
            interval: (key("start")?, key("end")?),
            file: need(file.parse().ok(), "the file")?,
            offset: offset(req)?,
        })
    };
    Some(fetch())
}

fn offset(req: &HttpRequest) -> Result<u64, AdminError> {
    need(req.param("offset").unwrap_or("0").parse().ok(), "offset")
}

fn parse_restore(req: &HttpRequest, rest: &str) -> Option<Result<Op, AdminError>> {
    let post = req.method == Method::Post;
    let prepare = |d: &Document| {
        let backup = keys(d, "backup").and_then(|b| b.try_into().ok());
        let columns = whole(d.get(COLUMNS)).and_then(|n| u8::try_from(n).ok());
        Ok(Op::Prepare { backup: need(backup, "backup")?, columns: need(columns, COLUMNS)? })
    };
    let finish = |d: &Document| need(models(d), "models").map(|m| Op::Finish(Box::new(m)));
    match rest {
        "prepare" if post => return Some(body(req).and_then(|d| prepare(&d))),
        "finish" if post => return Some(body(req).and_then(|d| finish(&d))),
        _ => {}
    }
    let (range, rest) = rest.split_once('/')?;
    let (node, what) = rest.split_once('/').map_or((rest, None), |(n, w)| (n, Some(w)));
    if what.is_some() != post {
        return None;
    }
    let one = || {
        let range = GroupId(need(range.parse().ok(), "the range")?);
        let node = NodeId(need(node.parse().ok(), "the node")?);
        let Some(what) = what else { return Ok(Op::Held(range, node)) };
        let d = body(req)?;
        if what == "ingest" {
            let files = whole(d.get("files")).and_then(|n| u32::try_from(n).ok());
            let (files, taken) = (need(files, "files")?, need(mark(&d, "taken"), "taken")?);
            return Ok(Op::Ingest { range, node, files, taken });
        }
        let file = need(what.parse().ok(), "the file")?;
        let data = need(binary(d.get("data")), "data")?;
        Ok(Op::Piece { range, node, file, offset: offset(req)?, data })
    };
    Some(one())
}

/// The answer of the port to a request under [`BACKUP`] or [`RESTORE`], if it is one of theirs.
pub fn route(req: &HttpRequest, run: impl FnOnce(Op) -> Answer) -> Option<HttpResponse> {
    let op = parse(req)?;
    Some(crate::admin::json(op.and_then(run)))
}

/// A request for the leader of a range (`node` `None`) or for its replica on a node, through the core of this node that
/// has the range or sends it on.
fn remote(
    a: &NodeAdmin,
    (range, node): (GroupId, Option<NodeId>),
    req: RemoteReq,
) -> Result<RemoteReply, AdminError> {
    let core = a.handle.routes.entry(range).map_or(0, |e| usize::from(e.core));
    let msg = match node {
        Some(n) => DataReq::At(n, range, req),
        None => DataReq::Remote(range, req),
    };
    match a.ask(core, |tx| NodeMsg::Data(msg, tx)) {
        Some(Ok(DataReply::Remote(r))) => Ok(r),
        Some(Err(teseladb_range::host::RangeError::Mutation(m))) => Err(AdminError::bad(m.0)),
        Some(Err(e)) => Err(AdminError::unavailable(format!("range {}: {e:?}", range.0))),
        Some(Ok(_)) | None => {
            Err(AdminError::unavailable(format!("range {} did not answer", range.0)))
        }
    }
}

fn unexpected(reply: &RemoteReply) -> AdminError {
    AdminError::unavailable(format!("unexpected answer {reply:?}"))
}

fn piece(reply: RemoteReply) -> Answer {
    let RemoteReply::Piece { ready, sizes, data } = reply else { return Err(unexpected(&reply)) };
    Ok(Document::new()
        .with("ready", ready)
        .with("sizes", Value::Array(sizes.into_iter().map(number).collect()))
        .with("data", Value::Binary { subtype: 0, bytes: data }))
}

fn restored(reply: RemoteReply) -> Answer {
    match reply {
        RemoteReply::Restored { done } => Ok(Document::new().with("done", done)),
        other => Err(unexpected(&other)),
    }
}

/// The settings of Group 0, as this node has them.
fn settings(a: &NodeAdmin) -> Result<BTreeMap<Vec<u8>, Vec<u8>>, AdminError> {
    match a.ask(0, |tx| NodeMsg::Catalog(CatalogReq::Settings, tx)) {
        Some(CatalogAnswer::Settings(all)) => Ok(all),
        _ => Err(AdminError::unavailable("Group 0 did not answer")),
    }
}

fn group0_part(a: &NodeAdmin) -> Result<Group0Part, AdminError> {
    match a.ask(0, |tx| NodeMsg::Catalog(CatalogReq::Backup, tx)) {
        Some(CatalogAnswer::Backup(part)) => Ok(*part),
        _ => Err(AdminError::unavailable("Group 0 did not answer")),
    }
}

fn not_waiting() -> AdminError {
    AdminError::bad(
        "the cluster does not wait for a backup: a restore needs one founded with --wait-for-restore",
    )
}

/// Fails unless the cluster waits for a backup.
fn waiting(a: &NodeAdmin) -> Result<(), AdminError> {
    match teseladb_meta::bootstrap::waits_for_restore(&settings(a)?) {
        true => Ok(()),
        false => Err(not_waiting()),
    }
}

/// Fails unless every node that was not removed reads the column pieces `columns` (025 FR-056): a restore ingests the
/// files as they are.
fn reads_columns(a: &NodeAdmin, columns: u8) -> Result<(), AdminError> {
    if columns == 0 {
        return Ok(());
    }
    let Some(carried) = teseladb_keys::columns::Pieces::from_bits(columns) else {
        return Err(AdminError::bad(format!(
            "the files of the backup have column pieces this node does not know ({columns})"
        )));
    };
    let Some(view) = a.ask(0, NodeMsg::View).filter(|v| v.bootstrapped) else {
        return Err(AdminError::unavailable("Group 0 did not answer"));
    };
    let read = crate::node_versions::pieces_read_by(view.node_states.clone(), &settings(a)?);
    match read.intersect(carried) == carried {
        true => Ok(()),
        false => Err(AdminError::bad(
            "the files of the backup have column pieces that some node of the cluster does not \
             read: restore it once every node runs the version that reads them",
        )),
    }
}

/// The highest mark this node knows of.
fn latest(a: &NodeAdmin) -> Hlc {
    let now = Hlc { physical: crate::clock::wall_ms(), logical: 0 };
    a.handle.clock.0.peek().max(now)
}

/// A range as the port shows it.
fn range_document(range: GroupId, (start, end): &Interval) -> Document {
    Document::new().with("range", number(range.0)).with("start", hex(start)).with("end", hex(end))
}

fn start(a: &NodeAdmin, at: Option<Hlc>) -> Answer {
    let Some(view) = a.ask(0, NodeMsg::View).filter(|v| v.bootstrapped) else {
        return Err(AdminError::unavailable("Group 0 did not answer"));
    };
    let part = group0_part(a)?;
    if part.waits.is_some() {
        return Err(AdminError::bad("the cluster waits for a backup: it has nothing to copy"));
    }
    let now = latest(a);
    let at = at.unwrap_or(now);
    if at > now {
        return Err(AdminError::bad(format!(
            "that mark did not come yet: the one of now is {}",
            mark_text(now)
        )));
    }
    let ranges = a.handle.routes.entries().into_iter().filter_map(|e| {
        let interval = source::backed_up(&e.start, &e.end);
        (interval.0 < interval.1).then(|| Value::Document(range_document(e.group, &interval)))
    });
    let columns = crate::node_versions::backup_pieces(&settings(a)?).bits();
    Ok(Document::new()
        .with("cluster", hex(&view.cluster_id))
        .with("mark", mark_text(at))
        .with("catalogs", number(u64::from(teseladb_rel_catalog::CATALOG_VERSION)))
        .with(COLUMNS, number(u64::from(columns)))
        .with("models", models_text(&part.models))
        .with("ranges", Value::Array(ranges.collect())))
}

/// Why a restore of the backup `backup` cannot go on in a cluster that waits with `waits`, if it cannot.
fn other_backup(waits: Option<&Vec<u8>>, backup: &[u8; 32]) -> Option<AdminError> {
    let Some(waits) = waits else { return Some(not_waiting()) };
    let began = waits.len() == backup.len() && waits != backup;
    began.then(|| {
        AdminError::bad(format!(
            "the restore of another backup began in this cluster (its manifest has the SHA-256 {}): go on with that \
             one, or make the cluster again",
            hex(waits)
        ))
    })
}

/// The ranges of a cluster that waits, with what each takes of a backup and all of its replicas, learners too: one that
/// got nothing would keep the range empty. `None` while some of them is not there yet.
fn targets(ranges: &[RangeDesc]) -> Option<Vec<(GroupId, Interval, Vec<NodeId>)>> {
    let mut all: Vec<_> = ranges
        .iter()
        .map(|d| (d.group, source::backed_up(&d.start, &d.end), d))
        .filter(|(_, (start, end), _)| start < end)
        .map(|(group, interval, d)| {
            (group, interval, d.replicas.iter().map(|(node, _)| *node).collect())
        })
        .collect();
    all.sort_by(|a, b| a.1.cmp(&b.1));
    let rows = all.last().is_some_and(|(_, i, _)| i.1 == ROWS.1);
    let records = all.first().is_some_and(|(_, i, _)| i.0 == RECORDS);
    (rows && records).then_some(all)
}

fn prepare(a: &NodeAdmin, backup: [u8; 32], columns: u8) -> Answer {
    reads_columns(a, columns)?;
    // The ranges of a cluster just founded come a moment later.
    let until = Instant::now() + crate::admin::CORE_WAIT;
    let (waits, targets) = loop {
        let part = group0_part(a)?;
        if let Some(e) = other_backup(part.waits.as_ref(), &backup) {
            return Err(e);
        }
        if let Some(targets) = targets(&part.ranges) {
            break (part.waits, targets);
        }
        if Instant::now() >= until {
            return Err(AdminError::unavailable("the cluster has not made its ranges yet"));
        }
        teseladb_io::engine::wait::sleep(PAUSE);
    };
    if waits.as_deref() != Some(&backup[..]) {
        let (key, value) = (RESTORE_WAIT.to_vec(), backup.to_vec());
        a.group0(Group0Command::SetSetting { key, value })?;
    }
    let ranges = targets.into_iter().map(|(range, interval, nodes)| {
        let nodes = nodes.into_iter().map(|n| number(n.0)).collect();
        Value::Document(range_document(range, &interval).with("nodes", Value::Array(nodes)))
    });
    Ok(Document::new().with("ranges", Value::Array(ranges.collect())))
}

/// What the log of the node says of the beginning and the end of a backup or a restore (036 FR-014): its message and
/// what it is about. The steps between have no line.
fn audited(op: &Op) -> Option<(&'static str, String)> {
    let mark = |at: &Hlc| mark_text(*at);
    match op {
        Op::Start(at) => {
            Some(("A backup begins", at.as_ref().map_or_else(|| NOW.to_owned(), mark)))
        }
        Op::End(at) => Some(("A backup ends", mark(at))),
        Op::Prepare { backup, .. } => Some(("A restore goes on", hex(backup))),
        Op::Finish(_) => Some(("A restore ends", String::new())),
        Op::Fetch { .. } | Op::Held(..) | Op::Piece { .. } | Op::Ingest { .. } => None,
    }
}

/// The line of [`audited`] with who asked and how it went.
fn audit_line((msg, about): (&str, String), caller: Option<&str>, done: &Answer) -> Pending {
    let result = match done {
        Ok(_) => "ok",
        Err(e) => e.message.as_str(),
    };
    let mut attr = String::from("{\"user\":");
    match caller {
        Some(name) => json_string(&mut attr, name),
        None => attr.push_str("null"),
    }
    for (name, value) in [("of", about.as_str()), ("result", result)] {
        if !value.is_empty() {
            let _ = write!(attr, ",\"{name}\":");
            json_string(&mut attr, value);
        }
    }
    attr.push('}');
    Pending { id: 0, msg: msg.to_owned(), attr }
}

/// Runs `op` on node `a` for `caller`, the user of the port (`None`: a node of the cluster, or a port without TLS).
pub fn run_op(a: &NodeAdmin, op: Op, caller: Option<&str>) -> Answer {
    let audited = audited(&op);
    let done = step(a, op);
    if let Some(about) = audited {
        defer_at(Level::Info, audit_line(about, caller, &done));
    }
    done
}

fn step(a: &NodeAdmin, op: Op) -> Answer {
    match op {
        Op::Start(at) => start(a, at),
        Op::Fetch { range, at, interval, file, offset } => {
            piece(remote(a, (range, None), RemoteReq::BackupFetch { at, interval, file, offset })?)
        }
        // The answers of the leaders brought their clocks: nothing they gave is above this one.
        Op::End(_) => Ok(Document::new().with("taken", mark_text(latest(a)))),
        Op::Prepare { backup, columns } => prepare(a, backup, columns),
        Op::Held(range, node) => {
            waiting(a)?;
            piece(remote(a, (range, Some(node)), RemoteReq::RestoreHeld)?)
        }
        Op::Piece { range, node, file, offset, data } => {
            waiting(a)?;
            let req = RemoteReq::RestorePiece { file, offset, data };
            restored(remote(a, (range, Some(node)), req)?)
        }
        Op::Ingest { range, node, files, taken } => {
            // The replica clears what a restore that was cut left in its range: only a cluster that waits may lose it.
            waiting(a)?;
            // The clock of the node passes everything in the files, and what it sends takes that to the replicas: every
            // read after the restore sees the rows.
            a.handle.clock.0.update(taken);
            restored(remote(a, (range, Some(node)), RemoteReq::RestoreIngest { files })?)
        }
        Op::Finish(models) => {
            a.group0(Group0Command::EndRestore(models))?;
            Ok(Document::new().with("done", true))
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
