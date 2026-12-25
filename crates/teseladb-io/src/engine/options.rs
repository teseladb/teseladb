//! The engine's options of a node (023 FR-027, FR-014, FR-028, FR-033; `contracts/cli-engine.md`):
//! what `teseladb start` and `teseladb dev` read from their command line and configuration file,
//! translated into the engine's command line. The engine reads no arguments of its own; the node
//! builds them here.
//!
//! | TeselaDB | Engine |
//! |----------|--------|
//! | `--cores <n>` | `--smp n` |
//! | `--cpu-list <cpus>` | `--cpuset`, `--thread-affinity 1`, `--mbind 1` |
//! | `--memory-limit <bytes>` | `--memory` (split evenly between the shards) |
//! | huge pages reserved | `--hugepages <hugetlbfs mount>` |
//! | `--direct-io auto` / `on` / `off` | `--relaxed-dma` / nothing / `--kernel-page-cache 1` |
//! | `--idle-poll-us <µs>` | `--idle-poll-time-us` (by default [`DEFAULT_IDLE_POLL_US`]) |
//! | always | `--network-stack posix`, `--blocked-reactor-notify-ms 25`, `--task-quota-ms 0.5` (a diagnosis run sets it with `TESELADB_TASK_QUOTA_MS`) |
//!
//! The engine's allocator is the global one (D-181) and its reactor backend is the one it picks
//! (io_uring if the kernel allows it, else linux-aio): neither is an option.
//!
//! Everything here is plain logic and builds on every platform; what reads the host lives in
//! [`super::resources`] (Linux).

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The stall detector's threshold (SC-013): a shard that does not yield for this long is reported.
pub const STALL_NOTIFY_MS: u32 = 25;

/// The environment variable that brings the stall detector's threshold down, in milliseconds, for
/// a diagnosis run: each report names the stack that held its shard (the diagnosis binary of
/// `linux-build.sh --diag` symbolizes it). Not an option of the node.
pub const STALL_NOTIFY_ENV: &str = "TESELADB_STALL_NOTIFY_MS";

/// The stall detector's threshold from the value of [`STALL_NOTIFY_ENV`], if it is a whole
/// number of milliseconds of at least 1; otherwise [`STALL_NOTIFY_MS`].
#[must_use]
pub fn stall_notify_ms(env: Option<&str>) -> u32 {
    env.and_then(|v| v.trim().parse::<u32>().ok()).filter(|&ms| ms >= 1).unwrap_or(STALL_NOTIFY_MS)
}

/// The environment variable that raises the stall detector's reports a minute, for a diagnosis
/// run. The engine writes five a minute for each shard, which over a run is a sample of its
/// stalls; with a high number the run lists every stall over the threshold
/// ([`STALL_NOTIFY_ENV`]). Not an option of the node.
pub const STALL_REPORTS_ENV: &str = "TESELADB_STALL_REPORTS_PER_MINUTE";

/// The stall detector's reports a minute from the value of [`STALL_REPORTS_ENV`], if it is a
/// whole number of at least 1; otherwise the engine's own.
#[must_use]
pub fn stall_reports_per_minute(env: Option<&str>) -> Option<u32> {
    env.and_then(|v| v.trim().parse::<u32>().ok()).filter(|&reports| reports >= 1)
}

/// The variable a diagnosis run sets to give the cores' loops a scheduling group of their own
/// with that many shares, apart from the clients' sessions. Unset, the loops and the sessions
/// share the engine's default group, and a core's turn waits its place in that group's queue
/// behind the sessions' tasks.
pub const CORE_SHARES_ENV: &str = "TESELADB_CORE_SHARES";

/// The fewest and the most shares [`CORE_SHARES_ENV`] may ask for: the engine's own bounds.
const CORE_SHARES_BOUNDS: (u16, u16) = (1, 1000);

/// The shares of the cores' own scheduling group from the value of [`CORE_SHARES_ENV`], if it
/// is a whole number within the engine's bounds; otherwise none, and the cores' loops run in
/// the default group.
#[must_use]
pub fn core_shares(env: Option<&str>) -> Option<u16> {
    let (least, most) = CORE_SHARES_BOUNDS;
    env.and_then(|v| v.trim().parse::<u16>().ok()).filter(|shares| (least..=most).contains(shares))
}

/// The shares of the scheduling group of the folds of an aggregation's ranges that run as tasks
/// of the reactors (012 FR-039): those of the main group. With 400 the p99 of the aggregation by
/// a filter was 82.8 ms and with these 51.4 (002 series s4); 700 changed no indicator (series
/// s5).
pub const FOLD_SHARES: u16 = 1000;

/// The variable that gives the folds' scheduling group other shares than [`FOLD_SHARES`], for a
/// diagnosis run, or with `0` leaves the folds in the background's group. There, with 150
/// shares against the sessions' 1,000, the node of the one-node load served 2.1 % more and the
/// mean of the aggregation by a filter went from 13.7 to 24.3 ms (run n10f).
pub const FOLD_SHARES_ENV: &str = "TESELADB_FOLD_SHARES";

/// The shares of the folds' own scheduling group: [`FOLD_SHARES`], or the whole number within
/// the engine's bounds that the value of [`FOLD_SHARES_ENV`] gives. None with `0`, and the
/// folds run in the background's group.
#[must_use]
pub fn fold_shares(env: Option<&str>) -> Option<u16> {
    match env.map(str::trim) {
        Some("0") => None,
        asked => Some(core_shares(asked).unwrap_or(FOLD_SHARES)),
    }
}

/// The variable a diagnosis run sets to bound the wait of a background request (012 FR-030), in
/// microseconds: one that waited that long runs in the turn although messages wait in the
/// core's mailbox. Unset, a background request runs only with the mailbox empty.
pub const BACKGROUND_AGE_ENV: &str = "TESELADB_BACKGROUND_AGE_US";

/// The longest wait [`BACKGROUND_AGE_ENV`] may ask for, in microseconds.
const BACKGROUND_AGE_MOST_US: u64 = 1_000_000;

/// The bound of a background request's wait from the value of [`BACKGROUND_AGE_ENV`], if it is
/// a whole number of microseconds from 1 to [`BACKGROUND_AGE_MOST_US`]; otherwise none.
#[must_use]
pub fn background_age(env: Option<&str>) -> Option<Duration> {
    env.and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|micros| (1..=BACKGROUND_AGE_MOST_US).contains(micros))
        .map(Duration::from_micros)
}

/// The longest a core leaves the background work of its storage (flushes and compactions) for
/// a later turn while messages wait in its mailbox (012 FR-030). Run in every turn, that work
/// was 17 % of the time of the cores of the one-node load (002 run s1-n14-r1). Left for this
/// long the node served 4.4 % more with no indicator worse (series s4), and with twice as long
/// four indicators were worse (series s5).
pub const BACKGROUND_HOLD: Duration = Duration::from_micros(1000);

/// The variable that changes [`BACKGROUND_HOLD`] for a diagnosis run, in microseconds; with `0`
/// every turn runs a stretch of the storage's background work.
pub const BACKGROUND_HOLD_ENV: &str = "TESELADB_BACKGROUND_HOLD_US";

/// The longest [`BACKGROUND_HOLD_ENV`] may ask for, in microseconds.
const BACKGROUND_HOLD_MOST_US: u64 = 100_000;

/// The longest a core leaves its storage's background work behind its messages:
/// [`BACKGROUND_HOLD`], or the whole number of microseconds from 1 to
/// [`BACKGROUND_HOLD_MOST_US`] that the value of [`BACKGROUND_HOLD_ENV`] gives. None with `0`,
/// and no turn leaves it.
#[must_use]
pub fn background_hold(env: Option<&str>) -> Option<Duration> {
    match env.map(str::trim) {
        Some("0") => None,
        asked => Some(
            asked
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|micros| (1..=BACKGROUND_HOLD_MOST_US).contains(micros))
                .map_or(BACKGROUND_HOLD, Duration::from_micros),
        ),
    }
}

/// Whether a turn leaves the storage's background work for a later one (012 FR-030): messages
/// wait for the core, and the work was not left for `most` already (`held`: how long ago it
/// was first left).
#[must_use]
pub fn holds_background(messages_wait: bool, held: Option<Duration>, most: Duration) -> bool {
    messages_wait && held.is_none_or(|held| held < most)
}

/// How long a core's turn hands messages to its logic, and how long it goes on with the work a
/// turn before left, before it lets the shard run its other tasks: the engine's task quota.
pub const TURN_QUOTA: Duration = Duration::from_micros(500);

/// The variable a diagnosis run sets to change [`TURN_QUOTA`], in microseconds: a message for a
/// core, or a client's session on its shard, waits behind the turn the core is in.
pub const TURN_QUOTA_ENV: &str = "TESELADB_TURN_QUOTA_US";

/// The shortest and the longest turn quota [`TURN_QUOTA_ENV`] may ask for, in microseconds.
const TURN_QUOTA_BOUNDS_US: (u64, u64) = (50, 10_000);

/// The turn quota from the value of [`TURN_QUOTA_ENV`], if it is a whole number of microseconds
/// within [`TURN_QUOTA_BOUNDS_US`]; otherwise [`TURN_QUOTA`].
#[must_use]
pub fn turn_quota(env: Option<&str>) -> Duration {
    let (least, most) = TURN_QUOTA_BOUNDS_US;
    env.and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|micros| (least..=most).contains(micros))
        .map_or(TURN_QUOTA, Duration::from_micros)
}

/// Whether a core serves a background request in this turn (012 FR-030): with nothing else
/// waiting, or when the oldest one waited `oldest`, at least the bound `age` of a diagnosis
/// run ([`BACKGROUND_AGE_ENV`]).
#[must_use]
pub fn serves_background(others_wait: bool, oldest: Duration, age: Option<Duration>) -> bool {
    !others_wait || age.is_some_and(|age| oldest >= age)
}

/// The variable that keeps the engine from asking the system for huge pages for its memory,
/// with the value `off`, for a diagnosis run. A shard that takes fresh memory waits for the
/// page's fault, and a huge page given at the fault may wait for the system to compact its
/// memory (one-node load n5s: a block's payload took up to 23 ms where the engine's allocator
/// took fresh memory). Not an option of the node.
pub const HUGE_PAGES_ENV: &str = "TESELADB_ENGINE_HUGE_PAGES";

/// Whether the value `env` of [`HUGE_PAGES_ENV`] turns the engine's huge pages off.
#[must_use]
pub fn huge_pages_off(env: Option<&str>) -> bool {
    env.map(str::trim) == Some("off")
}

/// The engine's options that leave its memory in the system's small pages. The engine has one
/// switch for it, that of a machine with more threads than CPUs, which also stops its polling
/// for the disk unless it is told to go on: the node tells it, and gives its threads' CPUs and
/// its idle polling itself.
fn small_pages_args(off: bool) -> Vec<String> {
    match off {
        true => vec!["--overprovisioned".to_owned(), "--poll-aio".to_owned(), "1".to_owned()],
        false => Vec::new(),
    }
}

/// The variable that leaves each shard's page array in huge pages, with the value `on`, for a
/// diagnosis run that measures what keeping it in small pages costs and saves (023 FR-058).
/// Not an option of the node.
pub const PAGE_ARRAY_HUGE_ENV: &str = "TESELADB_ENGINE_PAGE_ARRAY_HUGE";

/// Whether the value `env` of [`PAGE_ARRAY_HUGE_ENV`] leaves the page arrays in huge pages.
#[must_use]
pub fn page_array_huge(env: Option<&str>) -> bool {
    env.map(str::trim) == Some("on")
}

/// The variable that makes the engine lock its memory and fault it all in as it starts, with the
/// value `1`, for a diagnosis run (023 FR-044): no shard then waits for the fault of a page it
/// takes fresh, nor for the system to compact its memory for a huge page. On the one-node load a
/// stretch of the LSM's background work held its core for 131 to 524 ms of wall time (runs n9c
/// and n9) where the stall detector saw no more than 75 ms of CPU (run n7s), and the system
/// counted 436 to 1,777 compaction stalls a run. Not an option of the node.
pub const LOCK_MEMORY_ENV: &str = "TESELADB_ENGINE_LOCK_MEMORY";

/// Whether the value `env` of [`LOCK_MEMORY_ENV`] asks the engine to lock its memory.
#[must_use]
pub fn locks_memory(env: Option<&str>) -> bool {
    env.map(str::trim) == Some("1")
}

/// The engine's option that locks its memory and faults it in as it starts.
fn lock_memory_args(lock: bool) -> Vec<String> {
    match lock {
        true => vec!["--lock-memory".to_owned(), "1".to_owned()],
        false => Vec::new(),
    }
}

/// The variable that sets how often, at most, an idle shard of the engine gives back to the
/// system the memory that stayed free, in milliseconds, for a diagnosis run; `0`: never.
/// Without it the engine's own period, half a minute. Memory given back is faulted in again
/// when its span is next allocated: the one-node load took 17,700 page faults a second in the
/// node where its resident memory grew by 2,300 pages a second (002 runs n2bp and n11). Not an
/// option of the node.
pub const MEMORY_RELEASE_ENV: &str = "TESELADB_ENGINE_MEMORY_RELEASE_MS";

/// The period the value `env` of [`MEMORY_RELEASE_ENV`] asks for: a whole number of
/// milliseconds, or none.
#[must_use]
pub fn memory_release_ms(env: Option<&str>) -> Option<u32> {
    env.and_then(|v| v.trim().parse().ok())
}

/// The engine's option for a memory release every `period` milliseconds at most; none leaves
/// the engine's own.
fn memory_release_args(period: Option<u32>) -> Vec<String> {
    period
        .map(|ms| vec!["--memory-release-period-ms".to_owned(), ms.to_string()])
        .unwrap_or_default()
}

/// The engine's option for `reports` stall reports a minute; none leaves the engine's own.
fn stall_report_args(reports: Option<u32>) -> Vec<String> {
    reports
        .map(|n| vec!["--blocked-reactor-reports-per-minute".to_owned(), n.to_string()])
        .unwrap_or_default()
}

/// How long an idle shard polls before it sleeps, without `--idle-poll-us`: not at all. The
/// engine's own default, 2 ms on a virtual machine, kept every idle shard of a loaded node on its
/// CPU: on a host shared with other work (one-node load, 17-11-2026, three pairs) a node without
/// it served 18-31 % more operations with 37-40 % less CPU per operation and its writes' p50
/// 20-30 % lower; a sleeping shard is woken by the engine when work comes. A dedicated host
/// that wants the polling back gives the option.
pub const DEFAULT_IDLE_POLL_US: u32 = 0;

/// The variable a diagnosis run sets to make an idle shard poll for that many microseconds
/// before it sleeps, without `--idle-poll-us`: a message to a sleeping shard waits for the
/// kernel to wake its thread (002 run p80b: one message in five took 256 µs or more to reach
/// its shard).
pub const IDLE_POLL_ENV: &str = "TESELADB_IDLE_POLL_US";

/// The longest idle poll [`IDLE_POLL_ENV`] may ask for: the engine's own default on a virtual
/// machine.
const IDLE_POLL_MOST_US: u32 = 2_000;

/// The idle poll from the value of [`IDLE_POLL_ENV`], if it is a whole number of microseconds
/// up to [`IDLE_POLL_MOST_US`]; otherwise [`DEFAULT_IDLE_POLL_US`].
#[must_use]
pub fn idle_poll_us(env: Option<&str>) -> u32 {
    env.and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|&us| us <= IDLE_POLL_MOST_US)
        .unwrap_or(DEFAULT_IDLE_POLL_US)
}

/// The engine's task quota, its default: the longest a task runs before the reactor polls.
pub const TASK_QUOTA_MS: &str = "0.5";

/// The environment variable that sets the task quota, in milliseconds, for a diagnosis run: how
/// long a message from another shard or a finished write waits behind a busy shard's tasks
/// depends on it. Not an option of the node.
pub const TASK_QUOTA_ENV: &str = "TESELADB_TASK_QUOTA_MS";

/// The quota the engine runs with the most, and the least: below, polling would take most of a
/// shard; above, a message would wait longer than a write takes.
const TASK_QUOTA_BOUNDS_MS: (f64, f64) = (0.05, 10.0);

/// The task quota from the value of [`TASK_QUOTA_ENV`], if it is a number of milliseconds within
/// [`TASK_QUOTA_BOUNDS_MS`]; otherwise [`TASK_QUOTA_MS`].
#[must_use]
pub fn task_quota_ms(env: Option<&str>) -> String {
    let (lo, hi) = TASK_QUOTA_BOUNDS_MS;
    env.map(str::trim)
        .filter(|v| v.parse::<f64>().is_ok_and(|ms| (lo..=hi).contains(&ms)))
        .unwrap_or(TASK_QUOTA_MS)
        .to_owned()
}

/// The node's memory without `--memory-limit`: this share, in percent, of what the host has
/// (012 FR-013).
pub const DEFAULT_MEMORY_PERCENT: u64 = 75;

/// The most CPUs a list can name (the size of an affinity mask).
pub const MAX_CPUS: usize = 1024;

/// `--direct-io` (012 FR-003, 023 FR-033): the mode of the engine's files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DirectIo {
    /// `O_DIRECT`; where the file system does not take it, the system's cache with a warning.
    #[default]
    Auto,
    /// `O_DIRECT`; the node does not start without it.
    On,
    /// The system's cache.
    Off,
}

impl DirectIo {
    /// The value of `--direct-io`.
    pub fn parse(s: &str) -> Option<DirectIo> {
        match s {
            "auto" => Some(DirectIo::Auto),
            "on" => Some(DirectIo::On),
            "off" => Some(DirectIo::Off),
            _ => None,
        }
    }

    /// Its value as `--direct-io` takes it.
    pub fn as_str(self) -> &'static str {
        match self {
            DirectIo::Auto => "auto",
            DirectIo::On => "on",
            DirectIo::Off => "off",
        }
    }
}

/// Where a node's shards run (`--cpu-list`, 012 FR-006).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Placement {
    /// Not pinned: a node embedded in a test or a tool.
    #[default]
    Unpinned,
    /// Pinned to the CPUs the process may use, in order (`teseladb start` without `--cpu-list`).
    Allowed,
    /// Pinned to these CPUs (`--cpu-list`).
    List(Vec<usize>),
}

/// The longest a node's start waits for its engine, without [`EngineConfig::start_limit`]: for
/// the engine to run its first task, and for a shard to run each request of the start. An engine
/// of two shards runs its first task a tenth of a second after it starts with 256 MiB and three
/// tenths with 24 GiB (measured on 24-11-2026).
pub const START_LIMIT: Duration = Duration::from_secs(60);

/// How a node's engine starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EngineConfig {
    /// Shards: the node's cores.
    pub shards: u16,
    /// The CPU of each shard, in shard order (see [`shard_cpus`]); empty: the shards are not
    /// pinned.
    pub cpus: Vec<usize>,
    /// Memory for all the shards, in bytes, split evenly between them; `None`: the engine's
    /// default.
    pub memory: Option<u64>,
    /// The hugetlbfs mount the engine's memory comes from (FR-014); `None`: ordinary pages.
    pub hugepages: Option<PathBuf>,
    /// The mode of the engine's files (`--direct-io`).
    pub direct_io: DirectIo,
    /// How long, in microseconds, an idle shard polls before it sleeps (`--idle-poll-us`);
    /// `None`: [`DEFAULT_IDLE_POLL_US`].
    pub idle_poll_us: Option<u32>,
    /// The longest the node's start waits for the engine; `None`: [`START_LIMIT`].
    pub start_limit: Option<Duration>,
    /// What the engine takes of the kernel's asynchronous requests, which every process of the machine shares.
    pub aio: AioShare,
}

/// What an engine takes of the kernel's asynchronous requests (`fs.aio-max-nr`). The engine asks for 10 000 of each shard
/// for its connections and, when there are fewer, takes all that remain: with the kernel's default of 65 536 a node of
/// seven shards left none, and `teseladb admin` could not start beside it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AioShare {
    /// The engine's defaults.
    #[default]
    Engine,
    /// A node: it leaves [`AIO_LEFT_BY_NODE`] for the commands of its machine.
    Node,
    /// A command with a few connections: [`AIO_OF_COMMAND`] for them.
    Command,
}

/// The asynchronous requests a node leaves to others: room for three commands at once, each with 1024 for its files, two
/// for its timers and [`AIO_OF_COMMAND`].
pub const AIO_LEFT_BY_NODE: u32 = 4_096;
/// The asynchronous requests a command takes for its connections.
pub const AIO_OF_COMMAND: u32 = 256;

impl AioShare {
    /// The engine's options.
    fn args(self) -> Vec<String> {
        match self {
            AioShare::Engine => Vec::new(),
            AioShare::Node => {
                vec!["--reserve-io-control-blocks".to_owned(), AIO_LEFT_BY_NODE.to_string()]
            }
            AioShare::Command => {
                vec!["--max-networking-io-control-blocks".to_owned(), AIO_OF_COMMAND.to_string()]
            }
        }
    }
}

impl EngineConfig {
    /// The engine's command line (its program name first).
    pub fn args(&self) -> Vec<String> {
        let mut a = vec!["teseladb".to_owned(), "--smp".to_owned(), self.shards.max(1).to_string()];
        if self.cpus.is_empty() {
            // Without pinning the engine binds no memory either.
            a.extend(["--thread-affinity".to_owned(), "0".to_owned()]);
        } else {
            let list: Vec<String> = self.cpus.iter().map(ToString::to_string).collect();
            a.extend([
                "--cpuset".to_owned(),
                list.join(","),
                "--thread-affinity".to_owned(),
                "1".to_owned(),
                // Each shard's memory on its CPU's NUMA node.
                "--mbind".to_owned(),
                "1".to_owned(),
            ]);
        }
        if let Some(m) = self.memory {
            a.extend(["--memory".to_owned(), m.to_string()]);
        }
        if let Some(p) = &self.hugepages {
            a.extend(["--hugepages".to_owned(), p.display().to_string()]);
        }
        match self.direct_io {
            DirectIo::Auto => a.push("--relaxed-dma".to_owned()),
            DirectIo::On => {}
            DirectIo::Off => a.extend(["--kernel-page-cache".to_owned(), "1".to_owned()]),
        }
        let idle_poll = self
            .idle_poll_us
            .unwrap_or_else(|| idle_poll_us(std::env::var(IDLE_POLL_ENV).ok().as_deref()));
        a.extend(["--idle-poll-time-us".to_owned(), idle_poll.to_string()]);
        a.extend(self.aio.args());
        let reports = std::env::var(STALL_REPORTS_ENV).ok();
        a.extend(stall_report_args(stall_reports_per_minute(reports.as_deref())));
        let huge_pages = std::env::var(HUGE_PAGES_ENV).ok();
        a.extend(small_pages_args(huge_pages_off(huge_pages.as_deref())));
        // Not an option of the engine: it is told before it maps the memory of a shard.
        let array = std::env::var(PAGE_ARRAY_HUGE_ENV).ok();
        teseladb::engine::core::memory::PAGE_ARRAY_IN_SMALL_PAGES
            .store(!page_array_huge(array.as_deref()), std::sync::atomic::Ordering::Relaxed);
        let lock = std::env::var(LOCK_MEMORY_ENV).ok();
        a.extend(lock_memory_args(locks_memory(lock.as_deref())));
        let release = std::env::var(MEMORY_RELEASE_ENV).ok();
        a.extend(memory_release_args(memory_release_ms(release.as_deref())));
        a.extend([
            "--network-stack".to_owned(),
            "posix".to_owned(),
            "--blocked-reactor-notify-ms".to_owned(),
            stall_notify_ms(std::env::var(STALL_NOTIFY_ENV).ok().as_deref()).to_string(),
            "--task-quota-ms".to_owned(),
            task_quota_ms(std::env::var(TASK_QUOTA_ENV).ok().as_deref()),
            // The node writes its own log; the engine says only what goes wrong.
            "--default-log-level".to_owned(),
            "error".to_owned(),
        ]);
        a
    }

    /// The start line of the node (`contracts/cli-engine.md`): the reactor's backend, the files'
    /// mode, the shards and their CPUs, the engine's memory and whether it is in huge pages.
    pub fn describe(&self, backend: &str) -> EngineLine<'_> {
        EngineLine { cfg: self, backend: backend.to_owned() }
    }
}

/// [`EngineConfig::describe`].
#[derive(Debug)]
pub struct EngineLine<'a> {
    cfg: &'a EngineConfig,
    backend: String,
}

impl fmt::Display for EngineLine<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let c = self.cfg;
        write!(f, "engine: backend {}, files {}", self.backend, c.direct_io.as_str())?;
        write!(f, ", shards {}", c.shards.max(1))?;
        if c.cpus.is_empty() {
            write!(f, " not pinned")?;
        } else {
            let list: Vec<String> = c.cpus.iter().map(ToString::to_string).collect();
            write!(f, " on CPUs {}", list.join(","))?;
        }
        match c.memory {
            Some(m) => write!(f, ", memory {m} bytes")?,
            None => write!(f, ", memory the engine's default")?,
        }
        match &c.hugepages {
            Some(p) => write!(f, " in huge pages ({})", p.display()),
            None => write!(f, " in ordinary pages"),
        }
    }
}

/// Parses a CPU list as Linux writes them (`0-3,8,10-11`): the CPUs in the order written, without
/// repeats.
///
/// # Errors
///
/// An item that is not a number or a range, a range that goes down, or a CPU past [`MAX_CPUS`].
pub fn parse_cpu_list(s: &str) -> Result<Vec<usize>, String> {
    let mut out = Vec::new();
    for part in s.split(',').map(str::trim) {
        let (lo, hi) = match part.split_once('-') {
            Some((a, b)) => (a.trim(), b.trim()),
            None => (part, part),
        };
        let num = |x: &str| x.parse::<usize>().map_err(|_| format!("bad CPU list item {part:?}"));
        let (lo, hi) = (num(lo)?, num(hi)?);
        if lo > hi {
            return Err(format!("bad CPU range {part:?}"));
        }
        if hi >= MAX_CPUS {
            return Err(format!("CPU {hi} beyond {}", MAX_CPUS - 1));
        }
        for c in lo..=hi {
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    Ok(out)
}

/// The CPU of each of `shards` shards, given the CPUs the process may use (`allowed`, in
/// increasing order). Without a list the shards take the allowed CPUs in order, and more shards
/// than CPUs leave them unpinned (the engine pins one shard per CPU); a list shorter than the
/// shards, or with a CPU the process may not use, is a usage error, which the engine would
/// otherwise turn into an exit of the process.
///
/// The engine's cpuset is a set: shard `k` runs on the `k`-th lowest of the CPUs chosen, so the
/// result is in increasing order.
///
/// # Errors
///
/// The usage error, with its text.
pub fn shard_cpus(p: &Placement, shards: u16, allowed: &[usize]) -> Result<Vec<usize>, String> {
    let n = usize::from(shards.max(1));
    let mut cpus = match p {
        Placement::Unpinned => return Ok(Vec::new()),
        Placement::Allowed if allowed.len() < n => return Ok(Vec::new()),
        Placement::Allowed => allowed[..n].to_vec(),
        Placement::List(list) => {
            if list.len() < n {
                return Err(format!(
                    "--cpu-list names {} CPUs for {n} cores: it needs one per core",
                    list.len()
                ));
            }
            if let Some(c) = list.iter().find(|c| !allowed.contains(c)) {
                return Err(format!("--cpu-list: the process may not run on CPU {c}"));
            }
            list[..n].to_vec()
        }
    };
    cpus.sort_unstable();
    Ok(cpus)
}

/// The node's memory without `--memory-limit` (FR-028): [`DEFAULT_MEMORY_PERCENT`] of the lower of
/// the physical memory and the cgroup's limit, and never more than the engine grants by default
/// (`engine_grant`, what it leaves after its reserve for the system), so that the engine starts.
pub fn default_memory(physical: u64, cgroup: u64, engine_grant: u64) -> u64 {
    let host = physical.min(cgroup);
    (host / 100 * DEFAULT_MEMORY_PERCENT + host % 100 * DEFAULT_MEMORY_PERCENT / 100)
        .min(engine_grant)
}

/// Huge pages the system keeps for the processes, from `/proc/meminfo`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HugePages {
    /// Free huge pages (`HugePages_Free`).
    pub free: u64,
    /// The size of a huge page in bytes (`Hugepagesize`).
    pub size: u64,
}

impl HugePages {
    /// Reads `/proc/meminfo`'s text; `None` without huge pages.
    pub fn parse(meminfo: &str) -> Option<HugePages> {
        let field = |name: &str| {
            meminfo.lines().find_map(|l| {
                let rest = l.strip_prefix(name)?.trim_start().strip_prefix(':')?;
                rest.split_whitespace().next()?.parse::<u64>().ok()
            })
        };
        let free = field("HugePages_Free")?;
        let size = field("Hugepagesize")?.checked_mul(1024)?;
        (free > 0 && size > 0).then_some(HugePages { free, size })
    }

    /// Bytes of the free huge pages.
    pub fn bytes(&self) -> u64 {
        self.free.saturating_mul(self.size)
    }
}

/// The first hugetlbfs mount in `/proc/mounts`' text.
pub fn hugetlbfs_mount(mounts: &str) -> Option<PathBuf> {
    mounts.lines().find_map(|l| {
        let mut f = l.split_whitespace();
        let (_dev, at, kind) = (f.next()?, f.next()?, f.next()?);
        (kind == "hugetlbfs").then(|| PathBuf::from(unescape_mount(at)))
    })
}

/// A mount point as `/proc/mounts` writes it, with `\040` for a space and the like.
fn unescape_mount(at: &str) -> String {
    let b = at.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let octal = b.get(i + 1..i + 4).filter(|d| d.iter().all(|c| (b'0'..=b'7').contains(c)));
        match (b[i], octal) {
            (b'\\', Some(d)) => {
                out.push(d.iter().fold(0u8, |v, c| v.wrapping_mul(8).wrapping_add(c - b'0')));
                i += 4;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether the engine's `memory` bytes go in huge pages (FR-014): when the system has a
/// hugetlbfs mount and free huge pages for all of it. The reason when they do not, for the log.
pub fn hugepages_for(
    memory: u64,
    pages: Option<HugePages>,
    mount: Option<&Path>,
) -> Result<PathBuf, String> {
    let Some(pages) = pages else { return Err("the system keeps no huge pages".to_owned()) };
    let Some(mount) = mount else { return Err("no hugetlbfs is mounted".to_owned()) };
    if pages.bytes() < memory {
        return Err(format!(
            "{} bytes of free huge pages for {memory} bytes of memory",
            pages.bytes()
        ));
    }
    Ok(mount.to_path_buf())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn pair(a: &[String], flag: &str) -> Option<String> {
        a.iter().position(|x| x == flag).and_then(|i| a.get(i + 1).cloned())
    }

    #[test]
    fn every_row_of_the_contract_becomes_its_engine_option() {
        let cfg = EngineConfig {
            shards: 3,
            cpus: vec![2, 4, 6],
            memory: Some(3 << 30),
            hugepages: Some(PathBuf::from("/dev/hugepages")),
            direct_io: DirectIo::Auto,
            idle_poll_us: None,
            start_limit: None,
            aio: AioShare::Node,
        };
        let a = cfg.args();
        assert_eq!(a[0], "teseladb");
        assert_eq!(pair(&a, "--smp").as_deref(), Some("3"));
        assert_eq!(pair(&a, "--cpuset").as_deref(), Some("2,4,6"));
        assert_eq!(pair(&a, "--thread-affinity").as_deref(), Some("1"));
        assert_eq!(pair(&a, "--mbind").as_deref(), Some("1"));
        assert_eq!(pair(&a, "--memory"), Some((3u64 << 30).to_string()));
        assert_eq!(pair(&a, "--hugepages").as_deref(), Some("/dev/hugepages"));
        assert!(a.contains(&"--relaxed-dma".to_owned()));
        assert!(!a.contains(&"--kernel-page-cache".to_owned()));
        assert_eq!(pair(&a, "--network-stack").as_deref(), Some("posix"));
        assert_eq!(pair(&a, "--blocked-reactor-notify-ms").as_deref(), Some("25"));
        assert_eq!(pair(&a, "--task-quota-ms").as_deref(), Some("0.5"));
        // The engine picks its backend, and an idle shard sleeps: neither is set.
        assert!(!a.iter().any(|x| x == "--reactor-backend" || x == "--poll-mode"));
        assert_eq!(pair(&a, "--idle-poll-time-us").as_deref(), Some("0"));
        assert_eq!(pair(&a, "--reserve-io-control-blocks").as_deref(), Some("4096"));
    }

    #[test]
    fn a_node_leaves_asynchronous_requests_for_the_commands_beside_it() {
        /// What an engine of one shard takes besides its connections: its files and its timers.
        const OF_A_SHARD: u32 = 1_024 + 2;
        const { assert!(AIO_LEFT_BY_NODE >= 3 * (OF_A_SHARD + AIO_OF_COMMAND)) };
        let of = |aio| EngineConfig { shards: 1, aio, ..EngineConfig::default() }.args();
        let command = of(AioShare::Command);
        assert_eq!(pair(&command, "--max-networking-io-control-blocks").as_deref(), Some("256"));
        assert!(pair(&command, "--reserve-io-control-blocks").is_none());
        assert!(!of(AioShare::Engine).iter().any(|a| a.ends_with("io-control-blocks")));
    }

    #[test]
    fn unpinned_shards_bind_no_memory_and_the_files_follow_direct_io() {
        let on = EngineConfig { shards: 0, direct_io: DirectIo::On, ..EngineConfig::default() };
        let a = on.args();
        assert_eq!(pair(&a, "--smp").as_deref(), Some("1"), "at least one shard");
        assert_eq!(pair(&a, "--thread-affinity").as_deref(), Some("0"));
        assert!(!a.iter().any(|x| x == "--cpuset" || x == "--mbind" || x == "--memory"));
        assert!(!a.iter().any(|x| x == "--relaxed-dma" || x == "--kernel-page-cache"));
        assert!(!a.iter().any(|x| x == "--hugepages"));
        let off = EngineConfig { direct_io: DirectIo::Off, ..on };
        assert_eq!(pair(&off.args(), "--kernel-page-cache").as_deref(), Some("1"));
    }

    #[test]
    fn the_idle_poll_is_the_node_s_default_unless_given() {
        let plain = EngineConfig::default();
        assert_eq!(pair(&plain.args(), "--idle-poll-time-us").as_deref(), Some("0"));
        let zero = EngineConfig { idle_poll_us: Some(0), ..EngineConfig::default() };
        assert_eq!(pair(&zero.args(), "--idle-poll-time-us").as_deref(), Some("0"));
        let some = EngineConfig { idle_poll_us: Some(200), ..EngineConfig::default() };
        assert_eq!(pair(&some.args(), "--idle-poll-time-us").as_deref(), Some("200"));
    }

    #[test]
    fn the_stall_threshold_comes_down_only_for_a_diagnosis() {
        assert_eq!(stall_notify_ms(None), STALL_NOTIFY_MS);
        assert_eq!(stall_notify_ms(Some("2")), 2);
        assert_eq!(stall_notify_ms(Some(" 3 ")), 3);
        // Nothing below 1 ms, and a value that is no number leaves the default.
        assert_eq!(stall_notify_ms(Some("0")), STALL_NOTIFY_MS);
        assert_eq!(stall_notify_ms(Some("x")), STALL_NOTIFY_MS);
    }

    #[test]
    fn the_stall_reports_a_minute_rise_only_for_a_diagnosis() {
        assert_eq!(stall_reports_per_minute(None), None);
        assert_eq!(stall_reports_per_minute(Some(" 600 ")), Some(600));
        // Nothing below one report, and a value that is no number leaves the engine's own.
        assert_eq!(stall_reports_per_minute(Some("0")), None);
        assert_eq!(stall_reports_per_minute(Some("x")), None);
        assert_eq!(stall_report_args(None), Vec::<String>::new());
        assert_eq!(
            pair(&stall_report_args(Some(600)), "--blocked-reactor-reports-per-minute").as_deref(),
            Some("600")
        );
    }

    #[test]
    fn the_cores_get_their_own_group_only_for_a_diagnosis_and_within_the_engines_bounds() {
        assert_eq!(core_shares(None), None);
        assert_eq!(core_shares(Some(" 400 ")), Some(400));
        assert_eq!(core_shares(Some("1000")), Some(1000));
        assert_eq!(core_shares(Some("0")), None);
        assert_eq!(core_shares(Some("1001")), None);
        assert_eq!(core_shares(Some("x")), None);
    }

    #[test]
    fn the_folds_have_a_group_of_their_own_with_the_main_group_s_shares_unless_a_run_says() {
        assert_eq!(fold_shares(None), Some(FOLD_SHARES));
        assert_eq!(FOLD_SHARES, 1000);
        assert_eq!(fold_shares(Some(" 400 ")), Some(400));
        assert_eq!(fold_shares(Some("1")), Some(1));
        // With 0 they run in the background's group.
        assert_eq!(fold_shares(Some(" 0 ")), None);
        // What is no number of shares leaves the node's own.
        assert_eq!(fold_shares(Some("1001")), Some(FOLD_SHARES));
        assert_eq!(fold_shares(Some("many")), Some(FOLD_SHARES));
    }

    #[test]
    fn the_turn_quota_changes_only_for_a_diagnosis_and_within_bounds() {
        assert_eq!(turn_quota(None), TURN_QUOTA);
        assert_eq!(turn_quota(Some(" 200 ")), Duration::from_micros(200));
        assert_eq!(turn_quota(Some("49")), TURN_QUOTA);
        assert_eq!(turn_quota(Some("10001")), TURN_QUOTA);
        assert_eq!(turn_quota(Some("x")), TURN_QUOTA);
    }

    #[test]
    fn the_storage_s_background_work_is_left_behind_messages_for_a_millisecond_unless_a_run_says() {
        let us = Duration::from_micros;
        assert_eq!(background_hold(None), Some(BACKGROUND_HOLD));
        assert_eq!(BACKGROUND_HOLD, us(1000));
        assert_eq!(background_hold(Some("2000")), Some(us(2000)));
        assert_eq!(background_hold(Some(" 250 ")), Some(us(250)));
        // With 0 no turn leaves it.
        assert_eq!(background_hold(Some(" 0 ")), None);
        // What is no time within the bounds leaves the node's own.
        for bad in ["100001", "x", ""] {
            assert_eq!(background_hold(Some(bad)), Some(BACKGROUND_HOLD), "{bad}");
        }
        // Left while messages wait, until it was left for the bound.
        assert!(holds_background(true, None, us(1000)));
        assert!(holds_background(true, Some(us(999)), us(1000)));
        assert!(!holds_background(true, Some(us(1000)), us(1000)));
        // With no message waiting it runs.
        assert!(!holds_background(false, None, us(1000)));
        assert!(!holds_background(false, Some(us(10)), us(1000)));
    }

    #[test]
    fn a_background_request_runs_with_nothing_waiting_or_past_the_bound_of_a_diagnosis() {
        let ms = Duration::from_millis;
        assert_eq!(background_age(None), None);
        assert_eq!(background_age(Some("1000")), Some(ms(1)));
        assert_eq!(background_age(Some("0")), None);
        assert_eq!(background_age(Some("1000001")), None);
        // As always without the bound: only with nothing else waiting.
        assert!(serves_background(false, ms(0), None));
        assert!(!serves_background(true, ms(900), None));
        // With it, the one that waited the bound runs although messages wait.
        assert!(!serves_background(true, ms(0), Some(ms(1))));
        assert!(serves_background(true, ms(1), Some(ms(1))));
        assert!(serves_background(false, ms(0), Some(ms(1))));
    }

    #[test]
    fn the_engine_locks_its_memory_only_for_a_diagnosis() {
        assert!(!locks_memory(None));
        assert!(locks_memory(Some(" 1 ")));
        assert!(!locks_memory(Some("0")) && !locks_memory(Some("")) && !locks_memory(Some("on")));
        assert_eq!(lock_memory_args(false), Vec::<String>::new());
        assert_eq!(pair(&lock_memory_args(true), "--lock-memory").as_deref(), Some("1"));
        // A node that is told nothing leaves the engine's memory as it was.
        assert!(!EngineConfig::default().args().iter().any(|x| x == "--lock-memory"));
    }

    #[test]
    fn the_engine_s_memory_release_changes_only_for_a_diagnosis() {
        assert_eq!(memory_release_ms(None), None);
        assert_eq!(memory_release_ms(Some(" 0 ")), Some(0));
        assert_eq!(memory_release_ms(Some("30000")), Some(30_000));
        assert_eq!(memory_release_ms(Some("off")), None);
        assert_eq!(memory_release_args(None), Vec::<String>::new());
        let a = memory_release_args(Some(0));
        assert_eq!(pair(&a, "--memory-release-period-ms").as_deref(), Some("0"));
        // Without the variable the node leaves the engine's own period.
        assert!(!EngineConfig::default().args().iter().any(|x| x == "--memory-release-period-ms"));
    }

    #[test]
    fn the_page_arrays_stay_in_small_pages_unless_the_variable_says_on() {
        assert_eq!(PAGE_ARRAY_HUGE_ENV, "TESELADB_ENGINE_PAGE_ARRAY_HUGE");
        assert!(!page_array_huge(None));
        assert!(!page_array_huge(Some("off")));
        assert!(page_array_huge(Some(" on ")));
    }

    #[test]
    fn the_engine_s_huge_pages_go_only_for_a_diagnosis() {
        assert!(!huge_pages_off(None));
        assert!(huge_pages_off(Some(" off ")));
        assert!(!huge_pages_off(Some("on")) && !huge_pages_off(Some("")));
        assert_eq!(small_pages_args(false), Vec::<String>::new());
        // Without them the engine still polls for the disk.
        let a = small_pages_args(true);
        assert!(a.iter().any(|x| x == "--overprovisioned"));
        assert_eq!(pair(&a, "--poll-aio").as_deref(), Some("1"));
    }

    #[test]
    fn the_task_quota_changes_only_for_a_diagnosis_and_within_bounds() {
        assert_eq!(task_quota_ms(None), TASK_QUOTA_MS);
        assert_eq!(task_quota_ms(Some("0.1")), "0.1");
        assert_eq!(task_quota_ms(Some(" 0.25 ")), "0.25");
        // Out of [0.05, 10] ms, or no number, leaves the default.
        assert_eq!(task_quota_ms(Some("0.01")), TASK_QUOTA_MS);
        assert_eq!(task_quota_ms(Some("11")), TASK_QUOTA_MS);
        assert_eq!(task_quota_ms(Some("x")), TASK_QUOTA_MS);
        let a = EngineConfig::default().args();
        let at = a.iter().position(|s| s == "--task-quota-ms").expect("given");
        assert_eq!(a[at + 1], task_quota_ms(std::env::var(TASK_QUOTA_ENV).ok().as_deref()));
    }

    #[test]
    fn the_idle_poll_changes_for_a_diagnosis_and_within_bounds() {
        assert_eq!(idle_poll_us(None), DEFAULT_IDLE_POLL_US);
        assert_eq!(idle_poll_us(Some(" 200 ")), 200);
        assert_eq!(idle_poll_us(Some("2000")), 2_000);
        // More than the engine's own default, or no number, leaves the node's.
        assert_eq!(idle_poll_us(Some("2001")), DEFAULT_IDLE_POLL_US);
        assert_eq!(idle_poll_us(Some("x")), DEFAULT_IDLE_POLL_US);
    }

    #[test]
    fn direct_io_reads_its_three_values() {
        for d in [DirectIo::Auto, DirectIo::On, DirectIo::Off] {
            assert_eq!(DirectIo::parse(d.as_str()), Some(d));
        }
        assert_eq!(DirectIo::parse("yes"), None);
        assert_eq!(DirectIo::default(), DirectIo::Auto);
    }

    #[test]
    fn the_start_line_names_backend_files_shards_cpus_memory_and_pages() {
        let cfg = EngineConfig {
            shards: 2,
            cpus: vec![0, 1],
            memory: Some(1024),
            hugepages: Some(PathBuf::from("/mnt/huge")),
            direct_io: DirectIo::On,
            idle_poll_us: None,
            start_limit: None,
            aio: AioShare::Node,
        };
        assert_eq!(
            cfg.describe("io_uring").to_string(),
            "engine: backend io_uring, files on, shards 2 on CPUs 0,1, memory 1024 bytes in huge \
             pages (/mnt/huge)"
        );
        let plain = EngineConfig { shards: 1, ..EngineConfig::default() };
        assert_eq!(
            plain.describe("linux-aio").to_string(),
            "engine: backend linux-aio, files auto, shards 1 not pinned, memory the engine's \
             default in ordinary pages"
        );
    }

    #[test]
    fn cpu_lists_read_as_linux_writes_them() {
        assert_eq!(parse_cpu_list("0-3,8,10-11"), Ok(vec![0, 1, 2, 3, 8, 10, 11]));
        assert_eq!(parse_cpu_list("9, 8,8,3"), Ok(vec![9, 8, 3]));
        assert!(parse_cpu_list("a").unwrap_err().contains("bad CPU list item"));
        assert!(parse_cpu_list("4-2").unwrap_err().contains("bad CPU range"));
        assert!(parse_cpu_list("1024").unwrap_err().contains("beyond 1023"));
        assert!(parse_cpu_list("").is_err());
    }

    #[test]
    fn shard_k_runs_on_the_kth_cpu_chosen() {
        let allowed = [0, 1, 2, 3, 8, 9];
        assert_eq!(shard_cpus(&Placement::Unpinned, 2, &allowed), Ok(Vec::new()));
        assert_eq!(shard_cpus(&Placement::Allowed, 3, &allowed), Ok(vec![0, 1, 2]));
        assert_eq!(shard_cpus(&Placement::Allowed, 3, &[4, 5]), Ok(Vec::new()), "overprovisioned");
        assert_eq!(shard_cpus(&Placement::Allowed, 0, &[4]), Ok(vec![4]), "at least one");
        let list = Placement::List(vec![9, 8, 3]);
        assert_eq!(shard_cpus(&list, 2, &allowed), Ok(vec![8, 9]));
        let short = shard_cpus(&list, 4, &allowed).unwrap_err();
        assert_eq!(short, "--cpu-list names 3 CPUs for 4 cores: it needs one per core");
        let outside = shard_cpus(&Placement::List(vec![0, 5]), 2, &allowed).unwrap_err();
        assert_eq!(outside, "--cpu-list: the process may not run on CPU 5");
    }

    #[test]
    fn the_default_memory_is_three_quarters_of_the_host_within_the_engine_s_grant() {
        assert_eq!(default_memory(16 << 30, u64::MAX, u64::MAX), 12 << 30);
        assert_eq!(default_memory(16 << 30, 4 << 30, u64::MAX), 3 << 30, "the cgroup's limit");
        assert_eq!(default_memory(4 << 30, u64::MAX, 2 << 30), 2 << 30, "the engine's grant");
        assert_eq!(default_memory(101, u64::MAX, u64::MAX), 75);
    }

    #[test]
    fn huge_pages_come_from_meminfo_and_the_mounts() {
        let meminfo = "MemTotal:       16000000 kB\nHugePages_Total:    1024\n\
                       HugePages_Free:      512\nHugepagesize:       2048 kB\n";
        let pages = HugePages::parse(meminfo).unwrap();
        assert_eq!(pages, HugePages { free: 512, size: 2 << 20 });
        assert_eq!(pages.bytes(), 1 << 30);
        assert_eq!(HugePages::parse("HugePages_Free: 0\nHugepagesize: 2048 kB\n"), None);
        assert_eq!(HugePages::parse("MemTotal: 1 kB\n"), None);
        let mounts =
            "proc /proc proc rw 0 0\nnone /dev/huge\\040pages hugetlbfs rw,pagesize=2M 0 0\n";
        assert_eq!(hugetlbfs_mount(mounts), Some(PathBuf::from("/dev/huge pages")));
        assert_eq!(hugetlbfs_mount("proc /proc proc rw 0 0\n"), None);
        assert_eq!(unescape_mount("a\\134b\\0"), "a\\b\\0");
    }

    #[test]
    fn memory_goes_in_huge_pages_only_when_all_of_it_fits() {
        let pages = Some(HugePages { free: 512, size: 2 << 20 });
        let at = Path::new("/dev/hugepages");
        assert_eq!(hugepages_for(1 << 30, pages, Some(at)), Ok(at.to_path_buf()));
        let short = hugepages_for(2 << 30, pages, Some(at)).unwrap_err();
        assert!(short.contains("1073741824 bytes of free huge pages"), "{short}");
        assert!(hugepages_for(1, None, Some(at)).unwrap_err().contains("no huge pages"));
        assert!(hugepages_for(1, pages, None).unwrap_err().contains("no hugetlbfs"));
    }
}
