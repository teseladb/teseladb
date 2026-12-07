//! The limits of each tenant on this node (007 FR-032, FR-033): its authenticated connections,
//! its commands per second with a bucket of one second, its commands running at once and its
//! bytes written per second with a bucket like the commands', and what `/metrics` and `GET
//! /admin/tenants/<name>/usage` count of it here. Each node applies the whole limits (D-129).
//! The buckets take the time as an argument, so the rules run in tests without a clock.
//!
//! On the engine (023 FR-019) the counts are each shard's: a shard writes only its own counters
//! and a limit of the whole node adds those of its shards, so no lock is shared between shards.
//! The buckets are one atomic each (the time the bucket is next empty at, as in GCRA), which every
//! shard takes from without a lock. The tenants' table is published like the routing table
//! ([`crate::published`]); a tenant is added to it the first time this node sees it.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use teseladb_meta::tenant_quota::{NodeReading, QuotaRefusal, QuotaWindow, Reading};
use teseladb_meta::tenants::TenantLimits;

use crate::published::Published;

/// The longest a command waits for its token, its slot or its bytes before it fails (FR-032).
pub const MAX_WAIT: Duration = Duration::from_millis(100);

/// What a bucket holds: one second of its rate.
const BUCKET_SPAN: Duration = Duration::from_secs(1);

/// A bucket of `rate` per second that holds one second of them, kept as the instant it will be
/// full again (its "theoretical arrival time"); 0 is a bucket never used, which starts full.
#[derive(Debug, Default)]
pub struct Bucket {
    /// Nanoseconds of the limiter's time at which the bucket is full again.
    full_at: AtomicU64,
}

fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

impl Bucket {
    /// Takes `cost` at `now` from a bucket of `rate` per second: the wait before the command may
    /// run, or `None` if it would wait more than [`MAX_WAIT`]. A full bucket lets a command
    /// bigger than a second's worth through and goes below zero.
    pub fn take(&self, rate: f64, cost: f64, now: Duration) -> Option<Duration> {
        let now_ns = nanos(now);
        let span = nanos(BUCKET_SPAN);
        let cost_ns = nanos(Duration::from_secs_f64(cost / rate));
        let mut seen = self.full_at.load(Ordering::Acquire);
        loop {
            let full = seen <= now_ns;
            let from = seen.max(now_ns);
            let next = from.saturating_add(cost_ns);
            // What the bucket lacks for this command, past the second it holds.
            let wait = if full { 0 } else { next.saturating_sub(span).saturating_sub(now_ns) };
            let wait = Duration::from_nanos(wait);
            if wait > MAX_WAIT {
                return None;
            }
            match self.full_at.compare_exchange_weak(
                seen,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(wait),
                Err(now_seen) => seen = now_seen,
            }
        }
    }

    /// Takes `cost` at `now` from a bucket of `rate` per second whatever it holds: what it lacks
    /// stays owed, and [`Bucket::owed`] says how long until it is paid. The embeddings spend this
    /// way, since their tokens are known only once embedded (026 FR-071).
    pub fn spend(&self, rate: f64, cost: f64, now: Duration) {
        let now_ns = nanos(now);
        let cost_ns = nanos(Duration::from_secs_f64(cost / rate));
        let _ = self.full_at.fetch_update(Ordering::AcqRel, Ordering::Acquire, |seen| {
            Some(seen.max(now_ns).saturating_add(cost_ns))
        });
    }

    /// How long from `now` until the bucket owes nothing past the second it holds.
    pub fn owed(&self, now: Duration) -> Duration {
        let full_at = self.full_at.load(Ordering::Acquire);
        Duration::from_nanos(full_at.saturating_sub(nanos(BUCKET_SPAN)).saturating_sub(nanos(now)))
    }
}

/// What a node counts of a tenant (FR-033).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NodeUsage {
    /// Its authenticated connections on this node, without its service user's.
    pub connections: u32,
    /// The commands this node served it, without its service user's.
    pub ops_total: u64,
    /// The seconds its commands waited or were refused for its limits.
    pub throttled_seconds: f64,
    /// When one of its users last signed in on this node, in milliseconds since the epoch.
    pub last_auth_ms: Option<u64>,
}

/// One shard's counts of a tenant, on a cache line of its own.
#[derive(Debug, Default)]
#[repr(align(128))]
struct ShardCounts {
    connections: AtomicU32,
    running: AtomicU32,
    ops_total: AtomicU64,
    throttled_nanos: AtomicU64,
}

/// Lowers `a` by one, not below zero.
fn decrement(a: &AtomicU32) {
    let _ = a.fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| v.checked_sub(1));
}

/// What a node keeps of a tenant.
#[derive(Debug)]
struct Tenant {
    /// The counts of each shard, and last those of the threads that are not shards.
    shards: Box<[ShardCounts]>,
    /// When one of its users last signed in, in milliseconds since the epoch; 0: never.
    last_auth_ms: AtomicU64,
    ops: Bucket,
    bytes: Bucket,
    /// The tokens its embeddings took on this node (026 FR-071): every core takes from it.
    embed: Bucket,
    /// The bytes this node let the tenant write since the last read of its data (FR-031): only
    /// the writes of a tenant with a storage quota take it.
    window: Mutex<QuotaWindow>,
}

impl Tenant {
    fn new() -> Tenant {
        let shards = std::thread::available_parallelism().map_or(1, std::num::NonZero::get) + 1;
        Tenant {
            shards: (0..shards).map(|_| ShardCounts::default()).collect(),
            last_auth_ms: AtomicU64::new(0),
            ops: Bucket::default(),
            bytes: Bucket::default(),
            embed: Bucket::default(),
            window: Mutex::new(QuotaWindow::default()),
        }
    }

    /// The counts this thread writes: its shard's, or those of the threads that are not shards.
    fn here(&self) -> &ShardCounts {
        let outside = self.shards.len() - 1;
        let i = teseladb_io::engine::wait::this_shard().map_or(outside, |s| s as usize % outside);
        &self.shards[i]
    }

    fn connections(&self) -> u32 {
        self.shards.iter().map(|s| s.connections.load(Ordering::Acquire)).sum()
    }

    fn running(&self) -> u32 {
        self.shards.iter().map(|s| s.running.load(Ordering::Acquire)).sum()
    }

    fn throttle(&self, wait: Duration) {
        self.here().throttled_nanos.fetch_add(nanos(wait), Ordering::Relaxed);
    }

    fn usage(&self) -> NodeUsage {
        let last = self.last_auth_ms.load(Ordering::Acquire);
        NodeUsage {
            connections: self.connections(),
            ops_total: self.shards.iter().map(|s| s.ops_total.load(Ordering::Relaxed)).sum(),
            throttled_seconds: Duration::from_nanos(
                self.shards.iter().map(|s| s.throttled_nanos.load(Ordering::Relaxed)).sum(),
            )
            .as_secs_f64(),
            last_auth_ms: (last > 0).then_some(last),
        }
    }
}

/// A tenant in a thread's copy of the table: reading it touches no reference count that other
/// shards write.
struct TenantRef {
    all: Arc<BTreeMap<u32, Arc<Tenant>>>,
    id: u32,
}

impl std::ops::Deref for TenantRef {
    type Target = Tenant;

    fn deref(&self) -> &Tenant {
        // The table never loses a tenant, and this copy was taken with it.
        &self.all[&self.id]
    }
}

/// Why a command of a tenant does not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Past its commands per second.
    Ops,
    /// Past its commands at once.
    Concurrent,
    /// Past its bytes written per second.
    Bytes,
    /// Past its tokens embedded per second (026 FR-071).
    EmbedTokens,
}

/// The limits of every tenant on this node.
#[derive(Debug, Default)]
pub struct TenantLimiter {
    tenants: Published<BTreeMap<u32, Arc<Tenant>>>,
    /// The start of the buckets' time on this node.
    epoch: std::sync::OnceLock<std::time::Instant>,
    /// The node's last readings of the tenants' data (FR-031).
    readings: Published<Vec<NodeReading>>,
    /// The first window this node counts whole: the one after the window it started in.
    since: std::sync::OnceLock<u64>,
}

impl TenantLimiter {
    /// The time of the buckets now: since the first time this node asked.
    pub fn now(&self) -> Duration {
        self.epoch.get_or_init(std::time::Instant::now).elapsed()
    }

    /// Tenant `id` in this thread's copy of the table, added the first time this node sees it.
    fn tenant(&self, id: u32) -> TenantRef {
        let all = self.tenants.get();
        if all.contains_key(&id) {
            return TenantRef { all, id };
        }
        self.tenants.update(|all| {
            if all.contains_key(&id) {
                return (false, ());
            }
            all.insert(id, Arc::new(Tenant::new()));
            (true, ())
        });
        TenantRef { all: self.tenants.get(), id }
    }

    /// Takes a connection of `tenant` that just signed in at `wall_ms`, if it has fewer than
    /// `max` (0: no limit) on the whole node; `false` closes it.
    pub fn connect(&self, tenant: u32, max: u32, wall_ms: u64) -> bool {
        let t = self.tenant(tenant);
        if max > 0 && t.connections() >= max {
            return false;
        }
        t.here().connections.fetch_add(1, Ordering::AcqRel);
        t.last_auth_ms.store(wall_ms.max(1), Ordering::Release);
        true
    }

    /// A connection of `tenant` that [`TenantLimiter::connect`] took closed (on the same shard,
    /// where the connection lives).
    pub fn disconnect(&self, tenant: u32) {
        decrement(&self.tenant(tenant).here().connections);
    }

    /// Lets a command of `tenant` that writes `bytes` begin at `now` under `limits`: the wait
    /// before it runs, or why it does not. It counts as running until [`TenantLimiter::end`].
    pub fn begin(
        &self,
        tenant: u32,
        limits: &TenantLimits,
        bytes: u64,
        now: Duration,
    ) -> Result<Duration, Refused> {
        let t = self.tenant(tenant);
        // The caller waits for a slot and counts that wait itself ([`TenantLimiter::throttle`]).
        if limits.max_concurrent_ops > 0 && t.running() >= limits.max_concurrent_ops {
            return Err(Refused::Concurrent);
        }
        let mut wait = Duration::ZERO;
        if limits.ops_per_second > 0 {
            let rate = f64::from(limits.ops_per_second);
            let Some(w) = t.ops.take(rate, 1.0, now) else {
                t.throttle(MAX_WAIT);
                return Err(Refused::Ops);
            };
            wait = wait.max(w);
        }
        if limits.max_write_bytes_per_second > 0 && bytes > 0 {
            let rate = limits.max_write_bytes_per_second as f64;
            let Some(w) = t.bytes.take(rate, bytes as f64, now) else {
                t.throttle(MAX_WAIT);
                return Err(Refused::Bytes);
            };
            wait = wait.max(w);
        }
        let here = t.here();
        here.running.fetch_add(1, Ordering::AcqRel);
        here.ops_total.fetch_add(1, Ordering::Relaxed);
        t.throttle(wait);
        Ok(wait)
    }

    /// This node starts counting at wall-clock `now_ms`: what it let through before is unknown,
    /// so only the windows after this one count whole. A node that [`TenantLimiter::count_from_start`]
    /// keeps counting every window whole.
    pub fn start_counting(&self, now_ms: u64) {
        let _ = self.since.set(teseladb_meta::tenant_quota::window_of(now_ms) + 1);
    }

    /// This node never served a client (a new directory): it let nothing through before it
    /// started, so every window counts whole and a new tenant is read at its first write. Called
    /// before the reader's [`TenantLimiter::start_counting`], which then changes nothing.
    pub fn count_from_start(&self) {
        let _ = self.since.set(0);
    }

    /// Keeps `r` among the node's last three readings: a write goes by those of the two epochs
    /// before its own.
    pub fn record(&self, r: NodeReading) {
        self.readings.update(|g| {
            g.retain(|x| x.epoch != r.epoch);
            g.push(r);
            g.sort_by_key(|x| x.epoch);
            let extra = g.len().saturating_sub(KEPT_READINGS);
            g.drain(..extra);
            (true, ())
        });
    }

    /// Keeps what a reading of `tenant` alone gave for epoch `epoch` (FR-031,
    /// [`teseladb_meta::tenant_quota::base_epoch`]).
    pub fn record_tenant(&self, epoch: u64, tenant: u32, used: u64) {
        self.readings.update(|g| {
            teseladb_meta::tenant_quota::note(g, epoch, tenant, used, KEPT_READINGS);
            (true, ())
        });
    }

    /// The first window this node counts whole.
    pub fn since(&self) -> u64 {
        self.since.get().copied().unwrap_or(0)
    }

    /// Lets `tenant` write `bytes` more on this node at wall-clock `now_ms` if they fit in its
    /// part of quota `limit` among `nodes` nodes, by the node's readings (FR-031).
    pub fn admit_write(
        &self,
        tenant: u32,
        limit: u64,
        nodes: usize,
        now_ms: u64,
        bytes: u64,
    ) -> Result<(), QuotaRefusal> {
        let readings: Vec<Reading> = self.readings.get().iter().map(|r| r.of(tenant)).collect();
        let since = self.since();
        let t = self.tenant(tenant);
        let mut window = t.window.lock().unwrap_or_else(PoisonError::into_inner);
        window.admit(limit, nodes, since, now_ms, &readings, bytes)
    }

    /// Counts `wait` as time `tenant` was held back.
    pub fn throttle(&self, tenant: u32, wait: Duration) {
        self.tenant(tenant).throttle(wait);
    }

    /// Counts `tokens` that `tenant` embedded at `now` against its `embedTokensPerSecond` of
    /// `rate` (026 FR-071); 0 is no limit. The tokens spent past the bucket stay owed.
    pub fn embed_spend(&self, tenant: u32, rate: u64, tokens: u64, now: Duration) {
        if rate > 0 && tokens > 0 {
            self.tenant(tenant).embed.spend(rate as f64, tokens as f64, now);
        }
    }

    /// How long the embedding of `tenant`'s documents waits at `now` for the tokens it owes.
    pub fn embed_wait(&self, tenant: u32, now: Duration) -> Duration {
        self.tenant(tenant).embed.owed(now)
    }

    /// Whether `tenant` may embed a query at `now` under an `embedTokensPerSecond` of `rate`: not
    /// while it owes more than [`MAX_WAIT`] of tokens (026 FR-071).
    pub fn embed_query(&self, tenant: u32, rate: u64, now: Duration) -> Result<(), Refused> {
        if rate == 0 || self.embed_wait(tenant, now) <= MAX_WAIT {
            return Ok(());
        }
        self.tenant(tenant).throttle(MAX_WAIT);
        Err(Refused::EmbedTokens)
    }

    /// A command [`TenantLimiter::begin`] let run ended (on the shard where it began).
    pub fn end(&self, tenant: u32) {
        decrement(&self.tenant(tenant).here().running);
    }

    /// What this node counted of `tenant`.
    pub fn usage(&self, tenant: u32) -> NodeUsage {
        self.tenant(tenant).usage()
    }

    /// What this node counted of every tenant it saw, by number.
    pub fn all(&self) -> Vec<(u32, NodeUsage)> {
        self.tenants.get().iter().map(|(id, t)| (*id, t.usage())).collect()
    }
}

/// How often a command waiting for a slot among the tenant's commands at once looks again.
const SLOT_POLL: Duration = Duration::from_millis(5);

/// Whether `user` is the service user `limits` name, whose commands no limit counts (FR-036).
pub fn is_service_user(limits: &TenantLimits, user: &teseladb_auth::users::UserName) -> bool {
    limits.service_user.as_ref().is_some_and(|s| s.user == user.user && s.db == user.db)
}

/// The error of a command of a tenant past a limit (FR-032): 462 with the labels of the drivers'
/// `client-backpressure` specification, which they retry with a wait.
pub fn refusal(why: Refused) -> teseladb_wire::error::CommandError {
    let what = match why {
        Refused::Ops => "commands per second",
        Refused::Concurrent => "commands at once",
        Refused::Bytes => "bytes written per second",
        Refused::EmbedTokens => "tokens embedded per second",
    };
    teseladb_wire::error::CommandError::new(
        teseladb_wire::error::INGRESS_REQUEST_RATE_LIMIT_EXCEEDED,
        format!("the tenant is over its limit of {what} on this node"),
    )
    .with_label(SYSTEM_OVERLOADED)
    .with_label(RETRYABLE)
}

/// The error of the embedding of a query of tenant `name` past its `embedTokensPerSecond` of
/// `rate` (026 FR-071, `EmbeddingQuotaExceeded`).
pub fn embed_refusal(name: &str, rate: u64) -> teseladb_wire::error::CommandError {
    teseladb_wire::error::CommandError::new(
        teseladb_wire::error::EMBEDDING_QUOTA_EXCEEDED,
        format!("tenant {name} is over its embedTokensPerSecond of {rate} on this node"),
    )
}

/// The labels of [`refusal`].
pub const SYSTEM_OVERLOADED: &str = "SystemOverloadedError";
/// See [`SYSTEM_OVERLOADED`].
pub const RETRYABLE: &str = "RetryableError";

/// The first key of the data of `tenant`: documents and index entries (007 FR-012).
pub fn tenant_start(tenant: u32) -> Vec<u8> {
    let mut k = vec![teseladb_keys::space::DATA];
    k.extend_from_slice(&tenant.to_be_bytes());
    k
}

/// The first key past the data of `tenant`.
pub fn tenant_end(tenant: u32) -> Vec<u8> {
    match tenant.checked_add(1) {
        Some(next) => tenant_start(next),
        None => vec![teseladb_keys::space::DATA + 1],
    }
}

/// The data `tenant` uses in the cluster now (FR-031): the live bytes of each range inside its
/// key interval, as its state machine keeps them, the stored bytes of the part of a range that
/// holds other data too, read key by key, and the bytes of its archive objects (025 FR-079).
pub fn storage_of<S: crate::tenant_reading::UsageSource + ?Sized>(
    source: &mut S,
    tenant: u32,
) -> Result<u64, teseladb_wire::error::CommandError> {
    let mut memo = crate::tenant_reading::ReadingMemo::default();
    let now = std::time::Instant::now();
    Ok(memo.read(source, tenant, (true, None), now)?.bytes())
}

/// Reads again the data each tenant uses and gives every tenant a new margin on this node, with
/// what `memo` kept of the last readings ([`crate::tenant_reading`]). A tenant whose read fails
/// (no leader for a range) keeps its last value; a tenant without a storage quota read too
/// recently keeps it too, and stays out of the reading, which only admits the writes of tenants
/// with a quota.
pub fn read_usage(
    backend: &mut crate::backend::ServerBackend,
    epoch: u64,
    memo: &mut crate::tenant_reading::ReadingMemo,
) {
    use crate::tenant_reading::Reading;
    let states = backend.routes().tenants();
    let tenants: Vec<(u32, bool)> =
        states.iter().map(|(t, s)| (*t, s.limits.storage_bytes > 0)).collect();
    memo.keep_only(&states.keys().copied().collect::<std::collections::BTreeSet<u32>>());
    let mut by_tenant: BTreeMap<u32, Vec<teseladb_meta::catalog::CollectionEntry>> =
        BTreeMap::new();
    let catalog = teseladb_wire::commands::Backend::collections(backend).ok();
    for (_, c) in catalog.iter().flatten() {
        by_tenant.entry(c.tenant).or_default().push(c.clone());
    }
    let mut usage = (*backend.routes().usage()).clone();
    let mut reading = NodeReading { epoch, ..NodeReading::default() };
    for (t, capped) in tenants {
        let cols = catalog.as_ref().map(|_| by_tenant.get(&t).map_or(&[][..], Vec::as_slice));
        match memo.read(backend, t, (capped, cols), std::time::Instant::now()) {
            Ok(Reading::Now(bytes)) => {
                usage.insert(t, bytes);
                reading.used.insert(t, bytes);
            }
            Ok(Reading::Kept(bytes)) => {
                usage.insert(t, bytes);
            }
            Err(_) => {}
        }
        teseladb_wire::commands::Backend::end_operation(backend);
    }
    backend.routes().publish_usage(std::sync::Arc::new(usage));
    backend.routes().limiter().record(reading);
}

/// The latest epoch whose reading may start at wall-clock `now_ms`, and how long until the next
/// one may.
pub fn reading_due(now_ms: u64) -> (u64, Duration) {
    use teseladb_meta::tenant_quota::{EPOCH_MS, GUARD_MS, reading_at};
    let epoch = now_ms.saturating_sub(GUARD_MS) / EPOCH_MS;
    (epoch, Duration::from_millis(reading_at(epoch + 1).saturating_sub(now_ms)))
}

/// The task of each node that reads the tenants' data once in each epoch, as soon as it may
/// start, until `stop` (FR-031): an engine thread of a shard of its own (023 FR-019), so that no
/// other periodic task of the node holds it back. A reading that starts late still counts for its
/// epoch.
pub fn run_reader(
    mut backend: crate::backend::ServerBackend,
    stop: &crate::client_tasks::TaskStop,
) {
    backend.routes().limiter().start_counting(crate::clock::wall_ms());
    let mut done = None;
    let mut memo = crate::tenant_reading::ReadingMemo::default();
    while !stop.stopped() {
        let (epoch, wait) = reading_due(crate::clock::wall_ms());
        if done != Some(epoch) {
            read_usage(&mut backend, epoch, &mut memo);
            done = Some(epoch);
            continue;
        }
        stop.pause(wait);
    }
}

/// The readings a node keeps: those of the epoch it is in and the two before.
const KEPT_READINGS: usize = 3;

/// A tenant's name as the value of a Prometheus label: backslash, quote and line break escaped.
pub fn label(name: &str) -> String {
    name.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

/// The series of each tenant but the default one on this node (FR-033): the data it uses in the
/// cluster, and this node's connections, commands served, seconds held back and last sign-in.
pub fn metrics(routes: &crate::routes::SharedRoutes, out: &mut String) {
    use std::fmt::Write as _;
    let usage = routes.usage();
    let rows: Vec<(String, u64, NodeUsage)> = routes
        .tenants()
        .keys()
        .filter_map(|id| {
            let name = routes.tenant_name(*id)?;
            Some((label(&name), usage.get(id).copied().unwrap_or(0), routes.limiter().usage(*id)))
        })
        .collect();
    let series: [(&str, &str, &str); 5] = [
        (
            "teseladb_tenant_storage_bytes",
            "gauge",
            "Bytes of data and indexes the tenant uses in the cluster.",
        ),
        (
            "teseladb_tenant_connections",
            "gauge",
            "Authenticated connections of the tenant on this node, without its service user's.",
        ),
        (
            "teseladb_tenant_ops_total",
            "counter",
            "Commands this node served the tenant, without its service user's.",
        ),
        (
            "teseladb_tenant_throttled_seconds_total",
            "counter",
            "Seconds the tenant's commands waited or were refused for its limits on this node.",
        ),
        (
            "teseladb_tenant_last_auth_timestamp_seconds",
            "gauge",
            "When a user of the tenant last signed in on this node.",
        ),
    ];
    for (i, (name, kind, help)) in series.iter().enumerate() {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}");
        for (tenant, storage, u) in &rows {
            let value = match i {
                0 => storage.to_string(),
                1 => u.connections.to_string(),
                2 => u.ops_total.to_string(),
                3 => format!("{:.3}", u.throttled_seconds),
                _ => match u.last_auth_ms {
                    Some(ms) => format!("{:.3}", ms as f64 / 1000.0),
                    None => continue,
                },
            };
            let _ = writeln!(out, "{name}{{tenant=\"{tenant}\"}} {value}");
        }
    }
}

/// `GET /admin/tenants/<name>/usage` of tenant `id` (FR-033): the data it uses in the cluster and
/// what this node counted of it.
pub fn usage_doc(routes: &crate::routes::SharedRoutes, id: u32) -> teseladb_bson::Document {
    let u = routes.limiter().usage(id);
    let storage = routes.usage().get(&id).copied().unwrap_or(0);
    let last = u.last_auth_ms.map_or(teseladb_bson::Value::Null, |ms| {
        teseladb_bson::Value::DateTime(i64::try_from(ms).unwrap_or(i64::MAX))
    });
    teseladb_bson::Document::new()
        .with("storageBytes", i64::try_from(storage).unwrap_or(i64::MAX))
        .with("connections", i64::from(u.connections))
        .with("opsTotal", i64::try_from(u.ops_total).unwrap_or(i64::MAX))
        .with("throttledSeconds", u.throttled_seconds)
        .with("lastAuth", last)
        .with("ok", 1.0)
}

/// The error of a write of tenant `name` past its storage quota (FR-031).
pub fn over_quota(name: &str, used: u64, limit: u64) -> teseladb_wire::error::CommandError {
    teseladb_wire::error::CommandError::new(
        teseladb_wire::error::OUT_OF_DISK_SPACE,
        format!("tenant {name} is over its storage quota: {used} of {limit} bytes"),
    )
}

/// Whether a write of `bytes` of `tenant` fits in its storage quota on this node (FR-031): the
/// data it uses below the limit, and what this node let it write within its part of the margin
/// of its last readings ([`teseladb_meta::tenant_quota`]). A tenant this node has no reading of
/// (created a moment ago) is read at once with `read`, when the node counts whole the window that
/// reading stands for.
fn check_quota(
    routes: &crate::routes::SharedRoutes,
    tenant: u32,
    limit: u64,
    bytes: u64,
    read: &mut dyn FnMut() -> Option<u64>,
) -> Result<(), teseladb_wire::error::CommandError> {
    let name = || routes.tenant_name(tenant).unwrap_or_else(|| tenant.to_string());
    let now = crate::clock::wall_ms();
    let limiter = routes.limiter();
    let mut admitted = limiter.admit_write(tenant, limit, routes.nodes(), now, bytes);
    let base = teseladb_meta::tenant_quota::base_epoch(now);
    if admitted == Err(QuotaRefusal::Unread)
        && base >= limiter.since()
        && let Some(used) = read()
    {
        limiter.record_tenant(base, tenant, used);
        admitted = limiter.admit_write(tenant, limit, routes.nodes(), now, bytes);
    }
    match admitted {
        Ok(()) => Ok(()),
        Err(QuotaRefusal::Full(used)) => Err(over_quota(&name(), used, limit)),
        Err(QuotaRefusal::ShareSpent(_)) => {
            let used = routes.usage().get(&tenant).copied().unwrap_or(0);
            Err(over_quota(&name(), used, limit))
        }
        Err(QuotaRefusal::Unread) => Err(unread(&name())),
    }
}

/// The error of a write of a tenant whose data this node has not read since it started: 462
/// with the labels the drivers retry, since the next reading lets it through.
pub fn unread(name: &str) -> teseladb_wire::error::CommandError {
    teseladb_wire::error::CommandError::new(
        teseladb_wire::error::INGRESS_REQUEST_RATE_LIMIT_EXCEEDED,
        format!("this node has not read the data of tenant {name} yet: try again"),
    )
    .with_label(SYSTEM_OVERLOADED)
    .with_label(RETRYABLE)
}

/// Lets a command of `user` of `tenant` that writes `bytes` begin on this node: `None` when no
/// limit counts it, or the milliseconds it waited; the error when it may not run. A command that
/// makes the tenant's data grow (`grows`) fits in its storage quota first; `read` reads the
/// tenant's data when the node has no reading of it. A slot among the
/// commands at once is waited for up to [`MAX_WAIT`] too.
pub fn begin(
    routes: &crate::routes::SharedRoutes,
    tenant: u32,
    user: &teseladb_auth::users::UserName,
    (bytes, grows): (u64, bool),
    read: &mut dyn FnMut() -> Option<u64>,
) -> Result<Option<u64>, teseladb_wire::error::CommandError> {
    let states = routes.tenants();
    let Some(state) = states.get(&tenant) else { return Ok(None) };
    if grows && state.limits.storage_bytes > 0 {
        check_quota(routes, tenant, state.limits.storage_bytes, bytes, read)?;
    }
    if is_service_user(&state.limits, user) {
        return Ok(None);
    }
    let limiter = routes.limiter();
    let started = limiter.now();
    loop {
        let slot_wait = limiter.now().saturating_sub(started);
        match limiter.begin(tenant, &state.limits, bytes, limiter.now()) {
            Ok(wait) => {
                limiter.throttle(tenant, slot_wait);
                teseladb_io::engine::wait::sleep(wait);
                let waited = limiter.now().saturating_sub(started);
                return Ok(Some(u64::try_from(waited.as_millis()).unwrap_or(u64::MAX)));
            }
            Err(Refused::Concurrent) if slot_wait < MAX_WAIT => {
                teseladb_io::engine::wait::sleep(SLOT_POLL);
            }
            Err(why) => {
                limiter.throttle(tenant, slot_wait);
                return Err(refusal(why));
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn a_bucket_lets_a_second_through_then_lends_up_to_the_wait() {
        let b = Bucket::default();
        let t0 = Duration::from_secs(10);
        // Full at first: 100 at once.
        for _ in 0..100 {
            assert_eq!(b.take(100.0, 1.0, t0), Some(Duration::ZERO));
        }
        // The next ten wait 10 ms more each, and the eleventh would wait past 100 ms.
        for k in 1..=10_u32 {
            assert_eq!(b.take(100.0, 1.0, t0), Some(10 * k * MS));
        }
        assert_eq!(b.take(100.0, 1.0, t0), None);
        // A second later it is full again, never more.
        let t1 = t0 + Duration::from_secs(5);
        assert_eq!(b.take(100.0, 100.0, t1), Some(Duration::ZERO));
        assert_eq!(b.take(100.0, 1.0, t1), Some(10 * MS));
        // A full bucket lets a bigger command through.
        let big = Bucket::default();
        assert_eq!(big.take(10.0, 50.0, t0), Some(Duration::ZERO));
        assert_eq!(big.take(10.0, 1.0, t0), None);
    }

    fn limits(ops: u32, concurrent: u32, bytes: u64) -> TenantLimits {
        TenantLimits {
            ops_per_second: ops,
            max_concurrent_ops: concurrent,
            max_write_bytes_per_second: bytes,
            ..TenantLimits::default()
        }
    }

    /// Routes with tenant 1, `acme`, and a storage quota of `quota` bytes, on one node.
    fn quota_routes(quota: u64) -> crate::routes::SharedRoutes {
        let routes = crate::routes::SharedRoutes::default();
        let state = teseladb_meta::tenants::TenantState {
            limits: TenantLimits { storage_bytes: quota, ..TenantLimits::default() },
            ..teseladb_meta::tenants::TenantState::default()
        };
        routes.publish_tenants(std::sync::Arc::new(BTreeMap::from([(1, state)])));
        routes.publish_tenant_names(std::sync::Arc::new(BTreeMap::from([(1, "acme".into())])));
        routes.publish_nodes(1);
        routes
    }

    #[test]
    fn a_tenant_without_a_reading_is_read_at_its_first_write() {
        let user = teseladb_auth::users::UserName { user: "u".into(), db: "admin".into() };
        // The node cannot read the tenant's data: a write that grows it waits for the next
        // reading, with the labels the drivers retry.
        let routes = quota_routes(1000);
        let e = begin(&routes, 1, &user, (100, true), &mut || None).unwrap_err();
        assert_eq!(e.code, teseladb_wire::error::INGRESS_REQUEST_RATE_LIMIT_EXCEEDED);
        assert!(e.errmsg.contains("acme") && e.labels.contains(&RETRYABLE), "{e:?}");
        // A write that does not grow it does not need the reading.
        assert_eq!(begin(&routes, 1, &user, (100, false), &mut || None), Ok(Some(0)));
        routes.limiter().end(1);
        // Read at once: 100 used of 1000 lets the write through and keeps the reading.
        let mut reads = 0;
        let mut read = || {
            reads += 1;
            Some(100)
        };
        assert_eq!(begin(&routes, 1, &user, (100, true), &mut read), Ok(Some(0)));
        routes.limiter().end(1);
        assert_eq!(begin(&routes, 1, &user, (100, true), &mut read), Ok(Some(0)));
        routes.limiter().end(1);
        assert_eq!(reads, 1, "the second write uses the reading the first one kept");
        // A tenant already over its quota is refused with its usage.
        let routes = quota_routes(1000);
        let e = begin(&routes, 1, &user, (1, true), &mut || Some(1000)).unwrap_err();
        assert_eq!(e.code, teseladb_wire::error::OUT_OF_DISK_SPACE);
        assert!(e.errmsg.contains("1000 of 1000"), "{e:?}");
    }

    /// FR-031: a node that starts again does not know what it let through before, so a write that
    /// grows a tenant's data waits until the node counts a window whole; a node that never served
    /// a client (a new directory) let nothing through and admits it at once, read on the spot.
    #[test]
    fn only_a_node_that_served_before_waits_for_a_whole_window_to_admit_a_write() {
        let user = teseladb_auth::users::UserName { user: "u".into(), db: "admin".into() };
        let now = crate::clock::wall_ms();
        let restarted = quota_routes(1000);
        restarted.limiter().start_counting(now);
        let e = begin(&restarted, 1, &user, (100, true), &mut || Some(100)).unwrap_err();
        assert_eq!(e.code, teseladb_wire::error::INGRESS_REQUEST_RATE_LIMIT_EXCEEDED, "{e:?}");
        // The reader's start, after the node's, leaves a new node counting from its start.
        let new = quota_routes(1000);
        new.limiter().count_from_start();
        new.limiter().start_counting(now);
        assert_eq!(begin(&new, 1, &user, (100, true), &mut || Some(100)), Ok(Some(0)));
        new.limiter().end(1);
    }

    /// 026 FR-071: the tokens a tenant embeds go into a bucket of `embedTokensPerSecond` on the node, which every core
    /// takes from; past the second it holds, what follows waits until the tokens spent are paid back.
    #[test]
    fn embedded_tokens_hold_the_tenant_back_until_they_are_paid() {
        let l = TenantLimiter::default();
        let t0 = Duration::from_secs(1);
        assert_eq!(l.embed_wait(1, t0), Duration::ZERO);
        // 20 tokens at 2 a second: the bucket held one second of them, the other nine are owed.
        l.embed_spend(1, 2, 20, t0);
        assert_eq!(l.embed_wait(1, t0), Duration::from_secs(9));
        assert_eq!(l.embed_wait(1, t0 + Duration::from_secs(4)), Duration::from_secs(5));
        assert_eq!(l.embed_wait(1, t0 + Duration::from_secs(9)), Duration::ZERO);
        // Without a limit nothing is owed, and another tenant has its own bucket.
        l.embed_spend(2, 0, 1_000, t0);
        assert_eq!(l.embed_wait(2, t0), Duration::ZERO);
        // A query is refused while the tenant owes more than the longest wait, and lets the tokens through after.
        assert!(l.embed_query(1, 2, t0).is_err());
        assert!(l.embed_query(1, 2, t0 + Duration::from_secs(9)).is_ok());
        assert!(l.embed_query(1, 0, t0).is_ok(), "0 is no limit");
        let e = embed_refusal("acme", 2);
        assert_eq!(e.code, teseladb_wire::error::EMBEDDING_QUOTA_EXCEEDED);
        assert!(e.errmsg.contains("acme") && e.errmsg.contains("embedTokensPerSecond"), "{e:?}");
    }

    #[test]
    fn connections_stop_at_the_limit_and_come_back_when_one_closes() {
        let l = TenantLimiter::default();
        assert!(l.connect(1, 2, 5) && l.connect(1, 2, 6));
        assert!(!l.connect(1, 2, 7));
        l.disconnect(1);
        assert!(l.connect(1, 2, 8));
        assert!(l.connect(2, 0, 9), "0 is no limit");
        let u = l.usage(1);
        assert_eq!((u.connections, u.last_auth_ms), (2, Some(8)));
        l.disconnect(3);
        assert_eq!(l.usage(3).connections, 0);
    }

    #[test]
    fn commands_wait_for_their_token_slot_and_bytes_or_fail() {
        let l = TenantLimiter::default();
        let t0 = Duration::from_secs(1);
        // No limit: every command runs at once and counts.
        assert_eq!(l.begin(1, &TenantLimits::default(), 10, t0), Ok(Duration::ZERO));
        l.end(1);
        let two = limits(0, 2, 0);
        assert!(l.begin(2, &two, 0, t0).is_ok() && l.begin(2, &two, 0, t0).is_ok());
        assert_eq!(l.begin(2, &two, 0, t0), Err(Refused::Concurrent));
        l.end(2);
        assert_eq!(l.begin(2, &two, 0, t0), Ok(Duration::ZERO));
        let one = limits(1, 0, 0);
        assert_eq!(l.begin(3, &one, 0, t0), Ok(Duration::ZERO));
        assert_eq!(l.begin(3, &one, 0, t0), Err(Refused::Ops));
        let bytes = limits(0, 0, 1000);
        assert_eq!(l.begin(4, &bytes, 1000, t0), Ok(Duration::ZERO));
        assert_eq!(l.begin(4, &bytes, 50, t0), Ok(50 * MS));
        assert_eq!(l.begin(4, &bytes, 100, t0), Err(Refused::Bytes));
        assert_eq!(l.begin(4, &bytes, 0, t0), Ok(Duration::ZERO), "a read spends no bytes");
        let u = l.usage(4);
        assert_eq!(u.ops_total, 3);
        assert!((u.throttled_seconds - 0.15).abs() < 1e-9, "{u:?}");
        assert_eq!(l.all().len(), 4);
    }
}
