//! Our own command line parser (contract `cli-base.md` of 001): `teseladb <subcommand>
//! [--option value]...`, with `--option=value` too. An error in the command line has exit code 2.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use teseladb_wire::commands::server_params;
use teseladb_wire::compressed::Compressor;

use crate::client_listener::DEFAULT_MAX_CONNECTIONS;
use crate::config::yaml_args;
use crate::log::{Format, Level};
use crate::tls_port::TlsMode;

/// Compressors of the clients' port without `--networkMessageCompressors` (contract
/// `cli-base.md`).
pub const DEFAULT_COMPRESSORS: [Compressor; 3] =
    [Compressor::Zstd, Compressor::Snappy, Compressor::Zlib];

/// Exit code of an error in the command line.
pub const USAGE_EXIT: i32 = 2;

/// Error in the command line (exit code [`USAGE_EXIT`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliError(pub String);

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CliError {}

fn err<T>(msg: impl Into<String>) -> Result<T, CliError> {
    Err(CliError(msg.into()))
}

/// What to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Starts a node.
    Start(Box<StartOpts>),
    /// Starts a cluster of nodes, each in a process of its own.
    Dev(DevOpts),
    /// One node of `teseladb dev`, a child process of the development cluster (not in the usage).
    DevMember(DevMember),
    /// Administers a node through its administration port (007 FR-020).
    Admin(crate::admin::AdminOpts),
    /// MCP over stdio, relayed to a node's HTTP port (019 FR-020).
    Mcp(crate::mcp_stdio::McpOpts),
    /// Prints the version.
    Version,
    /// Prints the usage.
    Help,
}

/// Options of `teseladb start`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartOpts {
    /// Data directory (`storage.dbPath`).
    pub dbpath: PathBuf,
    /// Cores (`None` = the data directory's, or the machine's logical cores for a new one).
    pub cores: Option<u16>,
    /// Address of the clients (`net.bindIp`; 006 opens it).
    pub bind_ip: String,
    /// Port of the clients (`net.port`).
    pub port: u16,
    /// Inter-node address.
    pub peer_listen: SocketAddr,
    /// The IP or host name the other nodes call this one at, with the port of `peer_listen`
    /// (`--advertise`, `teseladb.advertise`); `None`: the IP of `peer_listen`.
    pub advertise: Option<String>,
    /// Administration address (`teseladb.adminListen`; 007).
    pub admin_listen: SocketAddr,
    /// Port of the REST API and MCP (`--http-port`, `teseladb.http.port`; 019 FR-002); 0 closes
    /// it.
    pub http_port: u16,
    /// Addresses of the HTTP port (`--http-bind`, comma separated, `teseladb.http.bind`); those of
    /// `--bind_ip` without it.
    pub http_bind: String,
    /// Port of the SQL sessions (`--sql-port`, `teseladb.sql.port`; 036 FR-012); 0 closes it.
    pub sql_port: u16,
    /// The rules of who may come in by it (`--sql-hba-file`, `teseladb.sql.hbaFile`; 036 FR-002).
    pub sql_hba_file: Option<PathBuf>,
    /// The file with the password the first role gets when the cluster is made (`--sql-password-file`,
    /// `teseladb.sql.passwordFile`); without it, the one of the root user of the node.
    pub sql_password_file: Option<PathBuf>,
    /// Port of the BI tools (`--bi-port`, `teseladb.bi.port`; 025 FR-070); 0 closes it.
    pub bi_port: u16,
    /// The stack of a message of a SQL session (`--sql-stack-size`, 027 FR-015).
    pub sql_stack_size: usize,
    /// Addresses of the ports of the SQL, of the BI tools and of Flight SQL (`--sql-bind`, comma separated,
    /// `teseladb.sql.bind`); those of `--bind_ip` without it.
    pub sql_bind: String,
    /// Port of Flight SQL (`--flight-port`, `teseladb.flight.port`; 025 FR-076); 0 closes it.
    pub flight_port: u16,
    /// Inter-node addresses of nodes of an existing cluster (comma separated).
    pub join: Vec<String>,
    /// The node's tags (`--tags dc=east,rack=r1`), sorted by name, which reads with a
    /// `readPreference` match (007 FR-013).
    pub tags: Vec<(String, String)>,
    /// `--non-voting` (`teseladb.nonVoting`, 025 FR-080): the node records at start that it holds
    /// learner replicas only, which never count for a majority nor lead.
    pub non_voting: bool,
    /// `--wait-for-restore` (039 FR-006): the cluster this node founds has no databases until a backup is restored.
    pub wait_for_restore: bool,
    /// Memory the node may use (`--memory-limit`, `teseladb.memoryLimit`; 012 FR-013); `None`:
    /// three quarters of the memory the process has.
    pub memory_limit: Option<u64>,
    /// The mode of the engine's files (`--direct-io`, 012 FR-003, 023 FR-033).
    pub direct_io: teseladb_io::engine::DirectIo,
    /// How long an idle shard polls before it sleeps, in microseconds (`--idle-poll-us`,
    /// `teseladb.idlePollUs`); `None`: the node's default.
    pub idle_poll_us: Option<u32>,
    /// The interface whose IPv4 clients the port takes with AF_XDP and its own TCP stack
    /// (`--net-xdp`, 012 FR-033); `None`: the kernel's TCP only.
    pub net_xdp: Option<String>,
    /// The codec of the new blocks of every core (the block compressor option,
    /// [`BLOCK_COMPRESSOR`], 004 FR-023); `None`: the default one.
    pub block_codec: Option<teseladb_lsm::Codec>,
    /// The cores' CPUs (`--cpu-list`, 012 FR-006); `None`: the CPUs the process may use.
    pub cpu_list: Option<Vec<usize>>,
    /// The enrollment token of a node that joins without a PKI yet (013 FR-005).
    pub enroll_token: Option<Password>,
    /// `--bootstrap-dir` (013 FR-035): where a first start takes the cluster's CA and the
    /// `root` password from.
    pub bootstrap_dir: Option<PathBuf>,
    /// No TLS and no authentication.
    pub insecure: bool,
    /// `--insecure` on addresses that are not loopback.
    pub insecure_allow_remote: bool,
    /// Line format of the log.
    pub log_format: Format,
    /// Log level (`--quiet` = warnings, `--verbose` = debug).
    pub log_level: Level,
    /// YAML configuration file (FR-022).
    pub config: Option<PathBuf>,
    /// Log file (`None` = standard error).
    pub logpath: Option<PathBuf>,
    /// Append to the log file instead of replacing it.
    pub logappend: bool,
    /// Most open client connections (`--maxConns`, `net.maxIncomingConnections`; 006).
    pub max_conns: usize,
    /// Compressors of the clients' port (`--networkMessageCompressors`; 006).
    pub compressors: Vec<Compressor>,
    /// `--setParameter enableTestCommands=1`: `configureFailPoint` (006 FR-034).
    pub test_commands: bool,
    /// `--setParameter useInternalAuthzForX509=<bool>` (013 FR-033).
    pub use_internal_authz_for_x509: bool,
    /// `--keyFile` (`security.keyFile`, 013 FR-034): the key file, read and checked at start.
    pub key_file: Option<PathBuf>,
    /// `--clusterAuthMode` (`security.clusterAuthMode`, 013 FR-034), as given; checked at start.
    pub cluster_auth_mode: Option<String>,
    /// `--setParameter transactionLifetimeLimitSeconds=<n>` (008 FR-010).
    pub transaction_lifetime_secs: i64,
    /// `--setParameter maxConcurrentMultiDocumentTransactions=<n>` (008 FR-020).
    pub max_concurrent_transactions: i64,
    /// The other parameters of `--setParameter`, checked, in order (006 FR-037).
    pub startup_parameters: Vec<server_params::Startup>,
    /// `--redactClientLogData`: the clients' documents go redacted in the log (013 FR-027).
    pub redact_client_log_data: bool,
    /// `--noscripting`: no server-side JavaScript (016 FR-009).
    pub no_scripting: bool,
    /// The options as given, by name, for `getCmdLineOpts` (006).
    pub given: Vec<(String, String)>,
    /// The command line, for `getCmdLineOpts`; [`crate::run`] fills it.
    pub argv: Vec<String>,
    /// TLS of the clients' port (013 FR-007).
    pub tls: TlsOpts,
    /// Encryption at rest (013 FR-015).
    pub at_rest: crate::at_rest::AtRestOpts,
    /// The audit log (013 FR-016).
    pub audit: crate::audit_log::AuditOpts,
    /// The LDAP server of PLAIN logins (013 FR-025).
    pub ldap: crate::ldap_client::LdapOpts,
    /// `--setParameter awsSTSUrl`: the STS of AWS IAM authentication (013 FR-025).
    pub aws_sts_url: Option<String>,
    /// `--setParameter oidcIdentityProviders`: the providers of OIDC authentication (013 FR-025).
    pub oidc_providers: Option<String>,
    /// `--setParameter authenticationMechanisms`; empty, the reference server's default.
    pub mechanisms: Vec<teseladb_auth::sasl::SaslMechanism>,
    /// `--archive-url` (`teseladb.archive.url`, 025 FR-063): the cold tier's store, checked.
    pub archive_url: Option<String>,
    /// The memory and step budgets of the embeddings (026 FR-028, FR-040, FR-049).
    pub embed: EmbedOpts,
}

/// The options of the embeddings (026 `contracts/options-metrics.md`, the `teseladb.embed`
/// section of the file).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbedOpts {
    /// `--embed-query-cache-bytes`: the cache of embedded queries of each core (FR-040).
    pub query_cache_bytes_per_core: u64,
    /// `--embed-step-tokens`: the tokens one step of an embedding job takes on a reactor (FR-028).
    pub step_tokens: u32,
    /// `--embed-job-memory-bytes`: the memory of one embedding job (FR-028, FR-049).
    pub job_memory_bytes: u64,
    /// `--embed-model-memory-bytes`: the memory of the loaded models with their prepared weights,
    /// which the node locks (FR-014, FR-049).
    pub model_memory_bytes: u64,
    /// `--embed-queue-bytes`: the queue of the texts waiting for levels 2 and 3 of each core (FR-069).
    pub queue_bytes_per_core: u64,
    /// `--embed-provider-fail-after`: how long an error of the whole index that retrying does not mend lasts before
    /// the index goes `FAILED` (FR-069).
    pub provider_fail_after: std::time::Duration,
    /// `--embed-provider-allowed-networks`: the private networks, in CIDR notation, the node connects to as the
    /// endpoint of a provider (FR-079, `contracts/provider.md`, «Direcciones»).
    pub provider_allowed_networks: Vec<String>,
    /// `--inference-threads`, `--inference-cpu-list`, `--inference-cpu-quota`, `--inference-memory-bytes` and
    /// `--inference-job-threads`: the inference threads of the models of level 2 (FR-082, FR-124).
    pub inference: crate::inference_pool::PoolOpts,
}

impl Default for EmbedOpts {
    fn default() -> Self {
        EmbedOpts {
            query_cache_bytes_per_core: EMBED_QUERY_CACHE.default,
            step_tokens: EMBED_STEP_TOKENS_DEFAULT,
            job_memory_bytes: EMBED_JOB_MEMORY.default,
            model_memory_bytes: EMBED_MODEL_MEMORY.default,
            queue_bytes_per_core: EMBED_QUEUE.default,
            provider_fail_after: EMBED_PROVIDER_FAIL_AFTER_DEFAULT,
            provider_allowed_networks: Vec::new(),
            inference: crate::inference_pool::PoolOpts::default(),
        }
    }
}

/// A size option: its name, its default and its limits, in bytes.
pub(crate) struct SizeOption {
    pub(crate) name: &'static str,
    default: u64,
    min: u64,
    max: u64,
}

const KIB: u64 = 1 << 10;
const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
const TIB: u64 = 1 << 40;

/// `--embed-query-cache-bytes`: 16 MiB per core by default, from 64 KiB to 4 GiB.
const EMBED_QUERY_CACHE: SizeOption =
    SizeOption { name: "embed-query-cache-bytes", default: 16 * MIB, min: 64 * KIB, max: 4 * GIB };
/// `--embed-job-memory-bytes`: 1 MiB by default, from 64 KiB to 64 MiB.
const EMBED_JOB_MEMORY: SizeOption =
    SizeOption { name: "embed-job-memory-bytes", default: MIB, min: 64 * KIB, max: 64 * MIB };
/// `--embed-model-memory-bytes`: 512 MiB by default, from 16 MiB to 1 TiB.
const EMBED_MODEL_MEMORY: SizeOption =
    SizeOption { name: "embed-model-memory-bytes", default: 512 * MIB, min: 16 * MIB, max: TIB };
/// `--embed-step-tokens <n>`.
pub(crate) const EMBED_STEP_TOKENS: &str = "embed-step-tokens";
/// The tokens of a step by default.
const EMBED_STEP_TOKENS_DEFAULT: u32 = 512;
/// The fewest tokens a step takes: fewer would spend the step on its own bookkeeping.
const EMBED_STEP_TOKENS_MIN: u32 = 16;
/// The most tokens a step takes: the longest input of the models of the catalog.
const EMBED_STEP_TOKENS_MAX: u32 = 8192;
/// `--embed-query-cache-bytes <bytes>`.
pub(crate) const EMBED_QUERY_CACHE_BYTES: &str = EMBED_QUERY_CACHE.name;
/// `--embed-job-memory-bytes <bytes>`.
pub(crate) const EMBED_JOB_MEMORY_BYTES: &str = EMBED_JOB_MEMORY.name;
/// `--embed-model-memory-bytes <bytes>`.
pub(crate) const EMBED_MODEL_MEMORY_BYTES: &str = EMBED_MODEL_MEMORY.name;
/// `--embed-queue-bytes`: 64 MiB per core by default, from 1 MiB, a batch of texts, to 16 GiB.
const EMBED_QUEUE: SizeOption =
    SizeOption { name: "embed-queue-bytes", default: 64 * MIB, min: MIB, max: 16 * GIB };
/// `--embed-queue-bytes <bytes>`.
pub(crate) const EMBED_QUEUE_BYTES: &str = EMBED_QUEUE.name;
/// `--embed-provider-fail-after <90s|30m|1h|2d>`.
pub(crate) const EMBED_PROVIDER_FAIL_AFTER: &str = "embed-provider-fail-after";
/// 15 minutes by default.
const EMBED_PROVIDER_FAIL_AFTER_DEFAULT: std::time::Duration =
    std::time::Duration::from_secs(15 * 60);
/// From 1 minute, under which a provider's short outage fails the index, to 7 days.
const EMBED_PROVIDER_FAIL_AFTER_RANGE: (u64, u64, &str, &str) = (60, 7 * 86_400, "1m", "7d");
/// `--embed-provider-allowed-networks <cidr>,...`.
pub(crate) const EMBED_PROVIDER_ALLOWED_NETWORKS: &str = "embed-provider-allowed-networks";

/// `90`, `90s`, `30m`, `1h` or `2d` in seconds.
fn duration_secs(text: &str) -> Option<u64> {
    let (n, unit) = match text.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => text.split_at(i),
        None => (text, "s"),
    };
    let n: u64 = n.parse().ok()?;
    let per = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        _ => return None,
    };
    n.checked_mul(per)
}

/// `--embed-provider-fail-after`, its default without it.
fn fail_after(o: &Opts) -> Result<std::time::Duration, CliError> {
    let Some(v) = o.get(EMBED_PROVIDER_FAIL_AFTER) else {
        return Ok(EMBED_PROVIDER_FAIL_AFTER_DEFAULT);
    };
    let name = EMBED_PROVIDER_FAIL_AFTER;
    let secs =
        duration_secs(v).ok_or_else(|| CliError(format!("--{name}: `{v}` is not a duration")))?;
    let (min, max, min_text, max_text) = EMBED_PROVIDER_FAIL_AFTER_RANGE;
    if !(min..=max).contains(&secs) {
        return err(format!("--{name}: `{v}` ({min_text} to {max_text})"));
    }
    Ok(std::time::Duration::from_secs(secs))
}

/// `--embed-provider-allowed-networks`: each network in CIDR notation, as it came.
fn allowed_networks(o: &Opts) -> Result<Vec<String>, CliError> {
    let Some(v) = o.get(EMBED_PROVIDER_ALLOWED_NETWORKS) else { return Ok(Vec::new()) };
    let name = EMBED_PROVIDER_ALLOWED_NETWORKS;
    v.split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| match teseladb_auth::restrictions::cidr(n) {
            Some(_) if n.contains('/') => Ok(n.to_owned()),
            _ => err(format!("--{name}: `{n}` is not a network in CIDR notation")),
        })
        .collect()
}

/// `bytes` with the largest unit of `--memory-limit` that divides it.
fn size_text(bytes: u64) -> String {
    [(TIB, "T"), (GIB, "G"), (MIB, "M"), (KIB, "K")]
        .iter()
        .find(|(unit, _)| bytes.is_multiple_of(*unit))
        .map_or_else(|| bytes.to_string(), |(unit, suffix)| format!("{}{suffix}", bytes / unit))
}

/// The value of size option `opt`, its default without it.
fn size_option(o: &Opts, opt: &SizeOption) -> Result<u64, CliError> {
    let Some(v) = o.get(opt.name) else { return Ok(opt.default) };
    let name = opt.name;
    let n = crate::memory::parse_size(v).map_err(|e| CliError(format!("--{name}: {e}")))?;
    if !(opt.min..=opt.max).contains(&n) {
        let (min, max) = (size_text(opt.min), size_text(opt.max));
        return err(format!("--{name}: `{v}` ({min} to {max})"));
    }
    Ok(n)
}

/// The options of the embeddings.
fn embed_opts(o: &Opts) -> Result<EmbedOpts, CliError> {
    let step_tokens = match o.get(EMBED_STEP_TOKENS) {
        None => EMBED_STEP_TOKENS_DEFAULT,
        Some(v) => match v.parse::<u32>() {
            Ok(n) if (EMBED_STEP_TOKENS_MIN..=EMBED_STEP_TOKENS_MAX).contains(&n) => n,
            _ => {
                return err(format!(
                    "--{EMBED_STEP_TOKENS}: `{v}` ({EMBED_STEP_TOKENS_MIN} to {EMBED_STEP_TOKENS_MAX})"
                ));
            }
        },
    };
    Ok(EmbedOpts {
        query_cache_bytes_per_core: size_option(o, &EMBED_QUERY_CACHE)?,
        step_tokens,
        job_memory_bytes: size_option(o, &EMBED_JOB_MEMORY)?,
        model_memory_bytes: size_option(o, &EMBED_MODEL_MEMORY)?,
        queue_bytes_per_core: size_option(o, &EMBED_QUEUE)?,
        provider_fail_after: fail_after(o)?,
        provider_allowed_networks: allowed_networks(o)?,
        inference: inference_opts(o)?,
    })
}

/// `--inference-threads <n>`.
pub(crate) const INFERENCE_THREADS: &str = "inference-threads";
/// `--inference-cpu-list <list>`.
pub(crate) const INFERENCE_CPU_LIST: &str = "inference-cpu-list";
/// `--inference-cpu-quota <percent>`.
pub(crate) const INFERENCE_CPU_QUOTA: &str = "inference-cpu-quota";
/// `--inference-job-threads <n>`.
pub(crate) const INFERENCE_JOB_THREADS: &str = "inference-job-threads";
/// `--inference-memory-bytes`: 1 GiB by default, from 1 MiB to 1 TiB, without the weights.
const INFERENCE_MEMORY: SizeOption =
    SizeOption { name: "inference-memory-bytes", default: GIB, min: MIB, max: TIB };
/// `--inference-memory-bytes <bytes>`.
pub(crate) const INFERENCE_MEMORY_BYTES: &str = INFERENCE_MEMORY.name;

/// The whole number of option `name` within `min..=max`, `default` without it.
fn count_option(
    o: &Opts,
    name: &str,
    default: usize,
    (min, max): (usize, usize),
) -> Result<usize, CliError> {
    let Some(v) = o.get(name) else { return Ok(default) };
    match v.trim().parse::<usize>() {
        Ok(n) if (min..=max).contains(&n) => Ok(n),
        _ => err(format!("--{name}: `{v}` ({min} to {max})")),
    }
}

/// The options of the inference threads (FR-082, FR-124).
fn inference_opts(o: &Opts) -> Result<crate::inference_pool::PoolOpts, CliError> {
    use crate::inference_pool::{MOST_THREADS, PoolOpts};
    let defaults = PoolOpts::default();
    let cpu_list = match o.get(INFERENCE_CPU_LIST).map(str::trim) {
        None | Some("") => Vec::new(),
        Some(v) => teseladb_io::engine::options::parse_cpu_list(v)
            .map_err(|e| CliError(format!("--{INFERENCE_CPU_LIST}: {e}")))?,
    };
    let quota = match o.get(INFERENCE_CPU_QUOTA) {
        None => defaults.cpu_quota_percent,
        Some(v) => match v.trim().trim_end_matches('%').parse::<u32>() {
            Ok(n) if (1..=100).contains(&n) => n,
            _ => return err(format!("--{INFERENCE_CPU_QUOTA}: `{v}` (1 % to 100 %)")),
        },
    };
    Ok(PoolOpts {
        threads: count_option(o, INFERENCE_THREADS, defaults.threads, (0, MOST_THREADS))?,
        cpu_list,
        cpu_quota_percent: quota,
        memory_bytes: size_option(o, &INFERENCE_MEMORY)?,
        job_threads: count_option(
            o,
            INFERENCE_JOB_THREADS,
            defaults.job_threads,
            (1, MOST_THREADS),
        )?,
        queue_jobs: defaults.queue_jobs,
    })
}

/// `--archive-url <s3://bucket/prefix?region=r | file:///path>`: the cold tier's store.
pub const ARCHIVE_URL: &str = "archive-url";

/// `--tlsMode`.
pub const TLS_MODE: &str = "tlsMode";
/// `--http-port`.
pub const HTTP_PORT: &str = "http-port";
/// The block compressor option (004 FR-023): the codec of the new blocks, with the reference
/// server's name.
pub const BLOCK_COMPRESSOR: &str = teseladb_names::OPTION_BLOCK_COMPRESSOR;
/// `--http-bind`.
pub const HTTP_BIND: &str = "http-bind";
/// `--non-voting` (025 FR-080).
pub const NON_VOTING: &str = "non-voting";
/// `--wait-for-restore` (039 FR-006).
pub const WAIT_FOR_RESTORE: &str = "wait-for-restore";
/// `--sql-stack-size`: the stack a message of a SQL session runs on (027 FR-015).
pub(crate) const SQL_STACK_SIZE: SizeOption = SizeOption {
    name: "sql-stack-size",
    default: crate::sql_thread::DEFAULT_STACK as u64,
    min: crate::sql_thread::STACK_SIZES.0 as u64,
    max: crate::sql_thread::STACK_SIZES.1 as u64,
};
/// `--sql-port` (036 FR-012).
pub const SQL_PORT: &str = "sql-port";
/// `--sql-hba-file` (036 FR-002).
pub const SQL_HBA_FILE: &str = "sql-hba-file";
/// `--sql-password-file` (036 FR-002).
pub const SQL_PASSWORD_FILE: &str = "sql-password-file";
/// `--bi-port` (025 FR-070).
pub const BI_PORT: &str = "bi-port";
/// `--sql-bind` (025 FR-070).
pub const SQL_BIND: &str = "sql-bind";
/// `--flight-port` (025 FR-076).
pub const FLIGHT_PORT: &str = "flight-port";
/// `--tlsCertificateKeyFile`.
pub const TLS_CERTIFICATE_KEY_FILE: &str = "tlsCertificateKeyFile";
/// `--tlsPublicCertificateKeyFile`: the chain served by SNI to the names of its certificate (013
/// FR-037, D-142).
pub const TLS_PUBLIC_CERTIFICATE_KEY_FILE: &str = "tlsPublicCertificateKeyFile";
/// `--enroll-token`.
pub const ENROLL_TOKEN: &str = "enroll-token";
/// `--bootstrap-dir` (013 FR-035).
pub const BOOTSTRAP_DIR: &str = "bootstrap-dir";
/// `--tlsCertificateKeyFilePassword`.
pub const TLS_CERTIFICATE_KEY_FILE_PASSWORD: &str = "tlsCertificateKeyFilePassword";
/// `--tlsCAFile`.
pub const TLS_CA_FILE: &str = "tlsCAFile";
/// `--tlsCRLFile`.
pub const TLS_CRL_FILE: &str = "tlsCRLFile";
/// `--tlsAllowConnectionsWithoutCertificates`.
pub const TLS_ALLOW_WITHOUT_CERTIFICATES: &str = "tlsAllowConnectionsWithoutCertificates";
/// `--tlsFIPSMode` (013 FR-029).
pub const TLS_FIPS_MODE: &str = "tlsFIPSMode";
/// What the reference server 9.0.4 says when `authenticationMechanisms` names SCRAM-SHA-1 in FIPS
/// mode.
pub const SCRAM_SHA1_FIPS: &str = "SCRAM-SHA-1 is not allowed in FIPS mode.";
/// `--redactClientLogData` (013 FR-027).
pub const REDACT_CLIENT_LOG_DATA: &str = "redactClientLogData";
/// `--noscripting` (016 FR-009).
pub const NO_SCRIPTING: &str = "noscripting";
/// `security.javascriptEnabled` of the configuration file (016 FR-009).
pub const JAVASCRIPT_ENABLED: &str = "javascriptEnabled";
/// `--enableEncryption`.
pub const ENABLE_ENCRYPTION: &str = "enableEncryption";
/// `--encryptionKeyFile`.
pub const ENCRYPTION_KEY_FILE: &str = "encryptionKeyFile";
/// `--encryptionCipherMode`.
pub const ENCRYPTION_CIPHER_MODE: &str = "encryptionCipherMode";
/// `--kmipServerName`.
pub const KMIP_SERVER_NAME: &str = "kmipServerName";
/// `--kmipPort`.
pub const KMIP_PORT: &str = "kmipPort";
/// `--kmipServerCAFile`.
pub const KMIP_SERVER_CA_FILE: &str = "kmipServerCAFile";
/// `--kmipClientCertificateFile`.
pub const KMIP_CLIENT_CERTIFICATE_FILE: &str = "kmipClientCertificateFile";
/// `--kmipClientCertificatePassword`.
pub const KMIP_CLIENT_CERTIFICATE_PASSWORD: &str = "kmipClientCertificatePassword";
/// `--kmipKeyIdentifier`.
pub const KMIP_KEY_IDENTIFIER: &str = "kmipKeyIdentifier";
/// `--kmipRotateMasterKey`.
pub const KMIP_ROTATE_MASTER_KEY: &str = "kmipRotateMasterKey";
/// `--kmipConnectRetries`.
pub const KMIP_CONNECT_RETRIES: &str = "kmipConnectRetries";
/// `--kmipConnectTimeoutMS`.
pub const KMIP_CONNECT_TIMEOUT_MS: &str = "kmipConnectTimeoutMS";
/// `--kmipKeyStatePollingSeconds`.
pub const KMIP_KEY_STATE_POLLING_SECONDS: &str = "kmipKeyStatePollingSeconds";
/// `--kmipActivateKeys`.
pub const KMIP_ACTIVATE_KEYS: &str = "kmipActivateKeys";
/// `--kmipUseLegacyProtocol`.
pub const KMIP_USE_LEGACY_PROTOCOL: &str = "kmipUseLegacyProtocol";
/// `--ldapServers`.
pub const LDAP_SERVERS: &str = "ldapServers";
/// `--ldapTransportSecurity`.
pub const LDAP_TRANSPORT_SECURITY: &str = "ldapTransportSecurity";
/// `--ldapBindMethod`.
pub const LDAP_BIND_METHOD: &str = "ldapBindMethod";
/// `--ldapQueryUser`.
pub const LDAP_QUERY_USER: &str = "ldapQueryUser";
/// `--ldapQueryPassword`.
pub const LDAP_QUERY_PASSWORD: &str = "ldapQueryPassword";
/// `--ldapUserToDNMapping`.
pub const LDAP_USER_TO_DN_MAPPING: &str = "ldapUserToDNMapping";
/// `--ldapTimeoutMS`.
pub const LDAP_TIMEOUT_MS: &str = "ldapTimeoutMS";
/// `--ldapAuthzQueryTemplate`.
pub const LDAP_AUTHZ_QUERY_TEMPLATE: &str = "ldapAuthzQueryTemplate";
/// `--setParameter ldapUserCacheInvalidationInterval=<seconds>`.
pub const LDAP_CACHE_INTERVAL: &str = "ldapUserCacheInvalidationInterval";
/// Its bounds, as the reference server 9.0.4 checks them.
const LDAP_CACHE_INTERVAL_MAX: u64 = 86_400;
/// `--keyFile` (013 FR-034).
pub const KEY_FILE: &str = "keyFile";
/// `--clusterAuthMode` (013 FR-034).
pub const CLUSTER_AUTH_MODE: &str = "clusterAuthMode";
/// `--auditDestination`.
pub const AUDIT_DESTINATION: &str = "auditDestination";
/// `--auditFormat`.
pub const AUDIT_FORMAT: &str = "auditFormat";
/// `--auditPath`.
pub const AUDIT_PATH: &str = "auditPath";
/// `--auditFilter`.
pub const AUDIT_FILTER: &str = "auditFilter";
/// `--auditRuntimeConfiguration` (013 FR-031).
pub const AUDIT_RUNTIME_CONFIGURATION: &str = "auditRuntimeConfiguration";
/// `--auditSchema` (013 FR-031).
pub const AUDIT_SCHEMA: &str = "auditSchema";
/// `--auditLocalKeyFile` (013 FR-031).
pub const AUDIT_LOCAL_KEY_FILE: &str = "auditLocalKeyFile";
/// `--auditEncryptionKeyUID` (013 FR-031).
pub const AUDIT_ENCRYPTION_KEY_UID: &str = "auditEncryptionKeyUID";
/// `--auditCompressionMode` (013 FR-031).
pub const AUDIT_COMPRESSION_MODE: &str = "auditCompressionMode";
/// `--setParameter auditAuthorizationSuccess=<bool>` (013 FR-016).
pub const AUDIT_AUTHORIZATION_SUCCESS: &str = "auditAuthorizationSuccess";
/// What `getCmdLineOpts` shows instead of a password, as the reference server does.
pub const REDACTED_PASSWORD: &str = "<password>";

/// A password given on the command line, hidden from debug output.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Password(pub String);

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED_PASSWORD)
    }
}

impl From<&str> for Password {
    fn from(s: &str) -> Password {
        Password(s.to_owned())
    }
}

/// The TLS options of `teseladb start` (013 FR-007, contract `cli-base.md`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TlsOpts {
    /// `--tlsMode`; `None` is `requireTLS`.
    pub mode: Option<TlsMode>,
    /// `--tlsCertificateKeyFile`: the port's chain and key; `None` takes the PKI's.
    pub certificate_key_file: Option<PathBuf>,
    /// `--tlsPublicCertificateKeyFile`: a chain and key served to the clients that ask by SNI for
    /// one of the DNS names of its certificate (013 FR-037).
    pub public_certificate_key_file: Option<PathBuf>,
    /// `--tlsCertificateKeyFilePassword`.
    pub certificate_key_file_password: Option<Password>,
    /// `--tlsCAFile`: with it, clients send certificates signed by these CAs.
    pub ca_file: Option<PathBuf>,
    /// `--tlsCRLFile`.
    pub crl_file: Option<PathBuf>,
    /// `--tlsAllowConnectionsWithoutCertificates`.
    pub allow_without_certificates: bool,
    /// `--tlsFIPSMode`: every port and outbound client keeps only FIPS-approved algorithms.
    pub fips_mode: bool,
    /// `--setParameter ocspEnabled=false`: no OCSP stapling (013 FR-031; on by default).
    pub ocsp_disabled: bool,
}

fn tls_opts(o: &Opts) -> Result<TlsOpts, CliError> {
    let mode = match o.get(TLS_MODE) {
        None => None,
        Some(v) => Some(TlsMode::parse(v).ok_or_else(|| {
            CliError(format!(
                "--{TLS_MODE}: expected disabled, allowTLS, preferTLS or requireTLS, got `{v}`"
            ))
        })?),
    };
    Ok(TlsOpts {
        mode,
        certificate_key_file: o.path(TLS_CERTIFICATE_KEY_FILE),
        public_certificate_key_file: o.path(TLS_PUBLIC_CERTIFICATE_KEY_FILE),
        certificate_key_file_password: o.get(TLS_CERTIFICATE_KEY_FILE_PASSWORD).map(Password::from),
        ca_file: o.path(TLS_CA_FILE),
        crl_file: o.path(TLS_CRL_FILE),
        allow_without_certificates: o.flag(TLS_ALLOW_WITHOUT_CERTIFICATES)?,
        fips_mode: o.flag(TLS_FIPS_MODE)?,
        ocsp_disabled: !ocsp_enabled(o)?,
    })
}

/// Options of `teseladb dev`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DevOpts {
    /// Nodes of the development cluster.
    pub nodes: u16,
    /// Cores of each node.
    pub cores: u16,
    /// Clients' port of the first node; node `k` listens on this one plus `k` (0: ports the
    /// system chooses).
    pub port: u16,
    /// `--setParameter enableTestCommands=1`: `configureFailPoint`, for the drivers'
    /// specification tests (002 T043).
    pub test_commands: bool,
}

/// The subcommand `teseladb dev` runs each node of its cluster with, in a child process.
pub const DEV_MEMBER: &str = "dev-member";

/// Options of a node of `teseladb dev` (`teseladb dev-member`): the cluster's options, which node
/// it is, whom it joins and the seed of its elections.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevMember {
    /// The development cluster's options.
    pub dev: DevOpts,
    /// Which node of the cluster it is, from 0 (`--member`).
    pub member: u16,
    /// Inter-node addresses of the cluster to join (`--join`); none: it creates the cluster.
    pub join: Vec<String>,
    /// Seed of the elections (`--seed`); `None`: random.
    pub seed: Option<u64>,
}

/// One option of a subcommand: its name and whether it is a flag (it takes no value).
type Spec = (&'static str, bool);

/// `--net-xdp <interface>` (012 FR-033).
pub(crate) const NET_XDP: &str = "net-xdp";
/// `--idle-poll-us <µs>`: how long an idle shard polls before it sleeps.
pub(crate) const IDLE_POLL_US: &str = "idle-poll-us";
/// The longest idle poll `--idle-poll-us` takes: one second.
const MAX_IDLE_POLL_US: u32 = 1_000_000;
const VALUE: bool = false;
const FLAG: bool = true;

const START: &[Spec] = &[
    ("dbpath", VALUE),
    ("cores", VALUE),
    ("memory-limit", VALUE),
    ("direct-io", VALUE),
    (IDLE_POLL_US, VALUE),
    (NET_XDP, VALUE),
    (BLOCK_COMPRESSOR, VALUE),
    ("cpu-list", VALUE),
    ("bind_ip", VALUE),
    ("port", VALUE),
    ("peer-listen", VALUE),
    ("advertise", VALUE),
    ("admin-listen", VALUE),
    (HTTP_PORT, VALUE),
    (HTTP_BIND, VALUE),
    (SQL_PORT, VALUE),
    (SQL_HBA_FILE, VALUE),
    (SQL_PASSWORD_FILE, VALUE),
    (BI_PORT, VALUE),
    (SQL_STACK_SIZE.name, VALUE),
    (SQL_BIND, VALUE),
    (FLIGHT_PORT, VALUE),
    ("join", VALUE),
    ("tags", VALUE),
    (NON_VOTING, FLAG),
    (WAIT_FOR_RESTORE, FLAG),
    (ENROLL_TOKEN, VALUE),
    (BOOTSTRAP_DIR, VALUE),
    ("insecure", FLAG),
    ("insecure-allow-remote", FLAG),
    (ARCHIVE_URL, VALUE),
    (EMBED_QUERY_CACHE_BYTES, VALUE),
    (EMBED_STEP_TOKENS, VALUE),
    (EMBED_JOB_MEMORY_BYTES, VALUE),
    (EMBED_MODEL_MEMORY_BYTES, VALUE),
    (EMBED_QUEUE_BYTES, VALUE),
    (EMBED_PROVIDER_FAIL_AFTER, VALUE),
    (EMBED_PROVIDER_ALLOWED_NETWORKS, VALUE),
    (INFERENCE_THREADS, VALUE),
    (INFERENCE_CPU_LIST, VALUE),
    (INFERENCE_CPU_QUOTA, VALUE),
    (INFERENCE_MEMORY_BYTES, VALUE),
    (INFERENCE_JOB_THREADS, VALUE),
    ("log-format", VALUE),
    ("config", VALUE),
    ("logpath", VALUE),
    ("logappend", FLAG),
    ("quiet", FLAG),
    ("verbose", FLAG),
    ("maxConns", VALUE),
    ("networkMessageCompressors", VALUE),
    (SET_PARAMETER, VALUE),
    (TLS_MODE, VALUE),
    (TLS_CERTIFICATE_KEY_FILE, VALUE),
    (TLS_CERTIFICATE_KEY_FILE_PASSWORD, VALUE),
    (TLS_PUBLIC_CERTIFICATE_KEY_FILE, VALUE),
    (TLS_CA_FILE, VALUE),
    (TLS_CRL_FILE, VALUE),
    (TLS_ALLOW_WITHOUT_CERTIFICATES, FLAG),
    (TLS_FIPS_MODE, FLAG),
    (KEY_FILE, VALUE),
    (CLUSTER_AUTH_MODE, VALUE),
    (REDACT_CLIENT_LOG_DATA, FLAG),
    (NO_SCRIPTING, FLAG),
    (JAVASCRIPT_ENABLED, VALUE),
    (ENABLE_ENCRYPTION, FLAG),
    (ENCRYPTION_KEY_FILE, VALUE),
    (ENCRYPTION_CIPHER_MODE, VALUE),
    (KMIP_SERVER_NAME, VALUE),
    (KMIP_PORT, VALUE),
    (KMIP_SERVER_CA_FILE, VALUE),
    (KMIP_CLIENT_CERTIFICATE_FILE, VALUE),
    (KMIP_CLIENT_CERTIFICATE_PASSWORD, VALUE),
    (KMIP_KEY_IDENTIFIER, VALUE),
    (KMIP_ROTATE_MASTER_KEY, FLAG),
    (KMIP_CONNECT_RETRIES, VALUE),
    (KMIP_CONNECT_TIMEOUT_MS, VALUE),
    (KMIP_KEY_STATE_POLLING_SECONDS, VALUE),
    (KMIP_ACTIVATE_KEYS, VALUE),
    (KMIP_USE_LEGACY_PROTOCOL, VALUE),
    (AUDIT_DESTINATION, VALUE),
    (AUDIT_FORMAT, VALUE),
    (AUDIT_PATH, VALUE),
    (AUDIT_FILTER, VALUE),
    (AUDIT_RUNTIME_CONFIGURATION, VALUE),
    (AUDIT_SCHEMA, VALUE),
    (AUDIT_LOCAL_KEY_FILE, VALUE),
    (AUDIT_COMPRESSION_MODE, VALUE),
    (AUDIT_ENCRYPTION_KEY_UID, VALUE),
    (LDAP_SERVERS, VALUE),
    (LDAP_TRANSPORT_SECURITY, VALUE),
    (LDAP_BIND_METHOD, VALUE),
    (LDAP_QUERY_USER, VALUE),
    (LDAP_QUERY_PASSWORD, VALUE),
    (LDAP_USER_TO_DN_MAPPING, VALUE),
    (LDAP_TIMEOUT_MS, VALUE),
    (LDAP_AUTHZ_QUERY_TEMPLATE, VALUE),
];

/// The LDAP options (013 FR-025).
fn ldap_opts(o: &Opts, fips: bool) -> Result<crate::ldap_client::LdapOpts, CliError> {
    let get = |name| o.get(name).map(str::to_owned);
    let timeout_ms = match o.get(LDAP_TIMEOUT_MS) {
        None => None,
        Some(v) => Some(v.parse().map_err(|_| {
            CliError(format!("--{LDAP_TIMEOUT_MS}: expected milliseconds, got `{v}`"))
        })?),
    };
    let opts = crate::ldap_client::LdapOpts {
        servers: get(LDAP_SERVERS),
        transport: get(LDAP_TRANSPORT_SECURITY),
        bind_method: get(LDAP_BIND_METHOD),
        query_user: get(LDAP_QUERY_USER),
        query_password: o.get(LDAP_QUERY_PASSWORD).map(Password::from),
        mapping: get(LDAP_USER_TO_DN_MAPPING),
        timeout_ms,
        authz_query_template: get(LDAP_AUTHZ_QUERY_TEMPLATE),
        cache_interval_secs: cache_interval(o)?,
        fips,
    };
    Ok(opts)
}

/// `--setParameter ldapUserCacheInvalidationInterval`, with the reference server's messages.
fn cache_interval(o: &Opts) -> Result<Option<u64>, CliError> {
    let mut out = None;
    for v in set_parameters(o, LDAP_CACHE_INTERVAL) {
        let secs: u64 = v.parse().map_err(|_| {
            CliError(format!("{LDAP_CACHE_INTERVAL} must be a numeric value, '{v}' provided"))
        })?;
        if !(1..=LDAP_CACHE_INTERVAL_MAX).contains(&secs) {
            return err(format!(
                "{LDAP_CACHE_INTERVAL} must be between 1 and {LDAP_CACHE_INTERVAL_MAX} (24 hours)"
            ));
        }
        out = Some(secs);
    }
    Ok(out)
}

/// The audit options (013 FR-016), refused with the reference server's messages.
fn audit_opts(o: &Opts, fips: bool) -> Result<crate::audit_log::AuditOpts, CliError> {
    let get = |name| o.get(name).map(str::to_owned);
    let opts = crate::audit_log::AuditOpts {
        destination: get(AUDIT_DESTINATION),
        format: get(AUDIT_FORMAT),
        path: get(AUDIT_PATH),
        filter: get(AUDIT_FILTER),
        runtime_configuration: bool_value(o, AUDIT_RUNTIME_CONFIGURATION, false)?,
        schema: get(AUDIT_SCHEMA),
        authorization_success: authorization_success(o)?,
        local_key_file: get(AUDIT_LOCAL_KEY_FILE),
        compression_mode: get(AUDIT_COMPRESSION_MODE),
        encryption_key_uid: get(AUDIT_ENCRYPTION_KEY_UID),
        // The audit log reaches the KMIP server with the options of encryption at rest, which
        // it needs whether or not the data are encrypted.
        kmip: kmip_opts(o, fips)?,
    };
    opts.config().map_err(CliError)?;
    Ok(opts)
}

/// `--setParameter ocspEnabled=<bool>` (013 FR-031): on by default.
pub const OCSP_ENABLED: &str = "ocspEnabled";

fn ocsp_enabled(o: &Opts) -> Result<bool, CliError> {
    let mut on = true;
    for v in set_parameters(o, OCSP_ENABLED) {
        on = match v {
            "true" | "1" => true,
            "false" | "0" => false,
            other => {
                return err(format!(
                    "Bad value for parameter \"{OCSP_ENABLED}\": {OCSP_ENABLED} expects bool, got '{other}'"
                ));
            }
        };
    }
    Ok(on)
}

/// `--setParameter useInternalAuthzForX509` (013 FR-033).
const USE_INTERNAL_AUTHZ_FOR_X509: &str =
    teseladb_wire::commands::server_params::USE_INTERNAL_AUTHZ_FOR_X509;

/// `--setParameter useInternalAuthzForX509=<bool>`: `true`, `false`, `1` or `0`, as the reference
/// server 9.0.4 takes it (measured); false by default.
fn use_internal_authz_for_x509(o: &Opts) -> Result<bool, CliError> {
    let mut on = false;
    for v in set_parameters(o, USE_INTERNAL_AUTHZ_FOR_X509) {
        on = match v {
            "true" | "1" => true,
            "false" | "0" => false,
            _ => {
                return err(format!(
                    "Bad value for parameter \"{USE_INTERNAL_AUTHZ_FOR_X509}\": Value is not a valid boolean"
                ));
            }
        };
    }
    Ok(on)
}

/// `--setParameter auditAuthorizationSuccess=<bool>`, refused with the reference server's message
/// when it is not a boolean (measured).
fn authorization_success(o: &Opts) -> Result<Option<bool>, CliError> {
    let mut out = None;
    for v in set_parameters(o, AUDIT_AUTHORIZATION_SUCCESS) {
        out = Some(match v {
            "true" | "1" => true,
            "false" | "0" => false,
            other => {
                return err(format!(
                    "Bad value for parameter \"{AUDIT_AUTHORIZATION_SUCCESS}\": {AUDIT_AUTHORIZATION_SUCCESS} expects bool, got '{other}'"
                ));
            }
        });
    }
    Ok(out)
}

/// The options of encryption at rest; a key file or a cipher mode without `--enableEncryption`
/// is refused, as the reference server refuses them.
fn at_rest_opts(o: &Opts, fips: bool) -> Result<crate::at_rest::AtRestOpts, CliError> {
    use teseladb_crypto::at_rest::CipherMode;
    let enable = o.flag(ENABLE_ENCRYPTION)?;
    let mode = match o.get(ENCRYPTION_CIPHER_MODE) {
        None => CipherMode::Cbc,
        Some(v) => CipherMode::parse(v).ok_or_else(|| {
            CliError(format!(
                "--{ENCRYPTION_CIPHER_MODE}: expected AES256-CBC or AES256-GCM, got `{v}`"
            ))
        })?,
    };
    let key_file = o.path(ENCRYPTION_KEY_FILE);
    if !enable && (key_file.is_some() || o.get(ENCRYPTION_CIPHER_MODE).is_some()) {
        return err(format!(
            "--{ENCRYPTION_KEY_FILE} and --{ENCRYPTION_CIPHER_MODE} need --{ENABLE_ENCRYPTION}"
        ));
    }
    // Without --enableEncryption the reference server takes the KMIP options and does not use them.
    let kmip = kmip_opts(o, fips)?.filter(|_| enable);
    if key_file.is_some() && kmip.is_some() {
        return err(
            "Must specify either an encryption key file or a KMIP server when enabling file encryption",
        );
    }
    Ok(crate::at_rest::AtRestOpts { enable, key_file, mode, kmip })
}

/// A boolean option with a value, `default` without it.
fn bool_value(o: &Opts, name: &str, default: bool) -> Result<bool, CliError> {
    if o.get(name).is_none() { Ok(default) } else { o.flag(name) }
}

/// The KMIP options (013 FR-028); `None` without `--kmipServerName`.
fn kmip_opts(o: &Opts, fips: bool) -> Result<Option<crate::kmip::KmipOpts>, CliError> {
    use crate::kmip::{DEFAULT_CONNECT_TIMEOUT, DEFAULT_POLLING, DEFAULT_PORT, KmipOpts};
    let servers = o.list(KMIP_SERVER_NAME);
    if servers.is_empty() {
        return Ok(None);
    }
    let polling = match o.parse::<i64>(KMIP_KEY_STATE_POLLING_SECONDS, 0)? {
        0 if o.get(KMIP_KEY_STATE_POLLING_SECONDS).is_none() => Some(DEFAULT_POLLING),
        -1 => None,
        s if s > 0 => Some(std::time::Duration::from_secs(s.unsigned_abs())),
        s => {
            return err(format!(
                "--{KMIP_KEY_STATE_POLLING_SECONDS}: expected -1 or a positive number of seconds, got {s}"
            ));
        }
    };
    let timeout_ms = o.parse::<u64>(KMIP_CONNECT_TIMEOUT_MS, 0)?;
    Ok(Some(KmipOpts {
        servers,
        port: o.parse(KMIP_PORT, DEFAULT_PORT)?,
        ca_file: o.path(KMIP_SERVER_CA_FILE),
        client_certificate_file: o.path(KMIP_CLIENT_CERTIFICATE_FILE),
        client_certificate_password: o.get(KMIP_CLIENT_CERTIFICATE_PASSWORD).map(Password::from),
        key_identifier: o.get(KMIP_KEY_IDENTIFIER).map(str::to_owned),
        rotate: o.flag(KMIP_ROTATE_MASTER_KEY)?,
        connect_retries: o.parse(KMIP_CONNECT_RETRIES, 0)?,
        connect_timeout: if timeout_ms == 0 {
            DEFAULT_CONNECT_TIMEOUT
        } else {
            std::time::Duration::from_millis(timeout_ms)
        },
        polling,
        activate_keys: bool_value(o, KMIP_ACTIVATE_KEYS, true)?,
        legacy: bool_value(o, KMIP_USE_LEGACY_PROTOCOL, false)?,
        fips,
    }))
}

/// `--setParameter <name>=<value>`, which may come several times.
pub(crate) const SET_PARAMETER: &str = "setParameter";

/// The values of `--setParameter <name>=<value>` for `name`, in order. An item without `=` is
/// refused by [`test_commands`]' check of every item, so here it names nothing.
fn set_parameters<'a>(o: &'a Opts, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
    o.get(SET_PARAMETER)
        .into_iter()
        .flat_map(|v| v.split('\n'))
        .filter_map(move |item| item.split_once('=').filter(|(n, _)| *n == name).map(|(_, v)| v))
}
/// The startup parameter of the mechanisms the node takes (013 FR-025).
const AUTHENTICATION_MECHANISMS: &str = "authenticationMechanisms";

/// `--setParameter authenticationMechanisms=<names>`: the mechanisms, refused when one is not
/// the reference server's. In FIPS mode SCRAM-SHA-1, which derives its key with MD5, is refused,
/// and the default leaves it out (the reference server 8.3 and later).
fn mechanisms(o: &Opts, fips: bool) -> Result<Vec<teseladb_auth::sasl::SaslMechanism>, CliError> {
    use teseladb_auth::sasl::SaslMechanism;
    let out = named_mechanisms(o)?;
    if !fips {
        return Ok(out);
    }
    if out.contains(&SaslMechanism::ScramSha1) {
        return err(SCRAM_SHA1_FIPS);
    }
    if out.is_empty() {
        return Ok(vec![SaslMechanism::ScramSha256, SaslMechanism::X509]);
    }
    Ok(out)
}

/// The mechanisms `authenticationMechanisms` names; empty when it is not given.
fn named_mechanisms(o: &Opts) -> Result<Vec<teseladb_auth::sasl::SaslMechanism>, CliError> {
    use teseladb_auth::sasl::SaslMechanism;
    let mut out = Vec::new();
    for names in set_parameters(o, AUTHENTICATION_MECHANISMS) {
        out.clear();
        for name in names.split(',').map(str::trim) {
            let m = SaslMechanism::from_name(name).ok_or_else(|| {
                CliError(format!("Mechanism {name} is not supported in authenticationMechanisms"))
            })?;
            out.push(m);
        }
    }
    Ok(out)
}

/// `--setParameter awsSTSUrl`.
pub const AWS_STS_URL: &str = "awsSTSUrl";

/// `--setParameter awsSTSUrl=<https URL>`, refused with the reference server's message when it is
/// not HTTPS.
fn aws_sts_url(o: &Opts) -> Result<Option<String>, CliError> {
    let mut out = None;
    for url in set_parameters(o, AWS_STS_URL) {
        teseladb_auth::aws::sts_host(url).map_err(|e| CliError(e.0))?;
        out = Some(url.to_owned());
    }
    Ok(out)
}

/// `--setParameter oidcIdentityProviders`.
pub const OIDC_IDENTITY_PROVIDERS: &str = "oidcIdentityProviders";

/// `--setParameter oidcIdentityProviders=<JSON array>`, refused when it does not read.
fn oidc_providers(o: &Opts) -> Result<Option<String>, CliError> {
    let mut out = None;
    for json in set_parameters(o, OIDC_IDENTITY_PROVIDERS) {
        teseladb_auth::oidc::Providers::parse(json).map_err(|e| CliError(e.0))?;
        out = Some(json.to_owned());
    }
    Ok(out)
}

/// `--setParameter transactionLifetimeLimitSeconds` (008 FR-010).
const TRANSACTION_LIFETIME: &str =
    teseladb_wire::commands::server_params::TRANSACTION_LIFETIME_LIMIT_SECONDS;
const TRANSACTION_LIFETIME_DEFAULT: i64 =
    teseladb_wire::commands::server_params::TRANSACTION_LIFETIME_DEFAULT_SECS;
/// `--setParameter maxConcurrentMultiDocumentTransactions` (008 FR-020).
const MAX_TRANSACTIONS: &str =
    teseladb_wire::commands::server_params::MAX_CONCURRENT_MULTI_DOCUMENT_TRANSACTIONS;
const MAX_TRANSACTIONS_DEFAULT: i64 =
    teseladb_wire::commands::server_params::MAX_CONCURRENT_TRANSACTIONS_DEFAULT;

/// The integer of `--setParameter <name>=<n>` (`default` without one), at least `least`, with a
/// reference replica set member 9.0.4's messages (measured).
fn integer_parameter(o: &Opts, name: &str, default: i64, least: i64) -> Result<i64, CliError> {
    let mut value = default;
    for v in set_parameters(o, name) {
        let bad = |why: String| err(format!("Bad value for parameter \"{name}\": {why}"));
        value = match v.parse::<i32>() {
            Ok(x) => i64::from(x),
            Err(_) => return bad("Did not consume whole string.".to_owned()),
        };
        if value < least {
            return bad(format!(
                "Invalid value for parameter {name}: {value} is not greater than or equal to {least}"
            ));
        }
    }
    Ok(value)
}

/// The startup parameter that enables the test commands.
pub(crate) const ENABLE_TEST_COMMANDS: &str = "enableTestCommands";
/// A parameter that exists and cannot be set at startup (013 FR-030).
const AUTH_SCHEMA_VERSION: &str = teseladb_wire::commands::server_params::AUTH_SCHEMA_VERSION;

/// `--setParameter`: whether `enableTestCommands` is on; another parameter is refused, as
/// the reference server refuses one it does not know.
fn test_commands(o: &Opts) -> Result<bool, CliError> {
    let mut on = false;
    for item in o.get(SET_PARAMETER).into_iter().flat_map(|v| v.split('\n')) {
        match item.split_once('=') {
            Some((ENABLE_TEST_COMMANDS, v)) => {
                on = match v {
                    "1" | "true" => true,
                    "0" | "false" => false,
                    _ => {
                        return err(format!(
                            "--setParameter {ENABLE_TEST_COMMANDS}: expected a boolean, got `{v}`"
                        ));
                    }
                };
            }
            Some((
                AUTHENTICATION_MECHANISMS
                | LDAP_CACHE_INTERVAL
                | AWS_STS_URL
                | OIDC_IDENTITY_PROVIDERS
                | AUDIT_AUTHORIZATION_SUCCESS
                | OCSP_ENABLED
                | USE_INTERNAL_AUTHZ_FOR_X509
                | TRANSACTION_LIFETIME
                | MAX_TRANSACTIONS,
                _,
            )) => {}
            Some((AUTH_SCHEMA_VERSION, _)) => {
                let msg = format!(
                    "Cannot use --setParameter to set \"{AUTH_SCHEMA_VERSION}\" at startup"
                );
                return err(msg);
            }
            Some((name, v)) => {
                server_params::startup(name, v).map_err(CliError)?;
            }
            None => return err(format!("--setParameter: expected <name>=<value>, got `{item}`")),
        }
    }
    Ok(on)
}

/// The other parameters of `--setParameter`, checked, in the order they were given (006 FR-037):
/// those without a handling of their own above.
fn startup_parameters(o: &Opts) -> Result<Vec<server_params::Startup>, CliError> {
    const OWN: [&str; 10] = [
        ENABLE_TEST_COMMANDS,
        AUTHENTICATION_MECHANISMS,
        LDAP_CACHE_INTERVAL,
        AWS_STS_URL,
        OIDC_IDENTITY_PROVIDERS,
        AUDIT_AUTHORIZATION_SUCCESS,
        OCSP_ENABLED,
        USE_INTERNAL_AUTHZ_FOR_X509,
        TRANSACTION_LIFETIME,
        MAX_TRANSACTIONS,
    ];
    let mut out = Vec::new();
    for item in o.get(SET_PARAMETER).into_iter().flat_map(|v| v.split('\n')) {
        if let Some((name, v)) = item.split_once('=')
            && !OWN.contains(&name)
        {
            out.push(server_params::startup(name, v).map_err(CliError)?);
        }
    }
    Ok(out)
}

const DEV: &[Spec] = &[("nodes", VALUE), ("cores", VALUE), ("port", VALUE), (SET_PARAMETER, VALUE)];
const DEV_MEMBER_OPTS: &[Spec] = &[
    ("nodes", VALUE),
    ("cores", VALUE),
    ("port", VALUE),
    (SET_PARAMETER, VALUE),
    ("member", VALUE),
    ("join", VALUE),
    ("seed", VALUE),
];

/// Value of `--networkMessageCompressors` that turns compression off.
const COMPRESSION_DISABLED: &str = "disabled";

/// `--networkMessageCompressors`: names of compressors, or `disabled`.
fn compressors(o: &Opts) -> Result<Vec<Compressor>, CliError> {
    let names = match o.get("networkMessageCompressors") {
        None => return Ok(DEFAULT_COMPRESSORS.to_vec()),
        Some(_) => o.list("networkMessageCompressors"),
    };
    if names.len() == 1 && names[0] == COMPRESSION_DISABLED {
        return Ok(Vec::new());
    }
    names
        .iter()
        .map(|n| {
            Compressor::from_name(n).ok_or_else(|| {
                CliError(format!(
                    "--networkMessageCompressors: unknown compressor `{n}` (snappy, zstd, zlib or \
                     disabled)"
                ))
            })
        })
        .collect()
}

/// `--maxConns`: a positive number.
fn max_conns(o: &Opts) -> Result<usize, CliError> {
    match o.get("maxConns") {
        None => Ok(DEFAULT_MAX_CONNECTIONS),
        Some(v) => match v.parse::<usize>() {
            Ok(n) if n > 0 => Ok(n),
            _ => err(format!("--maxConns: `{v}` is not a positive number")),
        },
    }
}

/// Parsed options of one subcommand.
struct Opts {
    values: BTreeMap<&'static str, String>,
    positional: Vec<String>,
}

impl Opts {
    fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// A boolean option that is `default` when absent.
    fn flag_or(&self, name: &str, default: bool) -> Result<bool, CliError> {
        match self.get(name) {
            None => Ok(default),
            Some(_) => self.flag(name),
        }
    }

    fn flag(&self, name: &str) -> Result<bool, CliError> {
        match self.get(name) {
            None => Ok(false),
            Some("" | "1" | "true" | "yes") => Ok(true),
            Some("0" | "false" | "no") => Ok(false),
            Some(v) => err(format!("--{name}: expected a boolean, got `{v}`")),
        }
    }

    fn parse<T: FromStr>(&self, name: &str, default: T) -> Result<T, CliError>
    where
        T::Err: fmt::Display,
    {
        match self.get(name) {
            None => Ok(default),
            Some(v) => v.parse().map_err(|e| CliError(format!("--{name}: {e}"))),
        }
    }

    fn path(&self, name: &str) -> Option<PathBuf> {
        self.get(name).map(PathBuf::from)
    }

    fn list(&self, name: &str) -> Vec<String> {
        self.get(name).map_or_else(Vec::new, |v| {
            v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
        })
    }

    /// A number in `lo..=hi`.
    fn range(&self, name: &str, default: u16, lo: u16, hi: u16) -> Result<u16, CliError> {
        match self.get(name) {
            None => Ok(default),
            Some(v) => match v.parse::<u16>() {
                Ok(n) if (lo..=hi).contains(&n) => Ok(n),
                _ => err(format!("--{name}: `{v}` ({lo} to {hi})")),
            },
        }
    }
}

fn parse_opts(args: &[String], specs: &[Spec]) -> Result<Opts, CliError> {
    let mut values = BTreeMap::new();
    let mut positional = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let Some(body) = a.strip_prefix("--") else {
            positional.push(a.clone());
            continue;
        };
        let (name, inline) = match body.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (body, None),
        };
        let Some(&(spec, is_flag)) = specs.iter().find(|(s, _)| *s == name) else {
            return err(format!("unknown option --{name}"));
        };
        let value = match (is_flag, inline) {
            (_, Some(v)) => v,
            (true, None) => String::new(),
            (false, None) => match it.next() {
                Some(v) => v.clone(),
                None => return err(format!("--{name} needs a value")),
            },
        };
        match values.get_mut(spec) {
            // A repeated `--setParameter` adds to the others.
            Some(v) if spec == SET_PARAMETER => {
                let v: &mut String = v;
                v.push('\n');
                v.push_str(&value);
            }
            _ => drop(values.insert(spec, value)),
        }
    }
    Ok(Opts { values, positional })
}

fn addr(o: &Opts, name: &str, default: &str) -> Result<SocketAddr, CliError> {
    o.get(name)
        .unwrap_or(default)
        .parse()
        .map_err(|_| CliError(format!("--{name}: expected <ip>:<port>")))
}

fn no_positional(o: &Opts, sub: &str) -> Result<(), CliError> {
    match o.positional.first() {
        Some(p) => err(format!("`teseladb {sub}` takes no argument `{p}`")),
        None => Ok(()),
    }
}

/// The tags of `--tags`: `name=value` items, each name once, sorted by name.
/// `--cpu-list` (012 FR-006): fewer CPUs than `--cores` is a usage error.
/// `--idle-poll-us`: microseconds, 0 to [`MAX_IDLE_POLL_US`].
fn idle_poll_us(v: Option<&str>) -> Result<Option<u32>, CliError> {
    let Some(v) = v else { return Ok(None) };
    match v.parse::<u32>() {
        Ok(n) if n <= MAX_IDLE_POLL_US => Ok(Some(n)),
        _ => err(format!("--{IDLE_POLL_US}: `{v}` (0 to {MAX_IDLE_POLL_US})")),
    }
}

fn cpu_list(v: Option<&str>, cores: Option<u16>) -> Result<Option<Vec<usize>>, CliError> {
    let Some(v) = v else { return Ok(None) };
    let list = teseladb_io::engine::options::parse_cpu_list(v)
        .map_err(|e| CliError(format!("--cpu-list: {e}")))?;
    if let Some(c) = cores
        && list.len() < usize::from(c)
    {
        return Err(CliError(format!(
            "--cpu-list names {} CPUs for {c} cores: it needs one per core",
            list.len()
        )));
    }
    Ok(Some(list))
}

fn tags(items: &[String]) -> Result<Vec<(String, String)>, CliError> {
    let mut tags = Vec::with_capacity(items.len());
    for item in items {
        let Some((name, value)) = item.split_once('=').filter(|(n, _)| !n.is_empty()) else {
            return err(format!("--tags {item}: a tag is name=value"));
        };
        tags.push((name.to_owned(), value.to_owned()));
    }
    tags.sort();
    if let Some(w) = tags.windows(2).find(|w| w[0].0 == w[1].0) {
        return err(format!("--tags: tag {} given twice", w[0].0));
    }
    Ok(tags)
}

/// `--advertise` (001 T052): an IP or a host name without a port, one other nodes can call. A
/// `--peer-listen` on every address needs it, since the default, the IP of `--peer-listen`,
/// would then be 0.0.0.0 or `::`, and every node would join with the same name.
fn advertise(o: &Opts, peer_listen: SocketAddr) -> Result<Option<String>, CliError> {
    let Some(host) = o.get("advertise") else {
        if peer_listen.ip().is_unspecified() {
            return err(format!(
                "--peer-listen {peer_listen} listens on every address, which no other node can \
                 call: give the address of this node with --advertise <ip or host name>"
            ));
        }
        return Ok(None);
    };
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        if ip.is_unspecified() {
            return err(format!("--advertise {host}: no node can call it"));
        }
        return Ok(Some(host.to_owned()));
    }
    if host.contains(':') && host.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) {
        return err("--advertise: the port is the one of --peer-listen; give only the host");
    }
    if !is_host_name(host) {
        return err(format!("--advertise: expected an IP or a host name, got `{host}`"));
    }
    Ok(Some(host.to_owned()))
}

/// A DNS name: labels of letters, digits and hyphens, none starting or ending with a hyphen.
fn is_host_name(host: &str) -> bool {
    const MAX_NAME: usize = 253;
    const MAX_LABEL: usize = 63;
    !host.is_empty()
        && host.len() <= MAX_NAME
        && host.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= MAX_LABEL
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn is_loopback(host: &str) -> bool {
    host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn log_level(o: &Opts) -> Result<Level, CliError> {
    match (o.flag("quiet")?, o.flag("verbose")?) {
        (true, true) => err("--quiet and --verbose cannot go together"),
        (true, false) => Ok(Level::Warn),
        (false, true) => Ok(Level::Debug),
        (false, false) => Ok(Level::Info),
    }
}

fn start(o: &Opts) -> Result<StartOpts, CliError> {
    no_positional(o, "start")?;
    let insecure = o.flag("insecure")?;
    let insecure_allow_remote = o.flag("insecure-allow-remote")?;
    if insecure_allow_remote && !insecure {
        return err("--insecure-allow-remote only makes sense with --insecure");
    }
    let tls = tls_opts(o)?;
    let fips = tls.fips_mode;
    if insecure && tls != TlsOpts::default() {
        return err("--tls* options configure TLS, which --insecure turns off");
    }
    if insecure && o.get(KEY_FILE).is_some() {
        return err("--keyFile turns authentication on, which --insecure turns off");
    }
    if insecure && o.get(BOOTSTRAP_DIR).is_some() {
        return err("--bootstrap-dir gives the PKI, which --insecure does not create");
    }
    let bind_ip = o.get("bind_ip").unwrap_or("127.0.0.1").to_string();
    let peer_listen = addr(o, "peer-listen", "127.0.0.1:27100")?;
    let admin_listen = addr(o, "admin-listen", "127.0.0.1:27200")?;
    let advertise = advertise(o, peer_listen)?;
    // Without `--http-bind`, the addresses of `--bind_ip` (contract `cli-base.md` of 001).
    let http_bind = o.get(HTTP_BIND).unwrap_or(&bind_ip).to_string();
    // Without `--sql-bind`, the addresses of `--bind_ip` (025 FR-070).
    let sql_bind = o.get(SQL_BIND).unwrap_or(&bind_ip).to_string();
    if insecure && !insecure_allow_remote {
        // `--bind_ip` is a comma separated list: every address in it must be loopback.
        let binds = bind_ip.split(',').map(str::trim).filter(|h| !h.is_empty());
        let http = http_bind.split(',').map(str::trim).filter(|h| !h.is_empty());
        let sql = sql_bind.split(',').map(str::trim).filter(|h| !h.is_empty());
        let hosts = binds
            .map(|h| ("bind_ip", h.to_owned()))
            .chain(http.map(|h| (HTTP_BIND, h.to_owned())))
            .chain(sql.map(|h| (SQL_BIND, h.to_owned())))
            .chain([
                ("peer-listen", peer_listen.ip().to_string()),
                ("admin-listen", admin_listen.ip().to_string()),
            ]);
        for (name, host) in hosts {
            if !is_loopback(&host) {
                return err(format!(
                    "--{name} {host}: with --insecure only loopback addresses are allowed \
                     (add --insecure-allow-remote to accept others)"
                ));
            }
        }
    }
    let cores = match o.get("cores") {
        None => None,
        Some(_) => Some(o.range("cores", 1, 1, 256)?),
    };
    Ok(StartOpts {
        dbpath: o.path("dbpath").unwrap_or_else(|| PathBuf::from("./teseladb-data")),
        cores,
        bind_ip,
        port: o.range("port", 27017, 0, u16::MAX)?,
        peer_listen,
        advertise,
        admin_listen,
        http_port: o.range(HTTP_PORT, crate::http_listener::DEFAULT_HTTP_PORT, 0, u16::MAX)?,
        http_bind,
        sql_port: o.range(SQL_PORT, crate::rel::DEFAULT_PORT, 0, u16::MAX)?,
        sql_hba_file: o.path(SQL_HBA_FILE),
        sql_password_file: o.path(SQL_PASSWORD_FILE),
        bi_port: o.range(BI_PORT, crate::sql::listener::DEFAULT_SQL_PORT, 0, u16::MAX)?,
        sql_bind,
        sql_stack_size: size_option(o, &SQL_STACK_SIZE)? as usize,
        flight_port: o.range(FLIGHT_PORT, crate::sql::flight::DEFAULT_FLIGHT_PORT, 0, u16::MAX)?,
        join: o.list("join"),
        tags: tags(&o.list("tags"))?,
        non_voting: o.flag(NON_VOTING)?,
        wait_for_restore: o.flag(WAIT_FOR_RESTORE)?,
        memory_limit: o
            .get("memory-limit")
            .map(|v| {
                crate::memory::parse_size(v).map_err(|e| CliError(format!("--memory-limit: {e}")))
            })
            .transpose()?,
        direct_io: match o.get("direct-io") {
            None => teseladb_io::engine::DirectIo::Auto,
            Some(v) => teseladb_io::engine::DirectIo::parse(v)
                .ok_or_else(|| CliError(format!("--direct-io: {v:?} is not auto, on or off")))?,
        },
        idle_poll_us: idle_poll_us(o.get(IDLE_POLL_US))?,
        net_xdp: match o.get(NET_XDP) {
            Some("") => return Err(CliError("--net-xdp: no interface given".to_owned())),
            v => v.map(str::to_owned),
        },
        block_codec: block_codec(o.get(BLOCK_COMPRESSOR))?,
        cpu_list: cpu_list(o.get("cpu-list"), cores)?,
        enroll_token: o.get(ENROLL_TOKEN).map(Password::from),
        bootstrap_dir: o.path(BOOTSTRAP_DIR),
        insecure,
        insecure_allow_remote,
        log_format: o.parse("log-format", Format::Text)?,
        log_level: log_level(o)?,
        config: o.path("config"),
        logpath: o.path("logpath"),
        logappend: o.flag("logappend")?,
        max_conns: max_conns(o)?,
        compressors: compressors(o)?,
        test_commands: test_commands(o)?,
        use_internal_authz_for_x509: use_internal_authz_for_x509(o)?,
        key_file: o.path(KEY_FILE),
        cluster_auth_mode: o.get(CLUSTER_AUTH_MODE).map(str::to_owned),
        transaction_lifetime_secs: integer_parameter(
            o,
            TRANSACTION_LIFETIME,
            TRANSACTION_LIFETIME_DEFAULT,
            1,
        )?,
        max_concurrent_transactions: integer_parameter(
            o,
            MAX_TRANSACTIONS,
            MAX_TRANSACTIONS_DEFAULT,
            0,
        )?,
        startup_parameters: startup_parameters(o)?,
        redact_client_log_data: o.flag(REDACT_CLIENT_LOG_DATA)?,
        no_scripting: o.flag(NO_SCRIPTING)? || !o.flag_or(JAVASCRIPT_ENABLED, true)?,
        // Passwords never stay in the options as given (they show in `Debug`).
        given: o
            .values
            .iter()
            .map(|(k, v)| {
                let secret = [TLS_CERTIFICATE_KEY_FILE_PASSWORD, LDAP_QUERY_PASSWORD].contains(k);
                ((*k).to_owned(), if secret { REDACTED_PASSWORD.to_owned() } else { v.clone() })
            })
            .collect(),
        argv: Vec::new(),
        tls,
        at_rest: at_rest_opts(o, fips)?,
        audit: audit_opts(o, fips)?,
        ldap: ldap_opts(o, fips)?,
        aws_sts_url: aws_sts_url(o)?,
        oidc_providers: oidc_providers(o)?,
        mechanisms: mechanisms(o, fips)?,
        archive_url: archive_url(o, insecure)?,
        embed: embed_opts(o)?,
    })
}

/// `--archive-url`, checked as the store reads it: an endpoint in clear only with `--insecure`.
fn archive_url(o: &Opts, insecure: bool) -> Result<Option<String>, CliError> {
    let Some(url) = o.get(ARCHIVE_URL) else { return Ok(None) };
    teseladb_objstore::url::parse_archive_url(url, insecure)
        .map_err(|e| CliError(e.to_string()))?;
    Ok(Some(url.to_owned()))
}

fn dev(o: &Opts) -> Result<DevOpts, CliError> {
    no_positional(o, "dev")?;
    Ok(DevOpts {
        nodes: o.range("nodes", 3, 1, 7)?,
        cores: o.range("cores", 1, 1, 256)?,
        port: o.range("port", 27017, 0, u16::MAX - 7)?,
        test_commands: test_commands(o)?,
    })
}

fn dev_member(o: &Opts) -> Result<DevMember, CliError> {
    let seed = match o.get("seed") {
        None => None,
        Some(s) => Some(s.parse().map_err(|_| CliError(format!("--seed: `{s}` is not a number")))?),
    };
    Ok(DevMember {
        dev: dev(o)?,
        member: o.range("member", 0, 0, 6)?,
        join: o.get("join").map(|j| j.split(',').map(str::to_owned).collect()).unwrap_or_default(),
        seed,
    })
}

/// Parses `args` (without the program name), reading `--config` from the disk.
pub fn parse(args: &[String]) -> Result<Command, CliError> {
    parse_with(args, &|p| std::fs::read(p))
}

/// Parses `args` (without the program name); `read` gives the content of the `--config` file,
/// whose options go before the command line's, so that the command line wins.
pub fn parse_with(
    args: &[String],
    read: &dyn Fn(&Path) -> io::Result<Vec<u8>>,
) -> Result<Command, CliError> {
    let Some((sub, rest)) = args.split_first() else { return err(*USAGE) };
    match sub.as_str() {
        "start" => {
            let mut o = parse_opts(rest, START)?;
            if let Some(path) = o.path("config") {
                let in_file = |e: String| CliError(format!("--config {}: {e}", path.display()));
                let text = read(&path).map_err(|e| in_file(e.to_string()))?;
                let mut all = yaml_args(&text).map_err(in_file)?;
                all.extend_from_slice(rest);
                o = parse_opts(&all, START)?;
            }
            Ok(Command::Start(Box::new(start(&o)?)))
        }
        "dev" => Ok(Command::Dev(dev(&parse_opts(rest, DEV)?)?)),
        DEV_MEMBER => dev_member(&parse_opts(rest, DEV_MEMBER_OPTS)?).map(Command::DevMember),
        "admin" => crate::admin::parse(rest).map(Command::Admin).map_err(CliError),
        "mcp" => crate::mcp_stdio::parse(rest).map(Command::Mcp).map_err(CliError),
        "--version" => Ok(Command::Version),
        "--help" | "-h" => Ok(Command::Help),
        other => err(format!("unknown subcommand `{other}` (see `teseladb --help`)")),
    }
}

/// The codec of the block compressor option ([`BLOCK_COMPRESSOR`], 004 FR-023, FR-037): `none`,
/// `zlib`, `zstd` or `lz4`; the reference server's `snappy` is a codec the node does not have.
fn block_codec(v: Option<&str>) -> Result<Option<teseladb_lsm::Codec>, CliError> {
    use teseladb_lsm::Codec;
    match v {
        None => Ok(None),
        Some("none") => Ok(Some(Codec::None)),
        Some("zlib") => Ok(Some(Codec::Zlib)),
        Some("zstd") => Ok(Some(Codec::Zstd)),
        Some("lz4") => Ok(Some(Codec::Lz4)),
        Some(other) => {
            Err(CliError(format!("--{BLOCK_COMPRESSOR}: {other:?} is not none, zlib, zstd or lz4")))
        }
    }
}

/// Usage text, with the option names of [`teseladb_names`] in place of the marks of
/// [`USAGE_TEXT`].
pub static USAGE: std::sync::LazyLock<&'static str> =
    std::sync::LazyLock::new(|| teseladb_names::expand_static(USAGE_TEXT));

/// [`USAGE`] with a mark `${name:…}` for each option name that [`teseladb_names`] holds.
const USAGE_TEXT: &str = "\
usage:
  teseladb start [--dbpath <dir>] [--cores <n>] [--memory-limit <bytes[K|M|G|T]>]
                 [--direct-io auto|on|off] [--cpu-list <cpus>] [--net-xdp <interface>]
                 [--idle-poll-us <µs>]
                 [--${name:OPTION_BLOCK_COMPRESSOR} none|zlib|zstd|lz4]
                 [--bind_ip <addr>] [--port <n>] [--http-bind <addr>,...] [--http-port <n>]
                 [--sql-bind <addr>,...] [--sql-port <n>] [--sql-hba-file <file>]
                 [--sql-password-file <file>] [--bi-port <n>] [--flight-port <n>]
                 [--sql-stack-size <bytes[K|M|G|T]>]
                 [--peer-listen <ip:port>] [--advertise <ip|host>] [--admin-listen <ip:port>]
                 [--join <ip:port>,...] [--tags <key=value>,...] [--non-voting]
                 [--wait-for-restore]
                 [--enroll-token <token>] [--bootstrap-dir <dir>]
                 [--tlsMode <mode>] [--tlsCertificateKeyFile <file>] [--tlsCAFile <file>]
                 [--tlsPublicCertificateKeyFile <file>]
                 [--insecure [--insecure-allow-remote]] [--archive-url <s3://bucket/prefix?region=r|file:///path>]
                 [--embed-query-cache-bytes <bytes[K|M|G|T]>] [--embed-step-tokens <n>]
                 [--embed-job-memory-bytes <bytes[K|M|G|T]>]
                 [--embed-model-memory-bytes <bytes[K|M|G|T]>] [--embed-queue-bytes <bytes[K|M|G|T]>]
                 [--embed-provider-fail-after <90s|30m|1h|2d>]
                 [--embed-provider-allowed-networks <cidr>,...]
                 [--inference-threads <n>] [--inference-cpu-list <list>] [--inference-cpu-quota <1-100>%]
                 [--inference-memory-bytes <bytes[K|M|G|T]>] [--inference-job-threads <n>]
                 [--log-format text|json] [--config <file.yaml>]
                 [--logpath <file>] [--logappend] [--quiet | --verbose] [--maxConns <n>]
                 [--networkMessageCompressors <zstd,snappy,zlib|disabled>]
                 [--setParameter enableTestCommands=1]
  teseladb dev [--nodes <1-7>] [--cores <n>] [--port <n>] [--setParameter enableTestCommands=1]
  teseladb admin [--node <ip:port>] [--format text|json] <subcommand>   (teseladb admin help)
  teseladb mcp --uri https://<node>:<port> [--tlsCAFile <pem>] [--tlsCertificateKeyFile <pem>]
  teseladb --version
  teseladb --help
";
