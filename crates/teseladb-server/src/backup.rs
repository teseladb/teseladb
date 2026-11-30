//! Backups at a mark and their restore into an empty cluster (007 FR-021, D-028, plan «Copias de
//! seguridad», contract `admin-cli.md`).
//!
//! `teseladb admin backup --at <mark|now> --out <dir>` asks the node for the backup's mark, the
//! catalog and the data ranges ([`Op::Start`]), then fetches the files of each range piece by
//! piece from the range's leader through that node ([`Op::Fetch`], [`source`]) and writes them in
//! `<dir>/ranges/<range>/` with `manifest.bson`, which lists every file with its SHA-256.
//!
//! `teseladb admin restore --from <dir>` checks every file against the manifest first, then asks
//! the node whether the cluster is empty ([`Op::Prepare`]: no collections and one data range, with
//! its replicas), sends the files to every replica of that range ([`Op::Piece`]), each of which
//! ingests them ([`Op::Ingest`]) before the catalog makes the collections visible
//! ([`Op::Finish`]). A replica added later takes the data with a snapshot, as any new replica
//! does (005, `transfer`).

pub mod source;

#[cfg(test)]
mod fuzz;

use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_hlc::Hlc;
use teseladb_hlc::{from_timestamp, to_timestamp};
use teseladb_meta::command::Group0Command;
use teseladb_types::{Decoder, GroupId, NodeId};

use crate::admin::{AdminError, AdminOpts, Answer, NodeAdmin};
use crate::admin_http::{HttpRequest, HttpResponse, Method};
use crate::catalog_ops::{CatalogAnswer, CatalogReq};
use crate::data::{DataReply, DataReq};
use crate::data_wire::{RemoteReply, RemoteReq};
use crate::logic::NodeMsg;

/// The first key a backup copies: documents and index entries (`01`) and transaction records
/// (`02`), whose intents the documents may still carry.
pub const BACKUP_START: [u8; 1] = [teseladb_keys::space::DATA];
/// The first key past what a backup copies: the system tables (`03`) belong to the cluster that
/// holds them.
pub const BACKUP_END: [u8; 1] = [teseladb_keys::space::SYSTEM];
/// Path of the port that starts a backup.
pub const BACKUP: &str = "/admin/backup";
/// Path of the port under which a restore goes.
pub const RESTORE: &str = "/admin/restore";
/// The manifest's file in a backup's directory.
pub const MANIFEST: &str = "manifest.bson";
/// The manifest's format.
pub const FORMAT: i32 = 1;
/// The field of the manifest that notes the archive's objects (025 FR-068).
pub const ARCHIVE_NOTE: &str = "archive";
/// What the note says: the objects are not in the backup.
pub const ARCHIVE_NOTE_TEXT: &str = "the archive's objects stay in the cold tier and are not in \
     this backup: a cluster restored from it reads them there and never deletes them";

/// What a backup at a mark says when the history of the catalog's changes no longer reaches it.
pub const CATALOG_BELOW_HISTORY: &str = "the catalog's history of changes no longer reaches \
     that mark: take the backup at a later mark";

/// What a backup at a mark says when the history of the users, roles and API keys no longer
/// reaches it (025 lane R47): the backup would carry the users of now with the data of then.
pub const SECURITY_BELOW_HISTORY: &str = "the history of the users, roles and API keys no longer \
     reaches that mark (it was dropped, or a restore replaced them after it): take the backup at \
     a later mark";

/// What a refused restore of a backup with archive rules or manifests says: Group 0 takes it
/// only when every node has `--archive-url` (025 FR-060, FR-068).
pub const RESTORE_NEEDS_ARCHIVE_URL: &str = "the backup has archive rules or manifests, and a \
     restore of them needs every node of the cluster started with --archive-url";

/// The note of a backup of `catalog` on its archive (025 FR-068): the collections whose manifest
/// it carries and their objects, which stay in the store; `None` without archive, so a backup
/// without one is written as before.
#[must_use]
pub fn archive_note(catalog: &teseladb_meta::catalog::Catalog) -> Option<Document> {
    let manifests: Vec<_> = catalog.archive.values().filter(|s| !s.entries.is_empty()).collect();
    if manifests.is_empty() {
        return None;
    }
    let objects: usize = manifests.iter().map(|s| s.entries.len()).sum();
    let count = |n: usize| Value::Int64(i64::try_from(n).unwrap_or(i64::MAX));
    Some(
        Document::new()
            .with("collections", count(manifests.len()))
            .with("objects", count(objects))
            .with("note", ARCHIVE_NOTE_TEXT),
    )
}
fn node_value(n: NodeId) -> Value {
    Value::Int64(i64::try_from(n.0).unwrap_or(i64::MAX))
}

/// Bytes of a restore's piece: its body, in Extended JSON, stays under the port's limit.
pub const RESTORE_PIECE: usize = 512 * 1024;
/// How long the CLI waits for a range's export, or for the restore's range to keep one replica.
pub const WAIT: Duration = Duration::from_secs(120);
/// Pause between two questions while waiting.
const PAUSE: Duration = Duration::from_millis(100);

/// What the port does for a backup or a restore.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// The mark (`None`: now), the cluster, its catalog and its data ranges.
    Start(Option<Hlc>),
    /// A piece of range `range`'s export at `at`.
    Fetch {
        /// Range.
        range: GroupId,
        /// The backup's mark.
        at: Hlc,
        /// File.
        file: u32,
        /// Where in the file.
        offset: u64,
    },
    /// Checks that the cluster is empty: its data range and the range's replicas; and that every
    /// node that is not removed reads the column pieces the backup's files may carry.
    Prepare {
        /// Those pieces, as `Pieces::bits` (025 FR-056, FR-058): 0 for a backup without them or
        /// made before the manifest said so.
        columns: u8,
    },
    /// A piece of a restore's file for the replica of range `range` on node `node`.
    Piece {
        /// Range.
        range: GroupId,
        /// The replica's node.
        node: NodeId,
        /// File.
        file: u32,
        /// Where in the file.
        offset: u64,
        /// The bytes.
        data: Vec<u8>,
    },
    /// The replica of range `range` on node `node` ingests the `files` files of the backup at
    /// mark `at`.
    Ingest {
        /// Range.
        range: GroupId,
        /// The replica's node.
        node: NodeId,
        /// How many files.
        files: u32,
        /// The backup's mark.
        at: Hlc,
    },
    /// The catalog of the backup, encoded as `RestoreCatalog` carries it.
    Finish {
        /// Catalog and index definitions.
        catalog: Vec<u8>,
        /// Whether the backup's [`SECURITY_PARAMETERS`](teseladb_meta::command::SECURITY_PARAMETERS)
        /// are set too ([`SECURITY_PARAMETERS_FIELD`]); without it the cluster keeps its own.
        security_parameters: bool,
    },
}

/// The field of a restore's `finish` that asks to set the backup's audit, HTTP and MCP
/// parameters too (025 lane R47), and the option of `teseladb admin restore` that sends it:
/// `--security-parameters restore` (`keep`, the default, leaves the cluster's own).
pub const SECURITY_PARAMETERS_FIELD: &str = "securityParameters";
/// The field of a restore's answer with the parameters of the backup the cluster kept its own of.
pub const KEPT_PARAMETERS: &str = "keptParameters";

fn mark_text(h: Hlc) -> String {
    let (t, i) = to_timestamp(h);
    format!("{t}.{i}")
}

/// The mark of `--at` (`seconds.increment` of a timestamp; `now` is the caller's).
pub(crate) fn parse_mark(text: &str) -> Result<Hlc, String> {
    let bad = || format!("not a mark: {text} (seconds.increment of a timestamp, or now)");
    let (t, i) = text.split_once(['.', ',']).ok_or_else(bad)?;
    Ok(from_timestamp((t.parse().map_err(|_| bad())?, i.parse().map_err(|_| bad())?)))
}

fn int(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Int32(n) => Some(i64::from(*n)),
        Value::Int64(n) => Some(*n),
        Value::Double(f) if f.fract() == 0.0 => Some(*f as i64),
        _ => None,
    }
}

fn binary(v: Option<&Value>) -> Option<Vec<u8>> {
    match v? {
        Value::Binary { bytes, .. } => Some(bytes.clone()),
        _ => None,
    }
}

fn timestamp(v: Option<&Value>) -> Option<Hlc> {
    match v? {
        Value::Timestamp { time, increment } => Some(from_timestamp((*time, *increment))),
        _ => None,
    }
}

fn body(req: &HttpRequest) -> Result<Document, AdminError> {
    teseladb_rest::media::decode(&req.body, teseladb_rest::media::Format::Relaxed)
        .map_err(|e| AdminError::bad(format!("the body is not an Extended JSON document: {e:?}")))
}

/// The field of the manifest, and of a restore's `prepare`, with the column pieces the backup's
/// files may carry (025 FR-056, FR-058), as `Pieces::bits`; absent when none.
pub const COLUMNS: &str = "columns";

/// The [`COLUMNS`] of a `prepare`'s body: 0 without a body or without the field.
fn prepare_columns(req: &HttpRequest) -> Result<u8, AdminError> {
    if req.body.is_empty() {
        return Ok(0);
    }
    let d = body(req)?;
    match d.get(COLUMNS) {
        None => Ok(0),
        v => int(v)
            .and_then(|n| u8::try_from(n).ok())
            .ok_or_else(|| AdminError::bad(format!("{COLUMNS}: a number from 0 to 255"))),
    }
}

/// The operation of a request under [`BACKUP`] or [`RESTORE`]: `POST /admin/backup?at=`,
/// `GET /admin/backup/<range>/<file>?at=&offset=`, `POST /admin/restore/prepare`,
/// `POST /admin/restore/<range>/<node>/<file>?offset=` with `{data}`,
/// `POST /admin/restore/<range>/<node>/ingest` with `{files, at}` and
/// `POST /admin/restore/finish` with `{catalog, securityParameters}`. `None`: no such route.
pub fn parse(req: &HttpRequest) -> Option<Result<Op, AdminError>> {
    let post = req.method == Method::Post;
    let range = |s: &str| {
        s.parse::<u64>().map(GroupId).map_err(|_| AdminError::bad(format!("not a range: {s}")))
    };
    let number = |name: &str| -> Result<u64, AdminError> {
        req.param(name)
            .unwrap_or("0")
            .parse()
            .map_err(|_| AdminError::bad(format!("{name}: a number")))
    };
    let path = req.path.as_str();
    if path == BACKUP && post {
        return Some(match req.param("at") {
            None | Some("now") => Ok(Op::Start(None)),
            Some(t) => parse_mark(t).map(|h| Op::Start(Some(h))).map_err(AdminError::bad),
        });
    }
    if let Some(rest) = path.strip_prefix(BACKUP).and_then(|r| r.strip_prefix('/')) {
        let (r, file) = rest.split_once('/')?;
        return Some((|| {
            let at = parse_mark(req.param("at").unwrap_or_default()).map_err(AdminError::bad)?;
            let file =
                u32::try_from(file.parse::<u64>().map_err(|_| AdminError::bad("not a file"))?)
                    .map_err(|_| AdminError::bad("not a file"))?;
            Ok(Op::Fetch { range: range(r)?, at, file, offset: number("offset")? })
        })());
    }
    let rest = path.strip_prefix(RESTORE).and_then(|r| r.strip_prefix('/'))?;
    if !post {
        return None;
    }
    if rest == "prepare" {
        return Some(prepare_columns(req).map(|columns| Op::Prepare { columns }));
    }
    if rest == "finish" {
        return Some(body(req).and_then(|d| {
            let catalog =
                binary(d.get("catalog")).ok_or_else(|| AdminError::bad("catalog: binary data"))?;
            let security_parameters = match d.get(SECURITY_PARAMETERS_FIELD) {
                None | Some(Value::Boolean(false)) => false,
                Some(Value::Boolean(true)) => true,
                Some(_) => {
                    return Err(AdminError::bad(format!("{SECURITY_PARAMETERS_FIELD}: bool")));
                }
            };
            Ok(Op::Finish { catalog, security_parameters })
        }));
    }
    let (r, rest) = rest.split_once('/')?;
    let (n, what) = rest.split_once('/')?;
    Some((|| {
        let range = range(r)?;
        let node = NodeId(n.parse().map_err(|_| AdminError::bad(format!("not a node: {n}")))?);
        let d = body(req)?;
        if what == "ingest" {
            let files = int(d.get("files")).and_then(|n| u32::try_from(n).ok());
            let files = files.ok_or_else(|| AdminError::bad("files: a number"))?;
            let at = timestamp(d.get("at")).ok_or_else(|| AdminError::bad("at: a timestamp"))?;
            return Ok(Op::Ingest { range, node, files, at });
        }
        let file =
            what.parse::<u32>().map_err(|_| AdminError::bad(format!("not a file: {what}")))?;
        let data = binary(d.get("data")).ok_or_else(|| AdminError::bad("data: binary data"))?;
        Ok(Op::Piece { range, node, file, offset: number("offset")?, data })
    })())
}

/// The answer of the port to a request under [`BACKUP`] or [`RESTORE`], if it is one of theirs.
pub fn route(req: &HttpRequest, run: impl FnOnce(Op) -> Answer) -> Option<HttpResponse> {
    let op = parse(req)?;
    Some(crate::admin::json(op.and_then(run)))
}

/// The ranges of the node's table a backup copies, with the core of each.
fn data_ranges(a: &NodeAdmin) -> Vec<teseladb_router::table::RouteEntry> {
    a.handle
        .routes
        .entries()
        .into_iter()
        .filter(|e| {
            let (s, en) = source::backed_up(&e.start, &e.end);
            s < en
        })
        .collect()
}

/// The nodes a restore of range `entry` sends its files to (007 FR-021): every replica of Group
/// 0's descriptor `desc` of it, learners too, since a replica the routing table does not list as a
/// voter yet would otherwise keep the range as it was before the restore.
fn restore_nodes(
    entry: &teseladb_router::table::RouteEntry,
    desc: Option<&teseladb_meta::group0::RangeDesc>,
) -> Vec<NodeId> {
    match desc.filter(|d| d.group == entry.group) {
        Some(d) => d.replicas.iter().map(|(n, _)| *n).collect(),
        None => entry.voters.clone(),
    }
}

/// A request of a backup for range `range`'s leader (`node` `None`), or of a restore for its
/// replica on `node`, through the core of this node that holds the range or forwards it.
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

/// The `RestoreCatalog` of a backup's catalog and index definitions, with its tenants and
/// security state when it has them (007 FR-037).
fn restore_catalog(bytes: &[u8]) -> Result<Group0Command, AdminError> {
    let mut d = Decoder::new(bytes);
    let read = teseladb_meta::command::decode_restore(&mut d).and_then(|r| d.finish().map(|()| r));
    let (catalog, indexes, mut security) =
        read.map_err(|e| AdminError::bad(format!("the backup's catalog does not read: {e:?}")))?;
    if let Some(s) = security.as_mut() {
        s.parameters = checked_parameters(&s.parameters)?;
    }
    Ok(Group0Command::RestoreCatalog {
        catalog: Box::new(catalog),
        indexes: Box::new(indexes),
        security: security.map(Box::new),
    })
}

/// The backup's cluster parameters, each checked as the command that sets it checks it and
/// written as that command stores it (025 lane R47): a changed backup file that names a setting
/// a backup does not carry, or a value the command refuses, is refused before anything changes,
/// so the restore can be run again with a good backup.
fn checked_parameters(
    given: &std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
) -> Result<std::collections::BTreeMap<Vec<u8>, Vec<u8>>, AdminError> {
    let prefix = teseladb_meta::command::CLUSTER_PARAMETER_PREFIX;
    given
        .iter()
        .map(|(key, value)| {
            let name = key
                .strip_prefix(prefix)
                .and_then(|n| std::str::from_utf8(n).ok())
                .ok_or_else(|| {
                    AdminError::bad(format!(
                        "the backup carries a setting that is not a cluster parameter ({})",
                        hex(key)
                    ))
                })?;
            let checked = teseladb_wire::commands::parameters::restored_value(name, value)
                .map_err(|why| {
                    AdminError::bad(format!("the backup's cluster parameters are refused: {why}"))
                })?;
            Ok((key.clone(), checked))
        })
        .collect()
}

/// The text of an error that has no other.
fn debug_text(e: impl std::fmt::Debug) -> String {
    format!("{e:?}")
}

/// Runs `op` on node `a`.
pub fn run_op(a: &NodeAdmin, op: Op, caller: Option<&teseladb_auth::users::UserName>) -> Answer {
    match op {
        Op::Start(at) => {
            let Some(view) = a.ask(0, NodeMsg::View).filter(|v| v.bootstrapped) else {
                return Err(AdminError::unavailable("Group 0 did not answer"));
            };
            // A backup at a given mark takes the catalog of that mark; one of now, the current.
            let catalog = dumped(a.ask(0, |tx| NodeMsg::Catalog(CatalogReq::Dump(at), tx)))?;
            let now = Hlc { physical: crate::clock::wall_ms(), logical: 0 };
            let at = at.unwrap_or_else(|| a.handle.clock.0.peek().max(now));
            let (time, increment) = to_timestamp(at);
            let ranges: Vec<Value> = data_ranges(a)
                .into_iter()
                .map(|e| {
                    let (s, en) = source::backed_up(&e.start, &e.end);
                    Value::Document(
                        Document::new()
                            .with(
                                "range",
                                Value::Int64(i64::try_from(e.group.0).unwrap_or(i64::MAX)),
                            )
                            .with("start", Value::Binary { subtype: 0, bytes: s })
                            .with("end", Value::Binary { subtype: 0, bytes: en }),
                    )
                })
                .collect();
            let live_catalog = a.catalog()?;
            let note = archive_note(live_catalog.as_ref());
            let mut manifest = Document::new()
                .with("format", FORMAT)
                .with("clusterId", Value::Binary { subtype: 4, bytes: view.cluster_id.to_vec() })
                .with("at", Value::Timestamp { time, increment })
                .with("catalog", Value::Binary { subtype: 0, bytes: catalog })
                .with("ranges", Value::Array(ranges));
            if let Some(note) = note {
                manifest.push(ARCHIVE_NOTE, note);
            }
            // The ranges' files go whole: a restore checks that its nodes read their pieces.
            let pieces = crate::node_versions::backup_pieces(&settings(a)?).bits();
            if pieces != 0 {
                manifest.push(COLUMNS, i32::from(pieces));
            }
            Ok(manifest)
        }
        Op::Fetch { range, at, file, offset } => {
            match remote(a, (range, None), RemoteReq::BackupFetch { at, file, offset })? {
                RemoteReply::Piece { ready, sizes, data } => {
                    let sizes: Vec<Value> = sizes
                        .into_iter()
                        .map(|s| Value::Int64(i64::try_from(s).unwrap_or(i64::MAX)))
                        .collect();
                    Ok(Document::new()
                        .with("ready", ready)
                        .with("sizes", Value::Array(sizes))
                        .with("data", Value::Binary { subtype: 0, bytes: data }))
                }
                other => Err(AdminError::unavailable(format!("unexpected answer {other:?}"))),
            }
        }
        Op::Prepare { columns } => {
            no_collections(a)?;
            reads_columns(a, columns)?;
            // A node that has just started may not know its data range yet.
            let until = Instant::now() + crate::admin::CORE_WAIT;
            let mut ranges = data_ranges(a);
            while ranges.is_empty() && Instant::now() < until {
                teseladb_io::engine::wait::sleep(PAUSE);
                ranges = data_ranges(a);
            }
            let [only] = ranges.as_slice() else {
                return Err(AdminError::bad(format!(
                    "the cluster has {} data ranges, and a restore needs an empty cluster with one",
                    ranges.len()
                )));
            };
            let view = a.ask(0, NodeMsg::View);
            let desc = view.as_ref().and_then(|v| v.data_range.as_ref());
            let nodes: Vec<Value> = restore_nodes(only, desc).into_iter().map(node_value).collect();
            Ok(Document::new()
                .with("range", Value::Int64(i64::try_from(only.group.0).unwrap_or(i64::MAX)))
                .with("nodes", Value::Array(nodes)))
        }
        Op::Piece { range, node, file, offset, data } => {
            remote(a, (range, Some(node)), RemoteReq::RestorePiece { file, offset, data })?;
            Ok(Document::new().with("ok", 1.0))
        }
        Op::Ingest { range, node, files, at } => {
            // The replica clears what a restore cut before this one left in its range, which
            // only a cluster without collections may lose.
            no_collections(a)?;
            // The node's clock passes the backup's mark: the frames it sends carry it to the
            // range's replicas, so every read after the restore sees the data.
            a.handle.clock.0.update(at);
            match remote(a, (range, Some(node)), RemoteReq::RestoreIngest { files })? {
                RemoteReply::Restored { done } => Ok(Document::new().with("done", done)),
                other => Err(AdminError::unavailable(format!("unexpected answer {other:?}"))),
            }
        }
        Op::Finish { catalog, security_parameters } => {
            let mut cmd = restore_catalog(&catalog)?;
            let kept = keep_security_parameters(&mut cmd, security_parameters);
            // `setClusterParameter` takes `auditConfig` only where runtime audit configuration is
            // on (013 FR-031); a restore asked to set it takes it on the same terms.
            if carries_parameter(&cmd, teseladb_wire::commands::audit::AUDIT_CONFIG) {
                let shared: &teseladb_wire::commands::Shared = &a.handle.sessions;
                teseladb_wire::commands::audit::runtime_enabled(shared).map_err(|e| {
                    AdminError::bad(format!("the backup sets auditConfig: {}", e.errmsg))
                })?;
            }
            let archive = matches!(
                &cmd,
                Group0Command::RestoreCatalog { catalog, .. }
                    if teseladb_meta::group0::restores_archive(catalog)
            );
            let before = crate::backend::parameters_of(&settings(a)?);
            let events = restore_audit(&cmd, &before, &kept);
            // The only `InvalidOptions` a restore gets is the archive's (Group 0's `restore`).
            a.group0(cmd).map_err(|e| match archive && e.message.contains("InvalidOptions") {
                true => AdminError::bad(format!("{RESTORE_NEEDS_ARCHIVE_URL} ({})", e.message)),
                false => e,
            })?;
            // Written now, under the audit filter of before the restore: an `auditConfig` it set
            // applies later (each node's refresh), so it cannot hide the restore itself. They
            // name the port's caller, the user of its client certificate.
            let shared: &teseladb_wire::commands::Shared = &a.handle.sessions;
            let client = teseladb_wire::commands::audit::admin_client(caller);
            let now = crate::clock::wall_ms();
            teseladb_wire::commands::audit::record_for(shared, &client, now, events, 0);
            let kept = kept.into_iter().map(Value::String).collect();
            Ok(Document::new().with("ok", 1.0).with(KEPT_PARAMETERS, Value::Array(kept)))
        }
    }
}

/// What Group 0's copy `sm` answers to a backup's dump at mark `at` (`None`: now): its catalog,
/// index definitions, tenants, users, roles and API keys, archive keys and cluster parameters,
/// as `RestoreCatalog` carries them. At a mark, the catalog and the users, roles and API keys
/// are those of that mark (007 FR-021, 025 lane R47); refused when the history of either no
/// longer reaches it: `InvalidOptions` for the catalog's, `SecurityConflict` for the users'
/// ([`dumped`] gives each its message). Never the users of now with the catalog of then.
pub(crate) fn dump(sm: &teseladb_meta::group0::Group0Sm, at: Option<Hlc>) -> CatalogAnswer {
    use teseladb_meta::group0::Group0Error;
    let (catalog, indexes, users) = match at {
        None => ((*sm.catalog).clone(), sm.indexes.clone(), sm.security.clone()),
        Some(at) => {
            let Ok((catalog, indexes)) =
                teseladb_meta::ddl_log::catalog_at(&sm.catalog, &sm.indexes, &sm.ddl, at)
            else {
                return CatalogAnswer::Refused(Group0Error::InvalidOptions);
            };
            let Ok(users) =
                teseladb_meta::security_log::security_at(&sm.security, &sm.security_log, at)
            else {
                return CatalogAnswer::Refused(Group0Error::SecurityConflict);
            };
            (catalog, indexes, users)
        }
    };
    // The tenants and the security state go with the catalog (007 FR-037).
    let security = teseladb_meta::command::RestoredSecurity {
        tenants: (*sm.tenants).clone(),
        security: users,
        // The archive keys in their shared form (025 FR-066, FR-068).
        archive_keys: sm.archive_keys.shared_only(),
        // The cluster parameters (decision of 30-11-2026).
        parameters: teseladb_meta::command::restorable_parameters(&sm.settings),
    };
    let mut e = teseladb_types::Encoder::new();
    teseladb_meta::command::encode_restore(&mut e, &catalog, &indexes, Some(&security));
    CatalogAnswer::Dump(e.finish())
}

/// The bytes of a dump's answer, or what the backup answers: [`SECURITY_BELOW_HISTORY`] or
/// [`CATALOG_BELOW_HISTORY`] for a mark the history of the users or of the catalog no longer
/// reaches.
fn dumped(answer: Option<CatalogAnswer>) -> Result<Vec<u8>, AdminError> {
    use teseladb_meta::group0::Group0Error;
    match answer {
        Some(CatalogAnswer::Dump(d)) => Ok(d),
        Some(CatalogAnswer::Refused(Group0Error::SecurityConflict)) => {
            Err(AdminError::bad(SECURITY_BELOW_HISTORY))
        }
        Some(CatalogAnswer::Refused(_)) => Err(AdminError::bad(CATALOG_BELOW_HISTORY)),
        _ => Err(AdminError::unavailable("the catalog did not answer")),
    }
}

/// Takes the backup's [`SECURITY_PARAMETERS`](teseladb_meta::command::SECURITY_PARAMETERS) out
/// of restore `cmd` unless `restore_them` (025 lane R47): what the cluster records in its audit
/// log and what its HTTP port and MCP let in stay the cluster's own unless the restore asks for
/// the backup's. The names left out, in order.
fn keep_security_parameters(cmd: &mut Group0Command, restore_them: bool) -> Vec<String> {
    let Group0Command::RestoreCatalog { security: Some(s), .. } = cmd else { return Vec::new() };
    if restore_them {
        return Vec::new();
    }
    let prefix = teseladb_meta::command::CLUSTER_PARAMETER_PREFIX;
    let mut kept = Vec::new();
    for name in teseladb_meta::command::SECURITY_PARAMETERS {
        if s.parameters.remove(&[prefix, name.as_bytes()].concat()).is_some() {
            kept.push(name.to_owned());
        }
    }
    kept
}

/// What a restore writes to the node's audit log (025 lane R47), as the commands it stands for
/// write it: an `applicationMessage` that says what the restore replaced (collections, tenants,
/// users, roles and API keys) and which parameters it set and which it kept, then, for each
/// cluster parameter it sets, `setClusterParameter` with the cluster's value before (`before`,
/// by name) and the backup's, as `setClusterParameter` writes them.
fn restore_audit(
    cmd: &Group0Command,
    before: &std::collections::BTreeMap<String, Vec<u8>>,
    kept: &[String],
) -> Vec<(teseladb_auth::audit::AuditType, Document)> {
    use teseladb_auth::audit::AuditType;
    let Group0Command::RestoreCatalog { catalog, security, .. } = cmd else { return Vec::new() };
    let prefix = teseladb_meta::command::CLUSTER_PARAMETER_PREFIX;
    let set: std::collections::BTreeMap<String, Vec<u8>> = security
        .iter()
        .flat_map(|s| s.parameters.iter())
        .filter_map(|(k, v)| {
            let name = std::str::from_utf8(k.strip_prefix(prefix)?).ok()?;
            Some((name.to_owned(), v.clone()))
        })
        .collect();
    let names: Vec<&str> = set.keys().map(String::as_str).collect();
    let mut msg = format!(
        "restore: a backup's catalog with {} collections installed",
        catalog.collections.len()
    );
    if security.is_some() {
        msg.push_str("; tenants, users, roles and API keys replaced by the backup's");
    }
    let _ = write!(msg, "; cluster parameters set: [{}]", names.join(", "));
    let _ = write!(msg, "; kept: [{}]", kept.join(", "));
    let mut events = vec![(AuditType::ApplicationMessage, Document::new().with("msg", msg))];
    let mut after = before.clone();
    after.extend(set.iter().map(|(k, v)| (k.clone(), v.clone())));
    for name in names {
        let p = Document::new()
            .with("originalClusterServerParameter", shown_parameter(name, before))
            .with("updatedClusterServerParameter", shown_parameter(name, &after));
        events.push((AuditType::SetClusterParameter, p));
    }
    events
}

/// Cluster parameter `name` of `all` as `getClusterParameter` shows it, or as stored for the
/// internal ones it does not show; `null` when it is not set.
fn shown_parameter(name: &str, all: &std::collections::BTreeMap<String, Vec<u8>>) -> Value {
    if let Some(d) = teseladb_wire::commands::parameters::shown_value(name, all) {
        return Value::Document(d);
    }
    all.get(name)
        .and_then(|b| RawDoc::from_bytes(b).ok())
        .map_or(Value::Null, |r| Value::Document(Document::from(r)))
}

/// Whether restore `cmd` sets cluster parameter `name`.
fn carries_parameter(cmd: &Group0Command, name: &str) -> bool {
    let key = [teseladb_meta::command::CLUSTER_PARAMETER_PREFIX, name.as_bytes()].concat();
    matches!(cmd, Group0Command::RestoreCatalog { security: Some(s), .. } if s.parameters.contains_key(&key))
}

/// Group 0's settings, as this node's copy holds them.
fn settings(a: &NodeAdmin) -> Result<std::collections::BTreeMap<Vec<u8>, Vec<u8>>, AdminError> {
    match a.ask(0, |tx| NodeMsg::Catalog(CatalogReq::Settings, tx)) {
        Some(CatalogAnswer::Settings(all)) => Ok(all),
        _ => Err(AdminError::unavailable("Group 0 did not answer")),
    }
}

/// `BadValue` unless every node that is not removed reads the column pieces `columns` (as
/// `Pieces::bits`) of a backup's files (025 FR-056): a restore ingests the files as they are,
/// and a node of a version before a piece would not read them.
fn reads_columns(a: &NodeAdmin, columns: u8) -> Result<(), AdminError> {
    if columns == 0 {
        return Ok(());
    }
    let Some(carried) = teseladb_keys::columns::Pieces::from_bits(columns) else {
        return Err(AdminError::bad(format!(
            "the backup's files carry column pieces this node does not know ({columns})"
        )));
    };
    let Some(view) = a.ask(0, NodeMsg::View).filter(|v| v.bootstrapped) else {
        return Err(AdminError::unavailable("Group 0 did not answer"));
    };
    let read = crate::node_versions::pieces_read_by(view.node_states.clone(), &settings(a)?);
    match read.intersect(carried) == carried {
        true => Ok(()),
        false => Err(AdminError::bad(
            "the backup's files carry column pieces that some node of the cluster does not \
             read: restore it once every node runs the version that reads them",
        )),
    }
}

/// `BadValue` unless the cluster has no collections, the only one a restore goes into.
fn no_collections(a: &NodeAdmin) -> Result<(), AdminError> {
    match a.catalog()?.collections.is_empty() {
        true => Ok(()),
        false => Err(AdminError::bad(
            "the cluster is not empty: it has collections, and a restore needs an empty cluster",
        )),
    }
}

/// The CLI's side: `backup` writes the backup of the node's cluster into `out`.
pub struct Cli<'a> {
    /// What to call the node with.
    pub call: &'a dyn Fn(Method, &str, &[u8]) -> Result<Document, String>,
    /// How long it waits for an export or an ingestion ([`WAIT`]).
    pub wait: Duration,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn sizes_of(d: &Document) -> Vec<u64> {
    match d.get("sizes") {
        Some(Value::Array(a)) => {
            a.iter().filter_map(|v| int(Some(v))).filter_map(|n| u64::try_from(n).ok()).collect()
        }
        _ => Vec::new(),
    }
}

impl Cli<'_> {
    fn post(&self, target: &str, body: &Document) -> Result<Document, String> {
        let body = teseladb_rest::media::encode(body, teseladb_rest::media::Format::Relaxed)
            .map_err(debug_text)?;
        (self.call)(Method::Post, target, &body)
    }

    /// Writes the backup at `at` (`None`: now) into `out`; the manifest's document.
    pub fn backup(&self, at: Option<&str>, out: &Path) -> Result<Document, String> {
        let target = match at {
            None | Some("now") => BACKUP.to_owned(),
            Some(t) => format!("{BACKUP}?at={}", mark_text(parse_mark(t)?)),
        };
        let mut manifest = (self.call)(Method::Post, &target, b"")?;
        let at = timestamp(manifest.get("at")).ok_or("the node's answer has no mark")?;
        let Some(Value::Array(ranges)) = manifest.get("ranges").cloned() else {
            return Err("the node's answer has no ranges".to_owned());
        };
        let mut with_files = Vec::new();
        for r in ranges {
            let Value::Document(mut r) = r else { continue };
            let range = int(r.get("range")).ok_or("a range without its number")?;
            let files = self.fetch_range(range, at, out)?;
            r.insert("files", Value::Array(files));
            with_files.push(Value::Document(r));
        }
        manifest.insert("ranges", Value::Array(with_files));
        let bytes = manifest.to_bytes().map_err(debug_text)?;
        std::fs::write(out.join(MANIFEST), bytes).map_err(|e| format!("{MANIFEST}: {e}"))?;
        Ok(manifest)
    }

    /// Fetches every file of range `range` at `at` into `out/ranges/<range>/`.
    fn fetch_range(&self, range: i64, at: Hlc, out: &Path) -> Result<Vec<Value>, String> {
        let dir = PathBuf::from("ranges").join(range.to_string());
        std::fs::create_dir_all(out.join(&dir)).map_err(|e| format!("{}: {e}", dir.display()))?;
        let piece = |file: usize, offset: u64| {
            let t = format!("{BACKUP}/{range}/{file}?at={}&offset={offset}", mark_text(at));
            (self.call)(Method::Get, &t, b"")
        };
        // The first piece waits for the export.
        let until = Instant::now() + self.wait;
        let first = loop {
            let d = piece(0, 0)?;
            if d.get("ready") == Some(&Value::Boolean(true)) {
                break d;
            }
            if Instant::now() >= until {
                return Err(format!("range {range} did not export its data in time"));
            }
            std::thread::sleep(PAUSE);
        };
        let sizes = sizes_of(&first);
        let mut files = Vec::new();
        let mut next = Some(first);
        for (n, size) in sizes.iter().enumerate() {
            let name = dir.join(format!("{n:06}.sst"));
            let mut bytes = Vec::new();
            while (bytes.len() as u64) < *size {
                let d = match next.take() {
                    Some(d) => d,
                    None => piece(n, bytes.len() as u64)?,
                };
                let data = binary(d.get("data")).ok_or("a piece without data")?;
                if data.is_empty() {
                    return Err(format!("range {range} sent an empty piece"));
                }
                bytes.extend_from_slice(&data);
            }
            std::fs::write(out.join(&name), &bytes)
                .map_err(|e| format!("{}: {e}", name.display()))?;
            files.push(Value::Document(
                Document::new()
                    .with("name", name.to_string_lossy().into_owned())
                    .with("size", Value::Int64(i64::try_from(bytes.len()).unwrap_or(i64::MAX)))
                    .with("sha256", hex(&teseladb_hash::sha256(&bytes))),
            ));
        }
        Ok(files)
    }

    /// Restores the backup in `from` into the node's cluster, which must be empty, keeping the
    /// cluster's own audit, HTTP and MCP parameters.
    pub fn restore(&self, from: &Path) -> Result<(), String> {
        self.restore_with(from, false).map(|_| ())
    }

    /// Restores the backup in `from` into the node's cluster, which must be empty, with its
    /// audit, HTTP and MCP parameters too when `security_parameters` (025 lane R47); the names
    /// of those the cluster kept its own of.
    pub fn restore_with(
        &self,
        from: &Path,
        security_parameters: bool,
    ) -> Result<Vec<String>, String> {
        let bytes = std::fs::read(from.join(MANIFEST)).map_err(|e| format!("{MANIFEST}: {e}"))?;
        let raw =
            RawDoc::from_bytes(&bytes).map_err(|e| format!("{MANIFEST} does not read: {e:?}"))?;
        let manifest = Document::from(raw);
        if int(manifest.get("format")) != Some(i64::from(FORMAT)) {
            return Err(format!("{MANIFEST}: not a backup of format {FORMAT}"));
        }
        let at = manifest.get("at").cloned().ok_or("the manifest has no mark")?;
        let catalog = binary(manifest.get("catalog")).ok_or("the manifest has no catalog")?;
        // Every file is checked before anything changes.
        let mut files = Vec::new();
        let Some(Value::Array(ranges)) = manifest.get("ranges") else {
            return Err("the manifest has no ranges".to_owned());
        };
        for r in ranges {
            let Value::Document(r) = r else { continue };
            let Some(Value::Array(list)) = r.get("files") else { continue };
            for f in list {
                let Value::Document(f) = f else { continue };
                let Some(Value::String(name)) = f.get("name") else {
                    return Err("a file of the manifest has no name".to_owned());
                };
                let data = std::fs::read(from.join(name)).map_err(|e| format!("{name}: {e}"))?;
                let sum = hex(&teseladb_hash::sha256(&data));
                if f.get("sha256") != Some(&Value::String(sum)) {
                    return Err(format!("{name}: its SHA-256 is not the manifest's"));
                }
                files.push(data);
            }
        }
        // The column pieces the files may carry, which every node of the cluster must read.
        let mut prepare = Document::new();
        if let Some(columns) = manifest.get(COLUMNS) {
            prepare.push(COLUMNS, columns.clone());
        }
        let prepared = self.post(&format!("{RESTORE}/prepare"), &prepare)?;
        let range = int(prepared.get("range")).ok_or("the node named no range")?;
        let nodes: Vec<i64> = match prepared.get("nodes") {
            Some(Value::Array(a)) => a.iter().filter_map(|v| int(Some(v))).collect(),
            _ => Vec::new(),
        };
        // A backup of no data leaves nothing to ingest.
        if !files.is_empty() {
            for node in &nodes {
                self.load((range, *node), &files, &at)?;
            }
        }
        let finish = Document::new()
            .with("catalog", Value::Binary { subtype: 0, bytes: catalog })
            .with(SECURITY_PARAMETERS_FIELD, security_parameters);
        let done = self.post(&format!("{RESTORE}/finish"), &finish)?;
        Ok(match done.get(KEPT_PARAMETERS) {
            Some(Value::Array(names)) => names
                .iter()
                .filter_map(|n| match n {
                    Value::String(s) => Some(s.clone()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        })
    }

    /// Sends the files to the replica of `range` on `node` and has them ingested, from the first
    /// piece again while [`Cli::wait`] lasts if a step fails: a replica just added may not have
    /// opened the range yet, and one whose core started again lost the pieces it had.
    fn load(&self, (range, node): (i64, i64), files: &[Vec<u8>], at: &Value) -> Result<(), String> {
        let until = Instant::now() + self.wait;
        loop {
            match self.load_once((range, node), files, at, until) {
                Err(_) if Instant::now() < until => std::thread::sleep(PAUSE),
                done => return done,
            }
        }
    }

    fn load_once(
        &self,
        (range, node): (i64, i64),
        files: &[Vec<u8>],
        at: &Value,
        until: Instant,
    ) -> Result<(), String> {
        for (n, data) in files.iter().enumerate() {
            let mut offset = 0;
            // An empty file still sends its one piece, so that the replica knows it.
            loop {
                let end = (offset + RESTORE_PIECE).min(data.len());
                let piece = Document::new()
                    .with("data", Value::Binary { subtype: 0, bytes: data[offset..end].to_vec() });
                self.post(&format!("{RESTORE}/{range}/{node}/{n}?offset={offset}"), &piece)?;
                offset = end;
                if offset >= data.len() {
                    break;
                }
            }
        }
        let count = i64::try_from(files.len()).unwrap_or(i64::MAX);
        let ingest = Document::new().with("files", Value::Int64(count)).with("at", at.clone());
        loop {
            let d = self.post(&format!("{RESTORE}/{range}/{node}/ingest"), &ingest)?;
            if d.get("done") == Some(&Value::Boolean(true)) {
                return Ok(());
            }
            if Instant::now() >= until {
                return Err(format!(
                    "the replica of range {range} on node {node} did not ingest the files in time"
                ));
            }
            std::thread::sleep(PAUSE);
        }
    }
}

/// What `backup` says when it ends: the line of the text form and the document of
/// `--format json`, `{at, out}`.
fn backed_up(at: Option<&Value>, dir: &Path) -> (String, Document) {
    let text = format!(
        "backup at {} in {}",
        at.map_or_else(String::new, teseladb_wire::commands::display),
        dir.display()
    );
    let doc = Document::new()
        .with("at", at.cloned().unwrap_or(Value::Null))
        .with("out", dir.display().to_string());
    (text, doc)
}

/// What `restore` says when it ends, keeping the cluster's own `kept` parameters: the lines of
/// the text form and the document of `--format json`, `{from, keptParameters}`.
fn restored(dir: &Path, kept: &[String]) -> (String, Document) {
    let mut text = format!("restored from {}", dir.display());
    if !kept.is_empty() {
        let _ = write!(
            text,
            "\nkept this cluster's {} (--security-parameters restore sets the backup's)",
            kept.join(", ")
        );
    }
    let names = kept.iter().map(|n| Value::String(n.clone())).collect();
    let doc = Document::new()
        .with("from", dir.display().to_string())
        .with(KEPT_PARAMETERS, Value::Array(names));
    (text, doc)
}

/// The text form, or with `json` the document as relaxed Extended JSON, as `--format json`
/// prints every other answer (contract `admin-cli.md`).
fn shown(json: bool, text: String, doc: &Document) -> Result<String, String> {
    if !json {
        return Ok(text);
    }
    let bytes = teseladb_rest::media::encode(doc, teseladb_rest::media::Format::Relaxed)
        .map_err(debug_text)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Runs `backup` (`Ok(out)`) or `restore` (`Err(from)`) of `teseladb admin` against the node's
/// port, with the mark of `--at`; the exit code: 0 correct, 1 error.
pub fn run(
    o: &AdminOpts,
    what: Result<&Path, &Path>,
    (at, security_parameters): (Option<&str>, bool),
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let tls = match o.tls.client() {
        Ok(t) => t,
        Err(e) => {
            let _ = writeln!(err, "teseladb admin: {e}");
            return 1;
        }
    };
    let call = |method: Method, target: &str, body: &[u8]| -> Result<Document, String> {
        let (status, answer) =
            crate::admin_http::request_with(&o.node, tls.clone(), method, target, body)
                .map_err(|e| format!("cannot reach {}: {e}", o.node))?;
        let doc = teseladb_rest::media::decode(&answer, teseladb_rest::media::Format::Relaxed)
            .map_err(|e| format!("the node's answer does not read: {e:?}"))?;
        match (status, doc.get("error")) {
            (200, _) => Ok(doc),
            (_, Some(Value::String(m))) => Err(m.clone()),
            _ => Err(format!("HTTP {status}")),
        }
    };
    let cli = Cli { call: &call, wait: WAIT };
    let done = match what {
        Ok(dir) => std::fs::create_dir_all(dir)
            .map_err(|e| format!("{}: {e}", dir.display()))
            .and_then(|()| cli.backup(at, dir))
            .map(|m| backed_up(m.get("at"), dir)),
        Err(dir) => cli.restore_with(dir, security_parameters).map(|kept| restored(dir, &kept)),
    };
    match done.and_then(|(text, doc)| shown(o.json, text, &doc)) {
        Ok(text) => {
            let _ = writeln!(out, "{text}");
            0
        }
        Err(e) => {
            let _ = writeln!(err, "teseladb admin: {e}");
            1
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn a_restore_goes_to_every_replica_of_the_range_learners_too() {
        use teseladb_meta::group0::{RangeDesc, ReplicaRole};
        let roles = [(1, ReplicaRole::Voter), (2, ReplicaRole::Learner), (3, ReplicaRole::Voter)];
        let desc = RangeDesc {
            group: GroupId(1),
            start: Vec::new(),
            end: Vec::new(),
            core: 0,
            replicas: roles.iter().map(|(n, r)| (NodeId(*n), *r)).collect(),
            replica_epoch: 1,
            generation: 1,
            leader_hint: None,
            leader_term: 0,
            pending_split: None,
            settling: true,
            moved_ms: 0,
        };
        let entry = teseladb_router::table::RouteEntry::from_desc(&desc);
        assert_eq!(restore_nodes(&entry, Some(&desc)), vec![NodeId(1), NodeId(2), NodeId(3)]);
        // Another range's descriptor, or none: the routing table's voters.
        let other = RangeDesc { group: GroupId(9), ..desc.clone() };
        assert_eq!(restore_nodes(&entry, Some(&other)), vec![NodeId(1), NodeId(3)]);
        assert_eq!(restore_nodes(&entry, None), vec![NodeId(1), NodeId(3)]);
    }

    fn req(method: Method, target: &str, body: Document) -> HttpRequest {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let query = query
            .split('&')
            .filter(|q| !q.is_empty())
            .map(|q| {
                let (k, v) = q.split_once('=').unwrap_or((q, ""));
                (k.to_owned(), v.to_owned())
            })
            .collect();
        let body =
            teseladb_rest::media::encode(&body, teseladb_rest::media::Format::Relaxed).unwrap();
        HttpRequest { method, path: path.to_owned(), query, body }
    }

    fn op(method: Method, target: &str, body: Document) -> Option<Result<Op, AdminError>> {
        parse(&req(method, target, body))
    }

    fn bin(b: &[u8]) -> Value {
        Value::Binary { subtype: 0, bytes: b.to_vec() }
    }

    const MARK: Hlc = Hlc { physical: 1_700_000_000_123, logical: 4 };

    #[test]
    fn each_route_reads_its_operation() {
        let none = Document::new;
        assert_eq!(op(Method::Post, BACKUP, none()), Some(Ok(Op::Start(None))));
        assert_eq!(op(Method::Post, "/admin/backup?at=now", none()), Some(Ok(Op::Start(None))));
        let at = mark_text(MARK);
        let start = op(Method::Post, &format!("/admin/backup?at={at}"), none());
        assert_eq!(start, Some(Ok(Op::Start(Some(MARK)))));
        let fetch = op(Method::Get, &format!("/admin/backup/7/2?at={at}&offset=9"), none());
        assert_eq!(fetch, Some(Ok(Op::Fetch { range: GroupId(7), at: MARK, file: 2, offset: 9 })));
        let prepare = op(Method::Post, "/admin/restore/prepare", none());
        assert_eq!(prepare, Some(Ok(Op::Prepare { columns: 0 })));
        // The column pieces of a backup's manifest (025 FR-056).
        let prepare = op(Method::Post, "/admin/restore/prepare", none().with(COLUMNS, 15));
        assert_eq!(prepare, Some(Ok(Op::Prepare { columns: 15 })));
        let wrong = op(Method::Post, "/admin/restore/prepare", none().with(COLUMNS, 300));
        assert!(matches!(wrong, Some(Err(_))), "{wrong:?}");
        let finish = op(Method::Post, "/admin/restore/finish", none().with("catalog", bin(&[1])));
        assert_eq!(finish, Some(Ok(Op::Finish { catalog: vec![1], security_parameters: false })));
        // 025 lane R47: the backup's audit, HTTP and MCP parameters only when asked for.
        let asked = none().with("catalog", bin(&[1])).with(SECURITY_PARAMETERS_FIELD, true);
        let finish = op(Method::Post, "/admin/restore/finish", asked);
        assert_eq!(finish, Some(Ok(Op::Finish { catalog: vec![1], security_parameters: true })));
        let odd = none().with("catalog", bin(&[1])).with(SECURITY_PARAMETERS_FIELD, 1);
        assert!(matches!(op(Method::Post, "/admin/restore/finish", odd), Some(Err(_))));
        let piece =
            op(Method::Post, "/admin/restore/7/2/3?offset=5", none().with("data", bin(&[9])));
        let want =
            Op::Piece { range: GroupId(7), node: NodeId(2), file: 3, offset: 5, data: vec![9] };
        assert_eq!(piece, Some(Ok(want)));
        let (t, i) = to_timestamp(MARK);
        let ingest = none().with("files", 4).with("at", Value::Timestamp { time: t, increment: i });
        let want = Op::Ingest { range: GroupId(7), node: NodeId(2), files: 4, at: MARK };
        assert_eq!(op(Method::Post, "/admin/restore/7/2/ingest", ingest), Some(Ok(want)));
    }

    #[test]
    fn what_is_not_a_route_of_theirs_goes_elsewhere_and_bad_values_are_refused() {
        let none = Document::new;
        // Not theirs.
        assert_eq!(op(Method::Get, "/admin/ranges", none()), None);
        assert_eq!(op(Method::Get, BACKUP, none()), None);
        assert_eq!(op(Method::Get, "/admin/restore/prepare", none()), None);
        assert_eq!(op(Method::Post, "/admin/restore/7", none()), None);
        assert_eq!(op(Method::Post, "/admin/restore/7/2", none()), None);
        assert_eq!(op(Method::Get, "/admin/backup/7", none()), None);
        let bad = |m: Method, t: &str, b: Document| matches!(op(m, t, b), Some(Err(_)));
        assert!(bad(Method::Post, "/admin/backup?at=x", none()));
        assert!(bad(Method::Post, "/admin/backup?at=1.x", none()));
        assert!(bad(Method::Post, "/admin/backup?at=x.1", none()));
        assert!(bad(Method::Get, "/admin/backup/x/0?at=1.1", none()));
        assert!(bad(Method::Get, "/admin/backup/7/x?at=1.1", none()));
        assert!(bad(Method::Get, "/admin/backup/7/99999999999?at=1.1", none()));
        assert!(bad(Method::Get, "/admin/backup/7/0", none()));
        assert!(bad(Method::Get, "/admin/backup/7/0?at=1.1&offset=x", none()));
        assert!(bad(Method::Post, "/admin/restore/finish", none()));
        let mut broken = req(Method::Post, "/admin/restore/finish", none());
        broken.body = b"{".to_vec();
        assert!(matches!(parse(&broken), Some(Err(_))));
        let data = || none().with("data", bin(&[1]));
        assert!(bad(Method::Post, "/admin/restore/x/2/0", data()));
        assert!(bad(Method::Post, "/admin/restore/7/x/0", data()));
        assert!(bad(Method::Post, "/admin/restore/7/2/x", data()));
        assert!(bad(Method::Post, "/admin/restore/7/2/0", none()));
        assert!(bad(Method::Post, "/admin/restore/7/2/ingest", none().with("files", 1)));
        assert!(bad(Method::Post, "/admin/restore/7/2/ingest", none().with("files", "a")));
        let mut broken = req(Method::Post, "/admin/restore/7/2/0", none());
        broken.body = b"[".to_vec();
        assert!(matches!(parse(&broken), Some(Err(_))));
        // The answer of a route of theirs.
        let r = route(&req(Method::Post, BACKUP, none()), |_| Ok(none().with("ok", 1)));
        assert_eq!(r.map(|r| r.status), Some(200));
        let r = route(&req(Method::Post, "/admin/backup?at=x", none()), |_| Ok(none()));
        assert_eq!(r.map(|r| r.status), Some(400));
        assert!(route(&req(Method::Get, "/admin/nodes", none()), |_| Ok(none())).is_none());
    }

    #[test]
    fn a_backup_notes_that_the_archives_objects_stay_in_the_store() {
        use teseladb_meta::archive::{ArchiveState, ManifestEntry};
        let mut catalog = teseladb_meta::catalog::Catalog::default();
        assert!(archive_note(&catalog).is_none(), "a backup without archive is as before");
        catalog.archive.insert(7, ArchiveState::default());
        assert!(archive_note(&catalog).is_none(), "a rule without objects has nothing to note");
        let entries: BTreeMap<u64, ManifestEntry> = (1..=3)
            .map(|id| (id, ManifestEntry { id, object: format!("o/{id}"), ..Default::default() }))
            .collect();
        catalog.archive.insert(8, ArchiveState { entries, ..ArchiveState::default() });
        let note = archive_note(&catalog).expect("a note");
        assert_eq!(note.get("collections"), Some(&Value::Int64(1)));
        assert_eq!(note.get("objects"), Some(&Value::Int64(3)));
        assert_eq!(note.get("note"), Some(&Value::from(ARCHIVE_NOTE_TEXT)));
    }

    #[test]
    fn a_backups_catalog_reads_or_is_refused() {
        let mut e = teseladb_types::Encoder::new();
        teseladb_meta::catalog::Catalog::default().encode(&mut e);
        teseladb_meta::indexes::Indexes::default().encode(&mut e);
        assert!(matches!(restore_catalog(&e.finish()), Ok(Group0Command::RestoreCatalog { .. })));
        assert!(restore_catalog(&[9]).unwrap_err().message.contains("does not read"));
        assert_eq!(debug_text(1), "1");
    }

    fn empty_catalog() -> (teseladb_meta::catalog::Catalog, teseladb_meta::indexes::Indexes) {
        Default::default()
    }

    /// The catalog of a backup whose security carries `parameters`, by name.
    fn catalog_with(parameters: &[(&str, Vec<u8>)]) -> Vec<u8> {
        use teseladb_meta::command::{CLUSTER_PARAMETER_PREFIX, RestoredSecurity, encode_restore};
        let mut security = RestoredSecurity::default();
        for (name, value) in parameters {
            let key = [CLUSTER_PARAMETER_PREFIX, name.as_bytes()].concat();
            security.parameters.insert(key, value.clone());
        }
        let mut e = teseladb_types::Encoder::new();
        let (catalog, indexes) = empty_catalog();
        encode_restore(&mut e, &catalog, &indexes, Some(&security));
        e.finish()
    }

    fn timed(fields: Document) -> Vec<u8> {
        let time = Value::Timestamp { time: 1_700_000_000, increment: 1 };
        let mut d = Document::new().with("clusterParameterTime", time);
        for (k, v) in fields.iter() {
            d.push(k, v.clone());
        }
        d.to_bytes().unwrap()
    }

    /// 025 lane R47: a restore checks every cluster parameter of the backup as the command that
    /// sets it does, before Group 0 sees any of it; a changed backup file is refused whole.
    #[test]
    fn a_restore_refuses_a_backup_whose_cluster_parameters_the_commands_would_refuse() {
        let good = timed(Document::new().with("seconds", 600_i64));
        let parameters = |cmd: Group0Command| match cmd {
            Group0Command::RestoreCatalog { security: Some(s), .. } => s.parameters,
            other => panic!("{other:?}"),
        };
        let cmd = restore_catalog(&catalog_with(&[("teselaHistoryRetention", good.clone())]));
        let restored = parameters(cmd.expect("a good backup"));
        assert_eq!(restored.values().collect::<Vec<_>>(), vec![&good]);
        let refused = [
            ("teselaHistoryRetention", b"garbage".to_vec()),
            ("teselaHistoryRetention", timed(Document::new().with("seconds", -1_i64))),
            ("querySettings", Document::new().with("entries", 1).to_bytes().unwrap()),
            ("fsyncLock", Document::new().with("value", 1_i64).to_bytes().unwrap()),
            ("someFutureParameter", good.clone()),
        ];
        for (name, value) in refused {
            let e = restore_catalog(&catalog_with(&[
                ("teselaHistoryRetention", good.clone()),
                (name, value),
            ]))
            .unwrap_err();
            assert_eq!(e.status, 400, "{name}");
            assert!(e.message.contains("cluster parameters are refused"), "{name}: {}", e.message);
        }
        // A key outside the cluster parameters' prefix.
        let mut forged = teseladb_meta::command::RestoredSecurity::default();
        forged.parameters.insert(b"nodeVersions.1".to_vec(), good);
        let mut e = teseladb_types::Encoder::new();
        let (catalog, indexes) = empty_catalog();
        teseladb_meta::command::encode_restore(&mut e, &catalog, &indexes, Some(&forged));
        let err = restore_catalog(&e.finish()).unwrap_err();
        assert!(err.message.contains("not a cluster parameter"), "{}", err.message);
    }

    /// 025 lane R47: a backup at a mark the history of the users, roles and API keys no longer
    /// reaches (here, a restore replaced them after it) is refused with its own message, never
    /// given the users of now; one the catalog's history no longer reaches with the catalog's; a
    /// mark both reach, and now, dump the catalog with the users of that mark.
    #[test]
    fn a_backup_at_a_mark_the_security_history_does_not_reach_is_refused() {
        use teseladb_meta::command::{NodeAddrs, RestoredSecurity};
        use teseladb_meta::group0::{Group0Result, Group0Sm};
        use teseladb_meta::security::{Expect, Principal, SecurityOp};
        use teseladb_multiraft::{ApplyCtx, StateMachine};
        let mark = |index: u64| Hlc { physical: 1_000 + index, logical: 0 };
        let run = |sm: &mut Group0Sm, cmd: &Group0Command| {
            let index = sm.applied_index() + 1;
            let ctx = ApplyCtx { group: GroupId(0), index, term: 1, ts: mark(index) };
            sm.apply(&cmd.encode(), &ctx).unwrap()
        };
        let mut sm = Group0Sm::default();
        let boot = Group0Command::Bootstrap {
            cluster_id: [7; 16],
            first_node: NodeAddrs { name: b"n1".to_vec(), cores: 2, ..NodeAddrs::default() },
            cert_fingerprint: [0; 32],
        };
        run(&mut sm, &boot);
        let user = Document::new()
            .with("_id", "admin.ann")
            .with("user", "ann")
            .with("db", "admin")
            .to_bytes()
            .unwrap();
        let add = SecurityOp::put(Principal::User, Expect::Absent, user).unwrap();
        assert_eq!(run(&mut sm, &Group0Command::Security(vec![add])), Group0Result::Ok);
        let with_ann = mark(sm.applied_index());
        let restore = Group0Command::RestoreCatalog {
            catalog: Box::new(Default::default()),
            indexes: Box::new(Default::default()),
            security: Some(Box::new(RestoredSecurity::default())),
        };
        assert_eq!(run(&mut sm, &restore), Group0Result::Ok);
        let restored = mark(sm.applied_index());

        // Before the restore: the users' history does not reach it.
        let refused = dumped(Some(dump(&sm, Some(with_ann)))).unwrap_err();
        assert_eq!(refused.status, 400);
        assert_eq!(refused.message, SECURITY_BELOW_HISTORY);
        // At the restore's mark and now: a dump with the users of then (none).
        for at in [Some(restored), None] {
            let bytes = dumped(Some(dump(&sm, at))).expect("a dump");
            let Group0Command::RestoreCatalog { security: Some(s), .. } =
                restore_catalog(&bytes).unwrap()
            else {
                panic!("no security");
            };
            assert!(s.security.users.is_empty(), "{at:?}");
        }
        // The catalog's history no longer reaching the mark gives the catalog's message.
        sm.ddl.floor = mark(sm.applied_index() + 5);
        let refused = dumped(Some(dump(&sm, Some(restored)))).unwrap_err();
        assert_eq!(refused.message, CATALOG_BELOW_HISTORY);
        // No answer at all.
        assert_eq!(dumped(None).unwrap_err().status, AdminError::unavailable("").status);
    }

    /// 025 lane R47: the audit filter and what the HTTP port and MCP let in stay the cluster's
    /// own unless the restore asks for the backup's; the answer names what was kept.
    #[test]
    fn a_restore_keeps_the_clusters_audit_http_and_mcp_parameters_unless_asked() {
        let audit = timed(
            Document::new()
                .with("filter", Document::new().with("atype", "none"))
                .with("auditAuthorizationSuccess", false),
        );
        let mcp = timed(Document::new().with("readOnly", false).with("allowDestructive", true));
        let history = timed(Document::new().with("seconds", 600_i64));
        let bytes = catalog_with(&[
            ("auditConfig", audit),
            ("mcpOptions", mcp),
            ("teselaHistoryRetention", history),
        ]);
        let names = |cmd: &Group0Command| -> Vec<String> {
            match cmd {
                Group0Command::RestoreCatalog { security: Some(s), .. } => {
                    s.parameters.keys().map(|k| String::from_utf8_lossy(k).into_owned()).collect()
                }
                other => panic!("{other:?}"),
            }
        };
        let mut kept_by_default = restore_catalog(&bytes).unwrap();
        let kept = keep_security_parameters(&mut kept_by_default, false);
        assert_eq!(kept, vec!["auditConfig".to_owned(), "mcpOptions".to_owned()]);
        assert_eq!(names(&kept_by_default), vec!["clusterParameter.teselaHistoryRetention"]);
        assert!(!carries_parameter(&kept_by_default, "auditConfig"));

        let mut asked = restore_catalog(&bytes).unwrap();
        assert!(keep_security_parameters(&mut asked, true).is_empty());
        assert_eq!(names(&asked).len(), 3);
        assert!(carries_parameter(&asked, "auditConfig"));
    }

    /// 025 lane R47: a restore goes to the audit log with what it replaced, the parameters it set
    /// with their values before and after, as `setClusterParameter` writes them, and those kept.
    #[test]
    fn a_restore_is_audited_with_the_parameters_it_changed() {
        use teseladb_auth::audit::AuditType;
        let history = timed(Document::new().with("seconds", 600_i64));
        let rw = Document::new()
            .with("defaultReadConcern", Document::new().with("level", "majority"))
            .to_bytes()
            .unwrap();
        let bytes = catalog_with(&[
            ("teselaHistoryRetention", history.clone()),
            ("ReadWriteConcernDefaults", rw),
        ]);
        let cmd = restore_catalog(&bytes).unwrap();
        let mut before = BTreeMap::new();
        before.insert(
            "teselaHistoryRetention".to_owned(),
            timed(Document::new().with("seconds", 60_i64)),
        );
        let events = restore_audit(&cmd, &before, &["auditConfig".to_owned()]);
        let types: Vec<AuditType> = events.iter().map(|(t, _)| *t).collect();
        assert_eq!(
            types,
            vec![
                AuditType::ApplicationMessage,
                AuditType::SetClusterParameter,
                AuditType::SetClusterParameter
            ]
        );
        let Some(Value::String(msg)) = events[0].1.get("msg") else { panic!("{events:?}") };
        assert!(msg.contains("users, roles and API keys replaced"), "{msg}");
        assert!(msg.contains("set: [ReadWriteConcernDefaults, teselaHistoryRetention]"), "{msg}");
        assert!(msg.contains("kept: [auditConfig]"), "{msg}");
        let field = |i: usize, side: &str, f: &str| match events[i].1.get(side) {
            Some(Value::Document(d)) => d.get(f).cloned(),
            other => panic!("{other:?}"),
        };
        // Internal parameters as stored; none before.
        assert_eq!(events[1].1.get("originalClusterServerParameter"), Some(&Value::Null));
        assert!(field(1, "updatedClusterServerParameter", "defaultReadConcern").is_some());
        // setClusterParameter's own form, with its _id.
        let id = Some(Value::from("teselaHistoryRetention"));
        assert_eq!(field(2, "originalClusterServerParameter", "_id"), id);
        assert_eq!(field(2, "originalClusterServerParameter", "seconds"), Some(Value::Int64(60)));
        assert_eq!(field(2, "updatedClusterServerParameter", "seconds"), Some(Value::Int64(600)));
    }

    #[test]
    fn the_cli_asks_for_the_security_parameters_only_with_its_option_and_reports_what_was_kept() {
        let dir = Dir::new("security");
        let node = FakeNode::new(vec![b"ab".to_vec()]);
        let finished = RefCell::new(Vec::new());
        let call = |m: Method, t: &str, b: &[u8]| {
            if t.ends_with("/finish") {
                let d = teseladb_rest::media::decode(b, teseladb_rest::media::Format::Relaxed);
                finished.borrow_mut().push(d.unwrap().get(SECURITY_PARAMETERS_FIELD).cloned());
            }
            node.call(m, t, b)
        };
        let c = cli(&call);
        c.backup(None, &dir.0).unwrap();
        *node.asked.borrow_mut() = 0;
        assert_eq!(c.restore_with(&dir.0, false).unwrap(), vec!["auditConfig".to_owned()]);
        *node.asked.borrow_mut() = 0;
        assert!(c.restore_with(&dir.0, true).unwrap().is_empty());
        assert_eq!(
            *finished.borrow(),
            vec![Some(Value::Boolean(false)), Some(Value::Boolean(true))]
        );
        let words = |w: &[&str]| -> Vec<String> { w.iter().map(|s| (*s).to_owned()).collect() };
        let parsed = crate::admin::parse(&words(&[
            "restore",
            "--from",
            "x",
            "--security-parameters",
            "restore",
        ]));
        assert!(matches!(
            parsed.map(|o| o.action),
            Ok(crate::admin::AdminAction::Restore { security_parameters: true, .. })
        ));
        let wrong = crate::admin::parse(&words(&[
            "restore",
            "--from",
            "x",
            "--security-parameters",
            "yes",
        ]));
        assert!(wrong.is_err());
    }

    #[test]
    fn the_cli_reports_a_node_it_cannot_reach_and_a_folder_it_cannot_make() {
        // Its exchanges run on an engine of its own, in its turn.
        let _engine = crate::outbound::test_engine::scoped();
        let dir = Dir::new("cli");
        let file = dir.0.join("plain");
        std::fs::write(&file, b"").unwrap();
        let words = |w: &[&str]| -> Vec<String> { w.iter().map(|s| (*s).to_owned()).collect() };
        let run_it = |w: &[&str]| {
            let o = crate::admin::parse(&words(w)).unwrap();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = crate::admin::run(&o, &mut out, &mut err);
            (code, String::from_utf8(err).unwrap())
        };
        let out = dir.0.join("out");
        let (code, err) =
            run_it(&["--node", "127.0.0.1:1", "backup", "--out", out.to_str().unwrap()]);
        assert_eq!(code, 1);
        assert!(err.contains("cannot reach"), "{err}");
        let inside = file.join("x");
        let (code, err) =
            run_it(&["--node", "127.0.0.1:1", "backup", "--out", inside.to_str().unwrap()]);
        assert_eq!(code, 1);
        assert!(err.contains("plain"), "{err}");
        let (code, err) =
            run_it(&["--node", "127.0.0.1:1", "restore", "--from", out.to_str().unwrap()]);
        assert_eq!(code, 1);
        assert!(err.contains(MANIFEST), "{err}");
        let creds = [
            "--node",
            "127.0.0.1:1",
            "--tlsCertificateKeyFile",
            "/nonexistent.pem",
            "--tlsCAFile",
            "/nonexistent.pem",
            "restore",
            "--from",
            "x",
        ];
        let (code, _) = run_it(&creds);
        assert_eq!(code, 1);
        // A file of the backup that cannot be written.
        let node = FakeNode::new(vec![b"ab".to_vec()]);
        let call = |m: Method, t: &str, b: &[u8]| node.call(m, t, b);
        let blocked = dir.0.join("blocked");
        std::fs::create_dir_all(blocked.join("ranges/5/000000.sst")).unwrap();
        assert!(cli(&call).backup(None, &blocked).unwrap_err().contains("000000.sst"));
    }

    #[test]
    fn backup_and_restore_answer_in_json_with_format_json() {
        let at = Value::Timestamp { time: 12, increment: 3 };
        let (text, doc) = backed_up(Some(&at), Path::new("/b"));
        let line = shown(false, text, &doc).unwrap();
        assert!(line.starts_with("backup at ") && line.ends_with(" in /b"), "{line}");
        let json = shown(true, String::new(), &doc).unwrap();
        let back =
            teseladb_rest::media::decode(json.as_bytes(), teseladb_rest::media::Format::Relaxed)
                .unwrap();
        assert_eq!(back.get("at"), Some(&at));
        assert_eq!(back.get("out"), Some(&Value::from("/b")));
        let kept = vec!["auditConfig".to_owned()];
        let (text, doc) = restored(Path::new("/b"), &kept);
        assert!(
            text.ends_with(
                "kept this cluster's auditConfig (--security-parameters restore sets the backup's)"
            ),
            "{text}"
        );
        let json = shown(true, text, &doc).unwrap();
        let back =
            teseladb_rest::media::decode(json.as_bytes(), teseladb_rest::media::Format::Relaxed)
                .unwrap();
        assert_eq!(back.get("from"), Some(&Value::from("/b")));
        assert_eq!(
            back.get(KEPT_PARAMETERS),
            Some(&Value::Array(vec![Value::from("auditConfig")]))
        );
        let (text, _) = restored(Path::new("/b"), &[]);
        assert_eq!(text, "restored from /b");
    }

    #[test]
    fn values_read_as_numbers_binaries_and_marks() {
        assert_eq!(int(Some(&Value::Int32(3))), Some(3));
        assert_eq!(int(Some(&Value::Int64(4))), Some(4));
        assert_eq!(int(Some(&Value::Double(5.0))), Some(5));
        assert_eq!(int(Some(&Value::Double(5.5))), None);
        assert_eq!(int(Some(&Value::Null)), None);
        assert_eq!(int(None), None);
        assert_eq!(binary(Some(&Value::Null)), None);
        assert_eq!(timestamp(Some(&Value::Null)), None);
        assert_eq!(parse_mark(&mark_text(MARK)), Ok(MARK));
        assert_eq!(parse_mark("1,2"), Ok(from_timestamp((1, 2))));
        let d = Document::new().with("sizes", Value::Array(vec![Value::Int64(3), Value::Null]));
        assert_eq!(sizes_of(&d), vec![3]);
        assert_eq!(sizes_of(&Document::new()), Vec::<u64>::new());
        assert_eq!(hex(&[0, 255]), "00ff");
        assert_eq!(node_value(NodeId(3)), Value::Int64(3));
    }

    /// A node that answers the CLI from what it keeps: one range with `files`, each piece at most
    /// `piece` bytes; the export is ready from the `ready`-th question.
    struct FakeNode {
        files: Vec<Vec<u8>>,
        piece: usize,
        ready: usize,
        asked: RefCell<usize>,
        received: RefCell<BTreeMap<(i64, u32), Vec<u8>>>,
        log: RefCell<Vec<String>>,
        fail: Option<&'static str>,
    }

    impl FakeNode {
        fn new(files: Vec<Vec<u8>>) -> FakeNode {
            FakeNode {
                files,
                piece: 3,
                ready: 2,
                asked: RefCell::new(0),
                received: RefCell::new(BTreeMap::new()),
                log: RefCell::new(Vec::new()),
                fail: None,
            }
        }

        fn call(&self, method: Method, target: &str, body: &[u8]) -> Result<Document, String> {
            self.log.borrow_mut().push(target.to_owned());
            if self.fail.is_some_and(|f| target.starts_with(f)) {
                return Err(format!("refused {target}"));
            }
            let doc = match body.is_empty() {
                true => Document::new(),
                false => teseladb_rest::media::decode(body, teseladb_rest::media::Format::Relaxed)
                    .map_err(|e| format!("{e:?}"))?,
            };
            let r = req(method, target, Document::new());
            let r = HttpRequest { body: body.to_vec(), ..r };
            let (t, i) = to_timestamp(MARK);
            let answer = match parse(&r).expect("a route").map_err(|e| e.message)? {
                Op::Start(_) => Document::new()
                    .with("format", FORMAT)
                    .with("at", Value::Timestamp { time: t, increment: i })
                    .with("catalog", bin(&[1, 2]))
                    .with(
                        "ranges",
                        Value::Array(vec![Value::Document(
                            Document::new().with("range", 5).with("start", bin(&[1])),
                        )]),
                    ),
                Op::Fetch { file, offset, .. } => {
                    *self.asked.borrow_mut() += 1;
                    if *self.asked.borrow() < self.ready {
                        return Ok(Document::new().with("ready", false));
                    }
                    let sizes: Vec<Value> =
                        self.files.iter().map(|f| Value::Int64(f.len() as i64)).collect();
                    let f = self.files.get(file as usize).cloned().unwrap_or_default();
                    let from = (offset as usize).min(f.len());
                    let to = (from + self.piece).min(f.len());
                    Document::new()
                        .with("ready", true)
                        .with("sizes", Value::Array(sizes))
                        .with("data", bin(&f[from..to]))
                }
                Op::Prepare { columns } => Document::new()
                    .with("columns", i32::from(columns))
                    .with("range", 5)
                    .with("nodes", Value::Array(vec![Value::Int64(1), Value::Int64(2)])),
                Op::Piece { node, file, offset, data, .. } => {
                    let mut rec = self.received.borrow_mut();
                    let buf = rec.entry((node.0 as i64, file)).or_default();
                    assert_eq!(buf.len() as u64, offset);
                    buf.extend_from_slice(&data);
                    Document::new().with("ok", 1)
                }
                Op::Ingest { .. } => {
                    *self.asked.borrow_mut() += 1;
                    Document::new().with("done", (*self.asked.borrow()).is_multiple_of(2))
                }
                Op::Finish { catalog, security_parameters } => {
                    assert_eq!(catalog, vec![1, 2]);
                    let kept = match security_parameters {
                        true => Vec::new(),
                        false => vec![Value::from("auditConfig")],
                    };
                    Document::new().with("ok", 1).with(KEPT_PARAMETERS, Value::Array(kept))
                }
            };
            let _ = doc;
            Ok(answer)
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

    fn cli<'a>(call: &'a dyn Fn(Method, &str, &[u8]) -> Result<Document, String>) -> Cli<'a> {
        Cli { call, wait: Duration::from_secs(5) }
    }

    #[test]
    fn a_backup_writes_each_file_and_the_manifest_and_a_restore_sends_them_to_every_replica() {
        let dir = Dir::new("round");
        let node = FakeNode::new(vec![b"abcdefgh".to_vec(), b"xy".to_vec()]);
        let call = |m: Method, t: &str, b: &[u8]| node.call(m, t, b);
        let c = cli(&call);
        let manifest = c.backup(Some(&mark_text(MARK)), &dir.0).unwrap();
        assert_eq!(timestamp(manifest.get("at")), Some(MARK));
        let first = std::fs::read(dir.0.join("ranges/5/000000.sst")).unwrap();
        assert_eq!(first, b"abcdefgh");
        assert!(node.log.borrow()[0].contains("at="), "the mark goes to the node");
        // The restore sends every file to each replica, then the catalog.
        *node.asked.borrow_mut() = 0;
        c.restore(&dir.0).unwrap();
        let rec = node.received.borrow();
        assert_eq!(rec.get(&(1, 0)).map(Vec::as_slice), Some(&b"abcdefgh"[..]));
        assert_eq!(rec.get(&(2, 1)).map(Vec::as_slice), Some(&b"xy"[..]));
        assert!(node.log.borrow().last().unwrap().ends_with("/finish"));
    }

    /// A replica that lost the pieces (its range opened or moved after they came) answers that no
    /// restore is under way: it gets every piece again and ingests them.
    #[test]
    fn a_replica_that_lost_its_pieces_gets_them_again() {
        let dir = Dir::new("again");
        let node = FakeNode::new(vec![b"abcd".to_vec()]);
        let failed = std::cell::Cell::new(false);
        let call = |m: Method, t: &str, b: &[u8]| {
            if t.ends_with("/2/ingest") && !failed.replace(true) {
                node.received.borrow_mut().remove(&(2, 0));
                return Err("no restore of this range is under way".to_owned());
            }
            node.call(m, t, b)
        };
        let c = cli(&call);
        c.backup(None, &dir.0).unwrap();
        *node.asked.borrow_mut() = 0;
        c.restore(&dir.0).unwrap();
        assert!(failed.get());
        assert_eq!(node.received.borrow().get(&(2, 0)).map(Vec::as_slice), Some(&b"abcd"[..]));
        let pieces = node.log.borrow().iter().filter(|t| t.contains("/5/2/0?offset=")).count();
        assert_eq!(pieces, 2, "{:?}", node.log.borrow());
    }

    /// The manifest's column pieces (025 FR-056) go with the restore's `prepare`, where the node
    /// checks that every node reads them before any file moves; a manifest without them sends
    /// none, as before.
    #[test]
    fn a_restore_asks_the_cluster_to_read_the_column_pieces_of_its_files() {
        let dir = Dir::new("columns");
        let node = FakeNode::new(vec![b"abcd".to_vec()]);
        let prepared = RefCell::new(Vec::new());
        let call = |m: Method, t: &str, b: &[u8]| {
            if t.ends_with("/prepare") {
                prepared.borrow_mut().push(
                    teseladb_rest::media::decode(b, teseladb_rest::media::Format::Relaxed).unwrap(),
                );
            }
            node.call(m, t, b)
        };
        let c = cli(&call);
        let manifest = c.backup(None, &dir.0).unwrap();
        *node.asked.borrow_mut() = 0;
        c.restore(&dir.0).unwrap();
        assert_eq!(prepared.borrow()[0].get(COLUMNS), None);
        let with = manifest.with(COLUMNS, 15);
        std::fs::write(dir.0.join(MANIFEST), with.to_bytes().unwrap()).unwrap();
        *node.asked.borrow_mut() = 0;
        c.restore(&dir.0).unwrap();
        assert_eq!(int(prepared.borrow()[1].get(COLUMNS)), Some(15));
    }

    #[test]
    fn a_restore_sends_a_file_larger_than_a_piece_in_several() {
        let dir = Dir::new("pieces");
        let big: Vec<u8> = (0..RESTORE_PIECE + 5).map(|i| (i % 251) as u8).collect();
        let mut node = FakeNode::new(vec![big.clone()]);
        node.piece = RESTORE_PIECE;
        let call = |m: Method, t: &str, b: &[u8]| node.call(m, t, b);
        let c = cli(&call);
        c.backup(None, &dir.0).unwrap();
        *node.asked.borrow_mut() = 0;
        c.restore(&dir.0).unwrap();
        assert_eq!(node.received.borrow().get(&(1, 0)), Some(&big));
        let pieces = node.log.borrow().iter().filter(|t| t.contains("/5/1/0?offset=")).count();
        assert_eq!(pieces, 2, "{:?}", node.log.borrow());
    }

    #[test]
    fn a_restore_checks_every_file_before_anything_changes() {
        let dir = Dir::new("check");
        let node = FakeNode::new(vec![b"abcd".to_vec()]);
        let call = |m: Method, t: &str, b: &[u8]| node.call(m, t, b);
        let c = cli(&call);
        // No manifest.
        assert!(c.restore(&dir.0).unwrap_err().contains(MANIFEST));
        std::fs::write(dir.0.join(MANIFEST), b"x").unwrap();
        assert!(c.restore(&dir.0).unwrap_err().contains("does not read"));
        let write =
            |d: Document| std::fs::write(dir.0.join(MANIFEST), d.to_bytes().unwrap()).unwrap();
        write(Document::new().with("format", 2));
        assert!(c.restore(&dir.0).unwrap_err().contains("format"));
        write(Document::new().with("format", FORMAT));
        assert!(c.restore(&dir.0).unwrap_err().contains("mark"));
        let (t, i) = to_timestamp(MARK);
        let base = || {
            Document::new()
                .with("format", FORMAT)
                .with("at", Value::Timestamp { time: t, increment: i })
        };
        write(base());
        assert!(c.restore(&dir.0).unwrap_err().contains("catalog"));
        write(base().with("catalog", bin(&[1, 2])));
        assert!(c.restore(&dir.0).unwrap_err().contains("ranges"));
        let file = |f: Document| {
            Value::Array(vec![
                Value::Null,
                Value::Document(Document::new()),
                Value::Document(
                    Document::new()
                        .with("files", Value::Array(vec![Value::Null, Value::Document(f)])),
                ),
            ])
        };
        write(base().with("catalog", bin(&[1, 2])).with("ranges", file(Document::new())));
        assert!(c.restore(&dir.0).unwrap_err().contains("no name"));
        let named = || Document::new().with("name", "f.sst");
        write(base().with("catalog", bin(&[1, 2])).with("ranges", file(named())));
        assert!(c.restore(&dir.0).unwrap_err().contains("f.sst"));
        std::fs::write(dir.0.join("f.sst"), b"abcd").unwrap();
        write(
            base().with("catalog", bin(&[1, 2])).with("ranges", file(named().with("sha256", "00"))),
        );
        assert!(c.restore(&dir.0).unwrap_err().contains("SHA-256"));
        assert!(node.log.borrow().is_empty(), "nothing reached the node");
        // A backup of no data restores the catalog alone.
        write(base().with("catalog", bin(&[1, 2])).with("ranges", Value::Array(vec![])));
        c.restore(&dir.0).unwrap();
        assert_eq!(node.log.borrow().len(), 2, "{:?}", node.log.borrow());
    }

    #[test]
    fn the_cli_reports_what_the_node_refuses_or_never_finishes() {
        let dir = Dir::new("refused");
        // The node's answers lack what the backup needs.
        let empty = |_: Method, _: &str, _: &[u8]| Ok(Document::new());
        assert!(cli(&empty).backup(None, &dir.0).unwrap_err().contains("mark"));
        let (t, i) = to_timestamp(MARK);
        let at = Document::new().with("at", Value::Timestamp { time: t, increment: i });
        let no_ranges = |_: Method, _: &str, _: &[u8]| Ok(at.clone());
        assert!(cli(&no_ranges).backup(None, &dir.0).unwrap_err().contains("ranges"));
        assert!(cli(&no_ranges).backup(Some("x"), &dir.0).unwrap_err().contains("mark"));
        let ranges = |v: Value| at.clone().with("ranges", Value::Array(vec![Value::Null, v]));
        let nameless = |_: Method, _: &str, _: &[u8]| Ok(ranges(Value::Document(Document::new())));
        assert!(cli(&nameless).backup(None, &dir.0).unwrap_err().contains("number"));
        // An export that is never ready, a piece without data, an empty piece.
        let mut node = FakeNode::new(vec![b"ab".to_vec()]);
        node.ready = usize::MAX;
        let call = |m: Method, t: &str, b: &[u8]| node.call(m, t, b);
        let c = Cli { call: &call, wait: Duration::ZERO };
        assert!(c.backup(None, &dir.0).unwrap_err().contains("in time"));
        let start = |d: Document| {
            move |_: Method, t: &str, _: &[u8]| match t.starts_with("/admin/backup/") {
                true => Ok(d.clone()),
                false => Ok(ranges(Value::Document(Document::new().with("range", 5)))),
            }
        };
        let sizes = Value::Array(vec![Value::Int64(2)]);
        let no_data = start(Document::new().with("ready", true).with("sizes", sizes.clone()));
        assert!(cli(&no_data).backup(None, &dir.0).unwrap_err().contains("without data"));
        let empty_piece =
            start(Document::new().with("ready", true).with("sizes", sizes).with("data", bin(&[])));
        assert!(cli(&empty_piece).backup(None, &dir.0).unwrap_err().contains("empty piece"));
        // Files that cannot be written.
        let file = dir.0.join("plain");
        std::fs::write(&file, b"").unwrap();
        let good = FakeNode::new(vec![b"ab".to_vec()]);
        let call = |m: Method, t: &str, b: &[u8]| good.call(m, t, b);
        assert!(cli(&call).backup(None, &file).is_err());
        // A restore whose node names no range, or whose ingestion never ends.
        let dir2 = Dir::new("refused2");
        let node = FakeNode::new(vec![b"ab".to_vec()]);
        let call = |m: Method, t: &str, b: &[u8]| node.call(m, t, b);
        cli(&call).backup(None, &dir2.0).unwrap();
        let mut stuck = FakeNode::new(vec![b"ab".to_vec()]);
        stuck.fail = Some("/admin/restore/prepare");
        let call = |m: Method, t: &str, b: &[u8]| stuck.call(m, t, b);
        assert!(cli(&call).restore(&dir2.0).unwrap_err().contains("refused"));
        let anon = |m: Method, t: &str, b: &[u8]| match t.ends_with("/prepare") {
            true => Ok(Document::new()),
            false => node.call(m, t, b),
        };
        assert!(cli(&anon).restore(&dir2.0).unwrap_err().contains("no range"));
        let never = |m: Method, t: &str, b: &[u8]| match t.ends_with("/ingest") {
            true => Ok(Document::new().with("done", false)),
            false => node.call(m, t, b),
        };
        let c = Cli { call: &never, wait: Duration::ZERO };
        assert!(c.restore(&dir2.0).unwrap_err().contains("in time"));
        let nodeless = |m: Method, t: &str, b: &[u8]| match t.ends_with("/prepare") {
            true => Ok(Document::new().with("range", 5)),
            false => node.call(m, t, b),
        };
        cli(&nodeless).restore(&dir2.0).unwrap();
    }
}
