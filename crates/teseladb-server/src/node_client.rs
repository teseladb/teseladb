//! What a task of the node asks of its cores without a session of SQL: a change or a read of Group 0, and a request of one
//! range. Each wait parks the engine thread it runs in, so the shard serves its other work meanwhile, and none lasts past the
//! deadline of the client.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::embed_models::EmbedModelsView;
use crate::error::{
    CommandError, INTERNAL_ERROR, MAX_TIME_MS_EXPIRED, NETWORK_INTERFACE_EXCEEDED_TIME_LIMIT,
    NOT_WRITABLE_PRIMARY, from_range,
};
use teseladb_auth::audit::AuditType;
use teseladb_bson::Document;
use teseladb_io::engine::answer::{Sender, channel};
use teseladb_io::engine::{CoreInput, CoreSender, CoreSenders, wait};
use teseladb_meta::archive_keys::ArchiveKeys;
use teseladb_meta::command::Group0Command;
use teseladb_meta::embedding_models::ModelError;
use teseladb_meta::embedding_providers::{KeyUse, SealedSecret};
use teseladb_meta::group0::Group0Error;
use teseladb_range::host::{RangeError, Reply, TxnOp};
use teseladb_types::GroupId;

use crate::authz_lease::DEADLINE_SKEW;
use crate::catalog_ops::{CatalogAnswer, CatalogReq};
use crate::data::{DataReply, DataReq};
use crate::data_wire::{RemoteReply, RemoteReq};
use crate::logic::NodeMsg;
use crate::node_handle::NodeHandle;

/// The longest a request waits for its answer.
pub const REQUEST_DEADLINE: Duration = Duration::from_secs(30);
/// The pause before a request goes again.
pub const RETRY_PAUSE: Duration = Duration::from_millis(20);

/// The events of the audit that a client kept.
pub type Audited = Vec<(AuditType, Document)>;

/// The cores of the node, as one of its tasks sends to them.
#[derive(Debug)]
pub struct NodeClient {
    handle: NodeHandle,
    cores: Vec<CoreSender<NodeMsg>>,
    rng: u64,
    deadline: Duration,
    /// When what the client does it for ends.
    until: Option<Instant>,
    cancel: Option<Arc<AtomicBool>>,
    audited: Audited,
}

impl NodeClient {
    /// A client of the node of `handle`, with `seed` for its random numbers.
    #[must_use]
    pub fn new(handle: NodeHandle, seed: u64) -> NodeClient {
        let cores = handle.senders.iter().map(CoreSenders::sender).collect();
        NodeClient {
            handle,
            cores,
            rng: seed | 1,
            deadline: REQUEST_DEADLINE,
            until: None,
            cancel: None,
            audited: Audited::new(),
        }
    }

    /// The same with `deadline` for each request.
    #[must_use]
    pub fn with_deadline(self, deadline: Duration) -> NodeClient {
        NodeClient { deadline, ..self }
    }

    /// The same, none of whose waits goes past `until`.
    #[must_use]
    pub fn ending_at(self, until: Option<Instant>) -> NodeClient {
        NodeClient { until, ..self }
    }

    /// The same, whose waits end once `flag` is set: a pass of a task that waited its whole deadline for ranges without a
    /// leader kept a node that stops from ending.
    #[must_use]
    pub fn cancelled_by(self, flag: Arc<AtomicBool>) -> NodeClient {
        NodeClient { cancel: Some(flag), ..self }
    }

    /// The node.
    #[must_use]
    pub fn handle(&self) -> &NodeHandle {
        &self.handle
    }

    /// Whether what it does it for was called off.
    #[must_use]
    pub fn cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|c| c.load(Ordering::Acquire))
    }

    /// What calls off what it does it for.
    #[must_use]
    pub fn cancel_flag(&self) -> Option<Arc<AtomicBool>> {
        self.cancel.clone()
    }

    /// When what it does it for ends, if it has a time.
    #[must_use]
    pub fn ends_at(&self) -> Option<Instant> {
        self.until
    }

    /// When a wait that starts now ends.
    #[must_use]
    pub fn wait_until(&self) -> Instant {
        if self.cancelled() {
            return Instant::now();
        }
        let own = Instant::now() + self.deadline;
        self.until.map_or(own, |until| until.min(own))
    }

    /// Another random number.
    pub fn random(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    /// Keeps an event of the audit, for who knows on whose account it was done.
    pub fn audit(&mut self, event: AuditType, param: Document) {
        self.audited.push((event, param));
    }

    /// The events kept since the last time.
    pub fn take_audited(&mut self) -> Audited {
        std::mem::take(&mut self.audited)
    }

    /// Asks a core; `None` when it does not answer in time.
    pub fn ask<T: Send + 'static>(
        &self,
        core: usize,
        message: impl FnOnce(Sender<T>) -> NodeMsg,
        until: Instant,
    ) -> Option<T> {
        let (tx, rx) = channel();
        self.cores.get(core)?.send(CoreInput::App(message(tx))).ok()?;
        rx.recv_deadline(until).ok()
    }

    /// Asks core 0 for something of Group 0 until it gives what `take` looks for.
    fn read<T>(
        &self,
        request: &CatalogReq,
        take: impl Fn(CatalogAnswer) -> Option<T>,
    ) -> Result<T, CommandError> {
        let until = self.wait_until();
        loop {
            let answer = self.ask(0, |tx| NodeMsg::Catalog(request.clone(), tx), until);
            if let Some(found) = answer.and_then(&take) {
                return Ok(found);
            }
            if Instant::now() >= until {
                return Err(self.gave_up(false));
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    /// Why Group 0 did not answer.
    fn gave_up(&self, no_leader: bool) -> CommandError {
        if self.until.is_some_and(|until| Instant::now() >= until) {
            return CommandError::new(MAX_TIME_MS_EXPIRED, "operation exceeded time limit");
        }
        if no_leader {
            return CommandError::new(
                NOT_WRITABLE_PRIMARY,
                "Group 0 has no leader to take the change",
            );
        }
        let text = "the catalog did not answer within the time limit";
        CommandError::new(NETWORK_INTERFACE_EXCEEDED_TIME_LIMIT, text)
    }

    /// Changes Group 0 and waits until the copy of this node has it; what Group 0 refused, if it did.
    ///
    /// # Errors
    ///
    /// Group 0 did not answer in time.
    pub fn change(&self, request: CatalogReq) -> Result<Result<(), Group0Error>, CommandError> {
        let until = self.wait_until();
        let mut no_leader = false;
        loop {
            match self.ask(0, |tx| NodeMsg::Catalog(request.clone(), tx), until) {
                Some(CatalogAnswer::Done(_)) => return Ok(Ok(())),
                Some(CatalogAnswer::Refused(e)) => return Ok(Err(e)),
                Some(CatalogAnswer::Unavailable) => no_leader = true,
                Some(_) => no_leader = false,
                None => {}
            }
            if Instant::now() >= until {
                return Err(self.gave_up(no_leader));
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    /// Runs a command of Group 0 as [`NodeClient::change`] does.
    ///
    /// # Errors
    ///
    /// Group 0 did not answer in time.
    pub fn command(&self, cmd: Group0Command) -> Result<Result<(), Group0Error>, CommandError> {
        self.change(CatalogReq::Security(cmd))
    }

    /// The settings of the cluster, each under its key.
    ///
    /// # Errors
    ///
    /// Group 0 did not answer in time.
    pub fn settings(&self) -> Result<Arc<BTreeMap<Vec<u8>, Vec<u8>>>, CommandError> {
        // Core 0 publishes its copy before it answers any change of it.
        if let Some(all) = self.handle.routes.settings() {
            return Ok(all);
        }
        self.read(&CatalogReq::Settings, |answer| match answer {
            CatalogAnswer::Settings(all) => Some(Arc::new(all)),
            _ => None,
        })
    }

    /// The models of the cluster with their providers, and what each node says of its inference.
    ///
    /// # Errors
    ///
    /// Group 0 did not answer in time.
    pub fn models(&self) -> Result<EmbedModelsView, CommandError> {
        self.read(&CatalogReq::EmbedModels, |answer| match answer {
            CatalogAnswer::EmbedModels(view) => Some(*view),
            _ => None,
        })
    }

    /// Changes the catalog of the models.
    ///
    /// # Errors
    ///
    /// Group 0 did not answer in time, or refused it for something that is not of the models.
    pub fn change_models(
        &self,
        cmd: Group0Command,
    ) -> Result<Result<(), ModelError>, CommandError> {
        match self.command(cmd)? {
            Ok(()) => Ok(Ok(())),
            Err(Group0Error::EmbeddingModel(e)) => Ok(Err(e)),
            Err(other) => Err(refused("the change of the catalog of models", &other)),
        }
    }

    /// The keys of the cluster, wrapped, that seal those of the providers.
    ///
    /// # Errors
    ///
    /// Group 0 did not answer in time.
    pub fn cluster_keys(&self) -> Result<ArchiveKeys, CommandError> {
        let bytes = self.read(&CatalogReq::ArchiveKeys, |answer| match answer {
            CatalogAnswer::Dump(bytes) => Some(bytes),
            _ => None,
        })?;
        ArchiveKeys::from_bytes(&bytes)
            .map_err(|e| CommandError::new(INTERNAL_ERROR, format!("the cluster's keys: {e:?}")))
    }

    /// Seals the key of a provider with that of the cluster.
    ///
    /// # Errors
    ///
    /// The cluster has no key to seal it with, or Group 0 does not answer.
    pub fn seal_provider_key(
        &mut self,
        of: (u32, &str, KeyUse),
        plain: &[u8],
    ) -> Result<SealedSecret, CommandError> {
        let rings = self.handle.routes.provider_keys();
        crate::embed_providers::seal(self, rings.as_ref(), of, plain)
    }

    /// The mark past which nobody has to do what is asked until `until`.
    fn deadline_mark(&self, until: Instant) -> u64 {
        let left = (until.saturating_duration_since(Instant::now()) + DEADLINE_SKEW).as_millis();
        let now = self.handle.clock.0.peek().physical.max(crate::clock::wall_ms());
        now.saturating_add(u64::try_from(left).unwrap_or(u64::MAX))
    }

    /// The request of an operation of a transaction, with the time this client has for it.
    #[must_use]
    pub fn transaction(&self, op: TxnOp) -> RemoteReq {
        RemoteReq::Txn { op, deadline: Some(self.deadline_mark(self.wait_until())) }
    }

    /// Asks the leader of a range, again while it has none or it has too much to do.
    ///
    /// # Errors
    ///
    /// What the range refused, or that it did not answer in time.
    pub fn ask_range(&self, group: GroupId, op: TxnOp) -> Result<RemoteReply, RangeError> {
        let until = self.wait_until();
        let request = RemoteReq::Txn { op, deadline: Some(self.deadline_mark(until)) };
        self.again(
            until,
            || self.handle.routes.entry(group),
            &request,
            |e| matches!(e, RangeError::NotLeader { .. } | RangeError::Overloaded),
        )
    }

    /// [`NodeClient::ask_range`] of several at once, with their answers in the same order.
    pub fn ask_ranges(&self, asks: &[(GroupId, TxnOp)]) -> Vec<Result<RemoteReply, RangeError>> {
        let until = self.wait_until();
        let deadline = Some(self.deadline_mark(until));
        let send = |(group, op): &(GroupId, TxnOp)| {
            let entry = self.handle.routes.entry(*group)?;
            let request = RemoteReq::Txn { op: op.clone(), deadline };
            let (tx, rx) = channel();
            let message = NodeMsg::Data(DataReq::Remote(entry.group, request), tx);
            self.cores.get(usize::from(entry.core))?.send(CoreInput::App(message)).ok()?;
            Some(rx)
        };
        let sent: Vec<_> = asks.iter().map(send).collect();
        let answers = sent.into_iter().zip(asks).map(|(rx, (group, op))| {
            let answer = rx.and_then(|rx| rx.recv_deadline(until).ok());
            match answer {
                Some(Ok(DataReply::Remote(reply))) => Ok(reply),
                Some(Ok(_)) => Err(RangeError::Unavailable),
                Some(Err(RangeError::NotLeader { .. } | RangeError::Overloaded)) => {
                    self.ask_range(*group, op.clone())
                }
                Some(Err(e)) => Err(e),
                None => Err(RangeError::Timeout),
            }
        });
        answers.collect()
    }

    /// Asks the range that has `key` now, again while it moves, has no leader or has too much to do.
    ///
    /// # Errors
    ///
    /// What the range refused, or that it did not answer in time.
    pub fn ask_at(&self, key: &[u8], request: &RemoteReq) -> Result<RemoteReply, RangeError> {
        let until = self.wait_until();
        self.again(
            until,
            || self.handle.routes.lookup(key),
            request,
            |e| {
                matches!(
                    e,
                    RangeError::NotLeader { .. } | RangeError::Overloaded | RangeError::OutOfRange
                )
            },
        )
    }

    fn again(
        &self,
        until: Instant,
        entry: impl Fn() -> Option<teseladb_router::table::RouteEntry>,
        request: &RemoteReq,
        goes_again: impl Fn(&RangeError) -> bool,
    ) -> Result<RemoteReply, RangeError> {
        loop {
            let e = match entry() {
                None => RangeError::OutOfRange,
                Some(entry) => {
                    let message =
                        |tx| NodeMsg::Data(DataReq::Remote(entry.group, request.clone()), tx);
                    match self.ask(usize::from(entry.core), message, until) {
                        Some(Ok(DataReply::Remote(reply))) => return Ok(reply),
                        Some(Ok(_)) => return Err(RangeError::Unavailable),
                        Some(Err(e)) => e,
                        None => RangeError::Timeout,
                    }
                }
            };
            if !goes_again(&e) || Instant::now() >= until {
                return Err(e);
            }
            wait::sleep(RETRY_PAUSE);
        }
    }
}

/// A leader's answer as the coordinator reads it.
pub(crate) fn reply_of(r: RemoteReply) -> Result<Reply, RangeError> {
    match r {
        RemoteReply::Value { ts, value } => Ok(Reply::Value { ts, value }),
        RemoteReply::Intents { ts } => Ok(Reply::Intents { ts }),
        RemoteReply::IntentsApplied { ts } => Ok(Reply::IntentsApplied { ts }),
        RemoteReply::Record(record) => Ok(Reply::Record(record)),
        RemoteReply::SqlRows(reply) => Ok(Reply::Rows(reply)),
        // What `FindIntents` found (the reaper, 008 record GC).
        RemoteReply::Rows(rows) => {
            Ok(Reply::Batch(rows.into_iter().map(|(k, v)| (k, (0, v))).collect()))
        }
        // A backup's, a restore's or a change stream's answer is never one of a transaction's.
        RemoteReply::Piece { .. }
        | RemoteReply::Restored { .. }
        | RemoteReply::Changes { .. }
        | RemoteReply::Live { .. }
        | RemoteReply::Pieces(_)
        | RemoteReply::RowsWorked(_)
        | RemoteReply::RowsChanged(_) => Err(RangeError::Unavailable),
    }
}

/// What Group 0 refused, as an error of the node.
#[must_use]
pub fn refused(what: &str, e: &Group0Error) -> CommandError {
    CommandError::new(INTERNAL_ERROR, format!("Group 0 refused {what}: {e:?}"))
}

/// An error of a range, as one of the node.
#[must_use]
pub fn range_failed(e: &RangeError) -> CommandError {
    from_range(e)
}
