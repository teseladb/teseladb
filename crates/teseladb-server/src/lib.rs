//! The `teseladb` binary as a library (specification 001, FR-017 and FR-018): command line,
//! logging, a core's logic over the I/O runtime, node start-up, and the development cluster and
//! the tests' nodes as processes of their own ([`procs`]). `main.rs` only calls [`run`].
//!
//! Linux only (D-177): on every other target the crate is empty and the binary says so.
#![cfg(target_os = "linux")]
#![cfg_attr(coverage, feature(coverage_attribute))]
#![forbid(unsafe_code)]

/// The `User-Agent` of the node's own HTTP requests (OCSP, OIDC, STS).
pub const USER_AGENT: &str = "teseladb";

pub mod admin;
pub mod admin_fields;
pub mod admin_http;
pub mod admin_model_import;
pub mod admin_models;
pub mod admin_providers;
pub mod admin_roles;
pub mod admin_zones;
pub mod archive_keys;
pub mod at_rest;
pub mod audit_log;
pub mod authz_lease;
pub mod backup;
pub mod balancer_refusals;
mod basic_auth;
pub mod catalog_ops;
pub mod certs;
pub mod checksums;
pub mod cli;
pub mod client_tasks;
pub mod clock;
pub mod clock_log;
pub mod cluster_parameters;
pub mod config;
pub mod coresm;
pub mod data;
pub mod data_wire;
pub mod dev;
pub mod diag;
pub mod embed_infer;
pub mod embed_metrics;
pub mod embed_models;
pub mod embed_outbound;
pub mod embed_prepare;
pub mod embed_provider;
pub mod embed_providers;
pub mod embed_query;
pub mod embed_remote;
pub mod embed_rerank;
pub mod engine_jobs;
pub mod enroll;
mod enroll_start;
pub mod error;
mod fatal;
pub mod forward;
pub mod frames;
pub mod hlc_bound;
pub mod host_settings;
pub mod hosting;
pub mod http_listener;
pub mod http_service;
pub mod https;
mod idle_flush;
pub mod inference_pool;
pub mod kmip;
mod late_answers;
pub mod ldap_client;
pub mod leader_log;
pub mod leaders;
pub mod link_log;
pub mod liveness;
pub mod local_zone;
pub mod log;
pub mod log_place;
pub mod logic;
pub mod lsm_stretch;
pub mod mcp_stdio;
pub mod memory;
pub mod merges;
pub mod meta2_ops;
pub mod model_catalog;
pub mod model_node;
pub mod model_providers;
pub mod model_store;
pub mod node;
pub mod node_client;
pub mod node_handle;
pub mod node_ports;
pub mod node_presence;
pub mod node_queries;
mod node_undo;
pub mod node_versions;
pub mod node_voting;
pub mod objstore_io;
pub mod ocsp_staple;
pub mod oidc_client;
pub mod outbound;
pub mod outlet;
pub mod pki;
pub mod pressure;
pub mod procs;
pub mod published;
pub mod ranges;
pub mod rel;
pub mod relocations;
pub mod removals;
pub mod replicas;
pub mod rest_executor;
pub mod routes;
pub mod rows_wire;
pub mod server_files;
pub mod server_programs;
pub mod service_config;
pub mod shard_client;
pub mod shard_port;
pub mod shard_tls;
pub mod spill;
pub mod sql_group;
pub mod sql_thread;
pub mod statement_models;
pub mod statement_watch;
#[cfg(test)]
mod static_model_file;
pub mod stop_log;
pub mod sts_client;
pub mod temp_files;
pub mod tls_port;
pub mod transfer;
pub mod txn_reaper;
pub mod txn_wire;
pub mod write_admission;

/// TLS over blocking sockets, for the servers the unit tests stand up on threads of their own (the
/// node has none).
#[cfg(test)]
#[path = "../tests/common/blocking_tls.rs"]
mod blocking_tls;

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use teseladb_io::engine::disk::DiskPlace;

use crate::cli::{Command, StartOpts, USAGE, USAGE_EXIT};
use crate::diag::ProcessConfig;
use crate::log::{Format, Logger, json_string};
use crate::node::{Node, NodeConfig, lock_dir};
use crate::service_config::ServiceConfig;
use teseladb_auth::audit::AuditType;
use teseladb_bson::{Document, Value};

/// Version of the binary: the release's that built it (`TESELADB_RELEASE_VERSION`, such as `0.1.0-dev.10`, which
/// `scripts/release/publish.sh` passes to the build), or the crate's. A release of development carries its full version,
/// which the install check and `teseladb --version` compare.
pub const VERSION: &str = match option_env!("TESELADB_RELEASE_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

/// Longest a node waits for Group 0 to have the cluster created before giving up.
pub const READY_TIMEOUT: Duration = Duration::from_secs(60);

/// How often a running node checks whether it was asked to stop.
pub(crate) const STOP_POLL: Duration = Duration::from_millis(50);

/// Output of `teseladb --version`.
pub fn version_text() -> String {
    format!("teseladb {VERSION}\n")
}

/// Text of the ready line: `ready node_id=<n> cluster_id=<hex> peer=<addr>`.
pub fn ready_line(format: Format, node_id: u64, cluster_id: &[u8; 16], peer: &str) -> String {
    let hex = cluster_id.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    });
    match format {
        Format::Text => format!("ready node_id={node_id} cluster_id={hex} peer={peer}\n"),
        Format::Json => {
            let mut p = String::new();
            json_string(&mut p, peer);
            format!(
                "{{\"msg\":\"ready\",\"node_id\":{node_id},\"cluster_id\":\"{hex}\",\"peer\":{p}}}\n"
            )
        }
    }
}

/// The program `teseladb`: for a command that runs an engine ([`runs_engine`]) it first readies
/// the stop signals with `install` (they are blocked until the engine's shard 0 takes them, 023
/// FR-031), then runs `args` (see [`run`]); signals that cannot be readied end it with 1. The
/// other commands keep the system's default: a stop signal ends them.
pub fn program(
    args: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
    install: &dyn Fn() -> io::Result<()>,
    stop: &dyn Fn() -> bool,
) -> i32 {
    if runs_engine(args)
        && let Err(e) = install()
    {
        let _ = writeln!(err, "teseladb: cannot handle stop signals: {e}");
        return 1;
    }
    run(args, out, err, stop)
}

/// Whether the command line `args` runs an engine, whose shard 0 handles the stop signals:
/// `start`, `dev` (its parent keeps a one-shard engine for them) and the nodes of `dev`.
pub fn runs_engine(args: &[String]) -> bool {
    matches!(cli::parse(args), Ok(Command::Start(_) | Command::Dev(_) | Command::DevMember(_)))
}

/// Runs the command line `args` (without the program name) and returns the exit code: 0 correct,
/// 1 execution error, 2 usage error. `out` and `err` are standard output and error; the node runs
/// until `stop()` says so (a stop signal in the binary).
pub fn run(
    args: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
    stop: &dyn Fn() -> bool,
) -> i32 {
    let cmd = match cli::parse(args) {
        Ok(c) => c,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return USAGE_EXIT;
        }
    };
    match cmd {
        Command::Help => {
            let _ = out.write_all(USAGE.as_bytes());
            0
        }
        Command::Version => {
            let _ = out.write_all(version_text().as_bytes());
            0
        }
        Command::Dev(o) => match std::env::current_exe() {
            Ok(me) => dev::run(&me, &o, out, err, stop),
            Err(e) => {
                let _ = writeln!(err, "teseladb: the path of this program: {e}");
                1
            }
        },
        Command::DevMember(m) => dev::member(&m, out, stop),
        Command::Admin(o) => admin::run(&o, out, err),
        Command::Mcp(o) => {
            mcp_stdio::run(&o, &mut io::stdin().lock(), out, err, |name| std::env::var(name).ok())
        }
        Command::Start(o) => {
            let argv = std::iter::once(PROGRAM.to_owned()).chain(redact_password(args)).collect();
            start(&StartOpts { argv, ..*o }, out, err, stop)
        }
    }
}

/// Where the log goes: standard error, or `--logpath` (replaced unless `--logappend`), written by
/// the log's writer on shard 0 without holding any shard (023 FR-018).
fn log_output(o: &StartOpts) -> io::Result<Box<dyn outlet::Dest>> {
    let Some(path) = &o.logpath else { return Ok(Box::new(outlet::dest::StreamDest::stderr()?)) };
    if !o.logappend {
        drop(File::create(path)?);
    }
    // Appended to whatever wrote it before, so that the writer's offset is the file's end.
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    Ok(Box::new(outlet::dest::FileDest::new(path, file)?))
}

/// The codec of the new blocks of a node started without the block compressor option
/// ([`cli::BLOCK_COMPRESSOR`], 004 FR-023, D-173): LZ4. In the sustained load of 002 on one node it
/// left the same disk as zlib after compacting and gave more operations a second; zlib's
/// compression took a quarter of the busiest core in its flushes and compactions (D-164 chose zlib
/// before).
pub const DEFAULT_BLOCK_CODEC: teseladb_lsm::Codec = teseladb_lsm::Codec::Lz4;

/// Node configuration of `teseladb start`.
pub fn node_config(o: &StartOpts) -> NodeConfig {
    NodeConfig {
        cores: o.cores,
        listen_peer: o.peer_listen,
        advertise: o.advertise.clone(),
        admin_addr: o.admin_listen.to_string(),
        admin_listen: Some(o.admin_listen),
        native_addr: format!("{}:{}", o.sql_bind, o.sql_port),
        http: http_config(o),
        http_advertise: http_advertise(&o.http_bind, o.http_port),
        rel: rel_config(o),
        join: o.join.clone(),
        service: service_config(o),
        data_dir: Some(o.dbpath.clone()),
        tags: o.tags.clone(),
        non_voting: o.non_voting,
        wait_for_restore: o.wait_for_restore,
        memory_limit: o.memory_limit,
        // The shards on `--cpu-list`, or on the CPUs the process may use (023 FR-027).
        placement: match &o.cpu_list {
            Some(l) => teseladb_io::engine::Placement::List(l.clone()),
            None => teseladb_io::engine::Placement::Allowed,
        },
        files: o.direct_io,
        idle_poll_us: o.idle_poll_us,
        // The block cache takes its whole part of the node's memory (012 FR-013), and the new
        // blocks go with the codec asked for or the default one (004 FR-023).
        lsm: teseladb_lsm::LsmConfig {
            cache_bytes: u64::MAX,
            codec: o.block_codec.unwrap_or(DEFAULT_BLOCK_CODEC),
            ..teseladb_lsm::LsmConfig::default()
        }
        .with_keep_written_from(std::env::var(teseladb_lsm::KEEP_WRITTEN_ENV).ok().as_deref())
        .with_track_values_from(std::env::var(teseladb_lsm::TRACK_VALUES_ENV).ok().as_deref())
        // The column pieces of 025 FR-058 that a measurement run turns on (FR-059).
        .with_column_pieces_from(std::env::var(teseladb_lsm::COLUMN_PIECES_ENV).ok().as_deref())
        .with_memtable_from(std::env::var(teseladb_lsm::MEMTABLE_ENV).ok().as_deref())
        // A core freezes its full memtable once its groups' snapshots are taken (012 FR-042).
        .with_freeze_at_boundary_from(
            std::env::var(teseladb_lsm::FREEZE_AT_BOUNDARY_ENV).ok().as_deref(),
        )
        .with_l0_trigger_from(std::env::var(teseladb_lsm::L0_TRIGGER_ENV).ok().as_deref())
        .with_l0_down_from(std::env::var(teseladb_lsm::L0_DOWN_ENV).ok().as_deref()),
        // The node announces the rows of the closed list, the default model's as built-in (026 FR-012, FR-013), as
        // its memory of models what `--embed-model-memory-bytes` gives (FR-014) and its inference threads (FR-082).
        inference: teseladb_meta::embedding_models::NodeInference {
            inference_threads: u32::try_from(o.embed.inference.threads).unwrap_or(u32::MAX),
            ..node_versions::inference(&embed_models::listed_rows(), o.embed.model_memory_bytes)
        },
        builtin_models: embed_models::builtin_entries(),
        inference_pool: o.embed.inference.clone(),
        ..NodeConfig::default()
    }
}

/// The HTTP port of `teseladb start` (019 FR-002): each address of `--http-bind` with
/// `--http-port`, without TLS until [`secure`] gives it the clients' port's; `None` with port 0.
pub fn http_config(o: &StartOpts) -> Option<crate::http_listener::HttpPortConfig> {
    use std::net::ToSocketAddrs;
    if o.http_port == 0 {
        return None;
    }
    let addrs = o
        .http_bind
        .split(',')
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .flat_map(|h| {
            (h, o.http_port).to_socket_addrs().map(Iterator::collect).unwrap_or_else(|_| Vec::new())
        })
        .collect::<Vec<_>>();
    Some(crate::http_listener::HttpPortConfig {
        addrs,
        tls: None,
        settings: teseladb_http::server::Settings::default(),
    })
}

/// Each address of `bind` (comma separated, names resolved) with `port`.
fn bind_addrs(bind: &str, port: u16) -> Vec<std::net::SocketAddr> {
    use std::net::ToSocketAddrs;
    bind.split(',')
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .flat_map(|h| {
            (h, port).to_socket_addrs().map(Iterator::collect).unwrap_or_else(|_| Vec::new())
        })
        .collect()
}

/// The hosts others reach the node by, comma separated, which its certificate names (013 FR-004, FR-005): the one of
/// `--advertise` and those its ports for clients listen on.
#[must_use]
pub fn node_hosts(o: &StartOpts) -> String {
    let given = [o.advertise.as_deref().unwrap_or(""), &o.bind_ip, &o.sql_bind, &o.http_bind];
    let mut hosts: Vec<&str> = Vec::new();
    for h in given.iter().flat_map(|list| list.split(',')).map(str::trim) {
        if !h.is_empty() && !hosts.contains(&h) {
            hosts.push(h);
        }
    }
    hosts.join(",")
}

/// The port of the SQL sessions of `teseladb start` (036 FR-012): each address of `--sql-bind` with `--sql-port`,
/// without TLS until [`secure`] gives it the clients' port's; `None` with port 0.
pub fn rel_config(o: &StartOpts) -> Option<rel::RelPortConfig> {
    (o.sql_port != 0).then(|| rel::RelPortConfig {
        addrs: bind_addrs(&o.sql_bind, o.sql_port),
        tls: None,
        access: rel::Access {
            rules_file: o.sql_hba_file.clone(),
            password_file: o.sql_password_file.clone(),
            insecure: o.insecure,
            allow_remote: o.insecure_allow_remote,
            password: None,
            folder: None,
        },
    })
}

/// The `host:port` clients reach the HTTP port by (019 FR-027): the first name or address of
/// `bind` (`--http-bind`) that is not a wildcard, with `port`. `None` when every one is a
/// wildcard (`0.0.0.0`, `::`): the node cannot know the name it is reached by.
#[must_use]
pub fn http_advertise(bind: &str, port: u16) -> Option<String> {
    let host = bind.split(',').map(str::trim).find(|h| {
        let ip = h.trim_start_matches('[').trim_end_matches(']');
        !h.is_empty() && !ip.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_unspecified())
    })?;
    let bracketed = host.contains(':') && !host.starts_with('[');
    Some(if bracketed { format!("[{host}]:{port}") } else { format!("{host}:{port}") })
}

/// What the ports of `teseladb start` share, before its PKI and its clients of other services are there.
pub fn service_config(o: &StartOpts) -> ServiceConfig {
    let process = ProcessConfig {
        argv: o.argv.clone(),
        parsed: parsed_options(o).to_bytes().unwrap_or_default(),
        dbpath: Some(o.dbpath.clone()),
    };
    ServiceConfig {
        max_connections: o.max_conns,
        process,
        mechanisms: o.mechanisms.clone(),
        redact_client_log_data: o.redact_client_log_data,
        ..ServiceConfig::default()
    }
}

/// The arguments with the value of `--tlsCertificateKeyFilePassword` hidden, as the reference
/// server shows them in `getCmdLineOpts`.
pub fn redact_password(args: &[String]) -> Vec<String> {
    let flags = [cli::TLS_CERTIFICATE_KEY_FILE_PASSWORD, cli::LDAP_QUERY_PASSWORD]
        .map(|f| format!("--{f}"));
    let mut out = Vec::with_capacity(args.len());
    let mut hide_next = false;
    for a in args {
        let inline = flags.iter().find(|f| a.starts_with(&format!("{f}=")));
        if hide_next {
            out.push(cli::REDACTED_PASSWORD.to_owned());
            hide_next = false;
        } else if flags.contains(a) {
            out.push(a.clone());
            hide_next = true;
        } else if let Some(flag) = inline {
            out.push(format!("{flag}={}", cli::REDACTED_PASSWORD));
        } else {
            out.push(a.clone());
        }
    }
    out
}

/// The program's name in `getCmdLineOpts`' `argv`.
const PROGRAM: &str = "teseladb";

/// The options given to `teseladb start`, under the reference server's configuration names where
/// the reference server has the option (`net.port`, `storage.dbPath`, …) and under `teseladb` the
/// ones of TeselaDB alone.
pub fn parsed_options(o: &StartOpts) -> Document {
    let mut out = Document::new();
    for (name, raw) in &o.given {
        let text = || Value::from(raw.as_str());
        let entries: Vec<(Vec<&str>, Value)> = match name.as_str() {
            "bind_ip" => vec![(vec!["net", "bindIp"], text())],
            "maxConns" => vec![(
                vec!["net", "maxIncomingConnections"],
                Value::Int64(i64::try_from(o.max_conns).unwrap_or(i64::MAX)),
            )],
            "dbpath" => {
                vec![(vec!["storage", "dbPath"], Value::from(o.dbpath.display().to_string()))]
            }
            "logpath" => vec![
                (vec!["systemLog", "destination"], Value::from("file")),
                (vec!["systemLog", "path"], text()),
            ],
            "logappend" => vec![(vec!["systemLog", "logAppend"], Value::Boolean(true))],
            "quiet" => vec![(vec!["systemLog", "quiet"], Value::Boolean(true))],
            "verbose" => vec![(vec!["systemLog", "verbosity"], Value::Int32(1))],
            "config" => vec![(vec!["config"], text())],
            cli::TLS_MODE => vec![(vec!["net", "tls", "mode"], text())],
            cli::TLS_CERTIFICATE_KEY_FILE => {
                vec![(vec!["net", "tls", "certificateKeyFile"], text())]
            }
            cli::TLS_CERTIFICATE_KEY_FILE_PASSWORD => {
                vec![(
                    vec!["net", "tls", "certificateKeyFilePassword"],
                    Value::from(cli::REDACTED_PASSWORD),
                )]
            }
            cli::TLS_CA_FILE => vec![(vec!["net", "tls", "CAFile"], text())],
            cli::TLS_PUBLIC_CERTIFICATE_KEY_FILE => {
                vec![(vec!["net", "tls", "publicCertificateKeyFile"], text())]
            }
            cli::ENABLE_ENCRYPTION => {
                vec![(vec!["security", "enableEncryption"], Value::Boolean(true))]
            }
            cli::ENCRYPTION_KEY_FILE => vec![(vec!["security", "encryptionKeyFile"], text())],
            cli::ENCRYPTION_CIPHER_MODE => {
                vec![(vec!["security", "encryptionCipherMode"], text())]
            }
            cli::TLS_CRL_FILE => vec![(vec!["net", "tls", "CRLFile"], text())],
            name if name.starts_with(KMIP_PREFIX) => {
                vec![(vec!["security", "kmip", kmip_key(name)], kmip_value(name, raw))]
            }
            cli::LDAP_SERVERS => vec![(vec!["security", "ldap", "servers"], text())],
            cli::LDAP_TRANSPORT_SECURITY => {
                vec![(vec!["security", "ldap", "transportSecurity"], text())]
            }
            cli::LDAP_BIND_METHOD => vec![(vec!["security", "ldap", "bind", "method"], text())],
            cli::LDAP_QUERY_USER => vec![(vec!["security", "ldap", "bind", "queryUser"], text())],
            cli::LDAP_QUERY_PASSWORD => vec![(
                vec!["security", "ldap", "bind", "queryPassword"],
                Value::from(cli::REDACTED_PASSWORD),
            )],
            cli::LDAP_USER_TO_DN_MAPPING => {
                vec![(vec!["security", "ldap", "userToDNMapping"], text())]
            }
            cli::LDAP_TIMEOUT_MS => vec![(vec!["security", "ldap", "timeoutMS"], text())],
            cli::AUDIT_DESTINATION => vec![(vec!["auditLog", "destination"], text())],
            cli::AUDIT_FORMAT => vec![(vec!["auditLog", "format"], text())],
            cli::AUDIT_PATH => vec![(vec!["auditLog", "path"], text())],
            cli::AUDIT_FILTER => vec![(vec!["auditLog", "filter"], text())],
            cli::AUDIT_RUNTIME_CONFIGURATION => {
                vec![(vec!["auditLog", "runtimeConfiguration"], Value::Boolean(raw == "true"))]
            }
            cli::AUDIT_SCHEMA => vec![(vec!["auditLog", "schema"], text())],
            cli::AUDIT_LOCAL_KEY_FILE => vec![(vec!["auditLog", "localAuditKeyFile"], text())],
            cli::AUDIT_COMPRESSION_MODE => vec![(vec!["auditLog", "compressionMode"], text())],
            cli::BLOCK_COMPRESSOR => {
                vec![(
                    vec![
                        "storage",
                        teseladb_names::STORAGE_ENGINE,
                        "collectionConfig",
                        "blockCompressor",
                    ],
                    text(),
                )]
            }
            cli::AUDIT_ENCRYPTION_KEY_UID => {
                vec![(vec!["auditLog", "auditEncryptionKeyIdentifier"], text())]
            }
            cli::TLS_ALLOW_WITHOUT_CERTIFICATES => {
                vec![(
                    vec!["net", "tls", "allowConnectionsWithoutCertificates"],
                    Value::Boolean(true),
                )]
            }
            cli::TLS_FIPS_MODE => vec![(vec!["net", "tls", "FIPSMode"], Value::Boolean(true))],
            cli::REDACT_CLIENT_LOG_DATA => {
                vec![(vec!["security", "redactClientLogData"], Value::Boolean(true))]
            }
            "setParameter" => {
                let (k, v) = raw.split_once('=').unwrap_or((raw.as_str(), ""));
                vec![(vec!["setParameter", k], Value::from(v))]
            }
            // A flag of TeselaDB alone (`--insecure`) is `true`; an option, its text.
            other if raw.is_empty() => vec![(vec!["teseladb", other], Value::Boolean(true))],
            other => vec![(vec!["teseladb", other], text())],
        };
        for (path, v) in entries {
            out = with_path(out, &path, v);
        }
    }
    out
}

/// `d` with `v` at `path`, creating the documents on the way.
fn with_path(mut d: Document, path: &[&str], v: Value) -> Document {
    match path {
        [] => d,
        [last] => {
            d.insert(*last, v);
            d
        }
        [first, rest @ ..] => {
            let inner = match d.get(first) {
                Some(Value::Document(inner)) => inner.clone(),
                _ => Document::new(),
            };
            d.insert(*first, with_path(inner, rest, v));
            d
        }
    }
}

/// The user id of `root`.
const ROOT_UID: u32 = 0;
/// The reference server's startup warning for a process run as `root`, and its identifier.
pub const RUNNING_AS_ROOT: &str =
    "You are running this process as the root user, which is not recommended";
const RUNNING_AS_ROOT_ID: i32 = 22138;

/// `teseladb start`: runs until `stop()` says so.
pub fn start(
    o: &StartOpts,
    out: &mut dyn Write,
    err: &mut dyn Write,
    stop: &dyn Fn() -> bool,
) -> i32 {
    let log = match log_output(o) {
        Ok(w) => std::sync::Arc::new(Logger::to(o.log_level, o.log_format, w)),
        Err(e) => {
            let _ = writeln!(err, "teseladb: --logpath {}: {e}", display(o.logpath.as_deref()));
            return 1;
        }
    };
    if o.insecure {
        log.warn("insecure mode: no TLS nor authentication", &[]);
    }
    // As the reference server and the reference router 9.0.4 warn at start (measured on 03-11-2026,
    // `getLog` `startupWarnings`).
    if teseladb_sys::effective_uid() == ROOT_UID {
        log.warn(RUNNING_AS_ROOT, &[("id", &RUNNING_AS_ROOT_ID)]);
    }
    if let Some((option, effect)) = tls_port::relaxation(o.tls.mode) {
        log.warn("not secure by default", &[("option", &option), ("effect", &effect)]);
    }
    let lock = match lock_dir(&o.dbpath) {
        Ok(l) => l,
        Err(e) => {
            let _ = writeln!(err, "teseladb: {}: {e}", o.dbpath.display());
            return 1;
        }
    };
    // The master key from the KMIP server (013 FR-028); a rotation stops here, as in the reference
    // server.
    let kmip = match o.at_rest.kmip.as_ref() {
        None => None,
        Some(k) => match with_start_engine(|| {
            kmip::master_key(k, &o.dbpath, &mut |b| teseladb_sys::fill_random(b))
        }) {
            Ok(m) => {
                for line in &m.log {
                    log.info(line, &[]);
                }
                if m.rotated {
                    return 0;
                }
                Some(m)
            }
            Err(e) => {
                let _ = writeln!(err, "teseladb: {e}");
                return 1;
            }
        },
    };
    let kmip_key = kmip.as_ref().map(|m| &m.key);
    let mut cfg = node_config(o);
    sql_thread::set_stack_size(o.sql_stack_size);
    statement_models::set_step_tokens(o.embed.step_tokens);
    // The networks and the mode of the connections to the embedding providers (026 FR-063).
    match embed_outbound::allowed_networks(&o.embed.provider_allowed_networks) {
        Ok(allowed) => embed_provider::configure(allowed, o.tls.fips_mode),
        Err(e) => {
            let _ = writeln!(err, "teseladb: {e}");
            return 1;
        }
    }
    let steps = log.clone();
    cfg.startup_log = node::StartupLog::new(move |msg, fields| steps.info(msg, fields));
    if o.insecure {
        match at_rest::from_opts(&o.at_rest, kmip_key, None) {
            Ok(e) => encrypt(&mut cfg, e, None),
            Err(e) => {
                let _ = writeln!(err, "teseladb: {e}");
                return 1;
            }
        }
    } else {
        match secure(o, &mut cfg, kmip_key, &log) {
            Ok(summary) => log.info(&summary, &[]),
            Err(e) => {
                let _ = writeln!(err, "teseladb: {e}");
                return 1;
            }
        }
    }
    // The audit log's key wrapped by the KMIP server asks it now (013 T042).
    let audit = if o.audit.encryption_key_uid.is_some() && o.audit.kmip.is_some() {
        with_start_engine(|| audit_log::AuditLog::open(&o.audit))
    } else {
        audit_log::AuditLog::open(&o.audit)
    };
    let audit = match audit {
        Ok(a) => a,
        Err(e) => {
            let _ = writeln!(err, "teseladb: {e}");
            return 1;
        }
    };
    let ldap = match ldap_client::LdapServer::from_opts(&o.ldap) {
        Ok(l) => l.map(|l| ldap_client::SharedLdap(std::sync::Arc::new(l))),
        Err(e) => {
            let _ = writeln!(err, "teseladb: {e}");
            return 1;
        }
    };
    // The STS only when AWS IAM authentication is on: the system's authorities are read then.
    let sts = if o.mechanisms.contains(&teseladb_auth::sasl::SaslMechanism::Aws) {
        match sts_client::Sts::from_url(o.aws_sts_url.as_deref(), o.tls.fips_mode) {
            Ok(s) => Some(std::sync::Arc::new(s)),
            Err(e) => {
                let _ = writeln!(err, "teseladb: {e}");
                return 1;
            }
        }
    } else {
        None
    };
    let kerberos = if o.mechanisms.contains(&teseladb_auth::sasl::SaslMechanism::Gssapi) {
        let name = std::env::var("KRB5_KTNAME").unwrap_or_else(|_| DEFAULT_KEYTAB.to_owned());
        match keytab(&name) {
            Ok(k) => Some(std::sync::Arc::new(k)),
            Err(e) => {
                let _ = writeln!(err, "teseladb: gssapi could not acquire server credential: {e}");
                return 1;
            }
        }
    } else {
        None
    };
    let oidc = if o.mechanisms.contains(&teseladb_auth::sasl::SaslMechanism::Oidc) {
        let json = o.oidc_providers.as_deref().unwrap_or("[]");
        match oidc_client::Oidc::from_json(json, o.tls.fips_mode) {
            Ok(p) => Some(std::sync::Arc::new(p)),
            Err(e) => {
                let _ = writeln!(err, "teseladb: {e}");
                return 1;
            }
        }
    } else {
        None
    };
    cfg.service.audit.clone_from(&audit);
    cfg.service.ldap = ldap;
    cfg.service.sts = sts;
    cfg.service.oidc = oidc;
    cfg.service.kerberos = kerberos;
    let data = o.dbpath.clone();
    // The engine's files and O_DIRECT (012 FR-003, 023 FR-010): the engine runs every core's
    // disk; `--direct-io` (`NodeConfig::files`, set above) says what it does where the file
    // system has no O_DIRECT.
    // Every core's disk is rooted at the data directory.
    cfg.shared_files = true;
    let node = match Node::start(cfg, DiskPlace::Files(data.clone()), Some(lock)) {
        Ok(n) => n,
        Err(e) => {
            let _ = writeln!(err, "teseladb: {e}");
            return 1;
        }
    };
    if let Some(a) = &audit {
        let options = parsed_options(o);
        a.system(AuditType::Startup, teseladb_auth::audit_param::startup(&options));
    }
    // A KMIP key that stops being active stops the node (`--kmipKeyStatePollingSeconds`).
    let polling = kmip.as_ref().zip(o.at_rest.kmip.as_ref()).and_then(|(m, k)| {
        let every = k.polling.filter(|_| k.activate_keys)?;
        Some((m.id.clone(), k.clone(), every))
    });
    let lost = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let poller = match polling
        .clone()
        .map(|(id, k, every)| kmip::poll(k, id, every, done.clone(), lost.clone()))
    {
        Some(Err(e)) => {
            let _ = writeln!(err, "teseladb: {e}");
            node.stop();
            return 1;
        }
        p => p.and_then(Result::ok),
    };
    let lost_or_stop = || stop() || lost.load(std::sync::atomic::Ordering::Relaxed);
    let mut code = serve(node, o.log_format, &log, out, &lost_or_stop, READY_TIMEOUT);
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(p) = poller {
        p.join();
    }
    if let Some((id, _, _)) = polling.filter(|_| lost.load(std::sync::atomic::Ordering::Relaxed)) {
        log.error(&kmip::lost_message(&id), &[]);
        code = 1;
    }
    if let Some(a) = &audit {
        a.system(AuditType::Shutdown, teseladb_auth::audit_param::shutdown());
    }
    code
}

/// Runs `f`, which asks the KMIP server, where the outbound clients have an engine: before the
/// node's engine runs, one of its own for the duration of `f` (023 FR-024).
fn with_start_engine<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    outbound::with_engine(f)?
}

/// The prefix of the KMIP options, `--kmip<Name>` for `security.kmip.<name>`.
const KMIP_PREFIX: &str = "kmip";

/// `security.kmip.<name>` of `--kmip<Name>`, as the reference server names them.
fn kmip_key(option: &str) -> &str {
    match option {
        cli::KMIP_SERVER_NAME => "serverName",
        cli::KMIP_PORT => "port",
        cli::KMIP_SERVER_CA_FILE => "serverCAFile",
        cli::KMIP_CLIENT_CERTIFICATE_FILE => "clientCertificateFile",
        cli::KMIP_CLIENT_CERTIFICATE_PASSWORD => "clientCertificatePassword",
        cli::KMIP_KEY_IDENTIFIER => "keyIdentifier",
        cli::KMIP_ROTATE_MASTER_KEY => "rotateMasterKey",
        cli::KMIP_CONNECT_RETRIES => "connectRetries",
        cli::KMIP_CONNECT_TIMEOUT_MS => "connectTimeoutMS",
        cli::KMIP_KEY_STATE_POLLING_SECONDS => "keyStatePollingSeconds",
        cli::KMIP_ACTIVATE_KEYS => "activateKeys",
        _ => "useLegacyProtocol",
    }
}

/// The value `getCmdLineOpts` shows for KMIP option `option` given as `raw`: numbers as
/// numbers, booleans as booleans, the password hidden.
fn kmip_value(option: &str, raw: &str) -> Value {
    match option {
        cli::KMIP_PORT
        | cli::KMIP_CONNECT_RETRIES
        | cli::KMIP_CONNECT_TIMEOUT_MS
        | cli::KMIP_KEY_STATE_POLLING_SECONDS => {
            raw.parse::<i32>().map_or_else(|_| Value::from(raw), Value::Int32)
        }
        cli::KMIP_ROTATE_MASTER_KEY | cli::KMIP_ACTIVATE_KEYS | cli::KMIP_USE_LEGACY_PROTOCOL => {
            Value::Boolean(!matches!(raw, "0" | "false" | "no"))
        }
        cli::KMIP_CLIENT_CERTIFICATE_PASSWORD => Value::from(cli::REDACTED_PASSWORD),
        _ => Value::from(raw),
    }
}

/// The secure start (013 FR-004, FR-007): the PKI of the data directory, created on the first
/// start; TLS on the clients' port with the node certificate or the `--tls*` options; clients that
/// authenticate; the `root` user of the credentials file, which core 0 creates while the
/// cluster has no user; and the master key that seals the `$clusterTime` signing keys. Returns
/// the line to log.
fn secure(
    o: &StartOpts,
    cfg: &mut NodeConfig,
    kmip_key: Option<&[u8; at_rest::KEY_LEN]>,
    log: &Logger,
) -> Result<String, String> {
    let mut random = |b: &mut [u8]| teseladb_sys::fill_random(b);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let params = pki::PkiParams { now, node_names: pki::node_names(&node_hosts(o)) };
    if let Some(token) = o.enroll_token.as_ref().filter(|_| pki::unenrolled(&o.dbpath)) {
        let at = o.join.join(",");
        log.info("enrolling with the cluster", &[("join", &at.as_str())]);
        let enrollment = enroll_start::Enrollment {
            token: &token.0,
            seeds: &o.join,
            names: node_hosts(o),
            dir: &o.dbpath,
            fips: o.tls.fips_mode,
        };
        enroll_start::enroll(&enrollment, enroll_start::DEADLINE, log, &mut random)?;
        log.info("enrolled", &[]);
    }
    // The bootstrap directory counts only on the first start (013 FR-035).
    let bootstrap = match o.bootstrap_dir.as_deref().filter(|_| pki::absent(&o.dbpath)) {
        Some(dir) => Some(pki::read_bootstrap(dir).map_err(|e| e.to_string())?),
        None => None,
    };
    let pki = pki::load_or_create_with(&o.dbpath, &params, bootstrap.as_ref(), &mut random)
        .map_err(|e| e.to_string())?;
    let tls = tls_port::build_at_start(&o.tls, &pki)?;
    let peer_tls = pki::peer_tls(&pki, o.tls.fips_mode);
    let admin_tls = tls_port::admin(&o.tls, &pki)?;
    let certificates = certs::Certificates::new(
        o.dbpath.clone(),
        o.tls.clone(),
        tls.clone(),
        peer_tls.clone(),
        params.node_names.clone(),
    )
    .with_admin(admin_tls.clone());
    let certificates = std::sync::Arc::new(certificates);
    // A certificate that names an OCSP responder gets its answer stapled (013 FR-031).
    if !o.tls.ocsp_disabled {
        // The issuer: the next certificate of the chain, an authority of --tlsCAFile or the
        // cluster's CA, whichever signed the leaf.
        let config = tls.config();
        let chain = config.as_ref().map(|c| c.identity.chain.clone()).unwrap_or_default();
        let anchors = config.as_ref().map(|c| c.trust.anchors.clone()).unwrap_or_default();
        let candidates = chain.iter().skip(1).chain(anchors.iter()).chain(std::iter::once(&pki.ca));
        let issuer = chain.first().and_then(|leaf| {
            candidates.clone().find(|c| leaf.verify_signed_by(&c.public_key).is_ok()).cloned()
        });
        // The node keeps the staple fresh on its engine once it runs.
        cfg.ocsp_issuer = issuer;
    }
    cfg.admin_tls = Some(admin_http::AdminTls {
        port: admin_tls,
        ca: pki.ca.clone(),
        node: pki.node_chain.first().map(|c| c.subject.clone()).unwrap_or_default(),
    });
    // The HTTP port speaks TLS as the clients' port does (019 FR-002).
    if let Some(h) = cfg.http.as_mut() {
        h.tls = Some(tls.clone());
    }
    // The port of the SQL sessions speaks TLS with the same certificate (036 FR-012).
    if let Some(r) = cfg.rel.as_mut() {
        r.tls = Some(tls.clone());
        r.access.password = pki::root_password(&o.dbpath).map_err(|e| e.to_string())?;
        r.access.folder = Some(o.dbpath.clone());
    }
    cfg.root_user = pki::root_user(&o.dbpath, &mut random).map_err(|e| e.to_string())?;
    cfg.service =
        ServiceConfig { tls, auth: true, certificates: Some(certificates), ..service_config(o) };
    let encryption = at_rest::from_opts(&o.at_rest, kmip_key, Some(&pki.master_key.0))?;
    encrypt(cfg, encryption, Some(&pki.master_key.0));
    cfg.peer_tls = Some(peer_tls);
    cfg.enroller = Some(enroll::Enroller::new(&pki));
    Ok(pki.summary())
}

/// The text of an error, for the messages of the start and of the clients of the node's
/// services (LDAP, HTTPS, TLS).
pub(crate) fn error_text<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// The text of an error that only has its `Debug` form (the TLS and HTTP state machines).
pub(crate) fn error_debug<E: std::fmt::Debug>(e: E) -> String {
    format!("{e:?}")
}

/// The keytab MIT Kerberos and the reference server read without `KRB5_KTNAME`.
const DEFAULT_KEYTAB: &str = "/etc/krb5.keytab";

/// The keytab of GSSAPI (013 FR-025) named `name` (`KRB5_KTNAME`, with or without `FILE:`, else
/// [`DEFAULT_KEYTAB`]), as MIT Kerberos and the reference server read it; at least one AES key.
fn keytab(name: &str) -> Result<Vec<teseladb_auth::kerberos::ServiceKey>, String> {
    let path = name.strip_prefix("FILE:").unwrap_or(name);
    let data = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let keys = teseladb_auth::kerberos::parse_keytab(&data).map_err(|e| format!("{path}: {e}"))?;
    if keys.is_empty() {
        return Err(format!("{path}: no AES key"));
    }
    Ok(keys)
}

/// The storage of every core sealed with `encryption` (013 FR-015).
fn encrypt(
    cfg: &mut NodeConfig,
    encryption: Option<teseladb_crypto::at_rest::Encryption>,
    cluster: Option<&[u8; 32]>,
) {
    // The keys of the embedding providers are sealed with the same archive keys (026 FR-063, 013 FR-040), whether
    // the node has a cold tier or not.
    let mode =
        encryption.as_ref().map_or(teseladb_crypto::at_rest::CipherMode::Gcm, |e| e.0.mode());
    cfg.service.provider_keys = Some(crate::embed_providers::ProviderRings {
        own: encryption.clone(),
        shared: cluster.map(|k| crate::archive_keys::shared_ring(k, mode)),
        keys: crate::archive_keys::KeyCell::default(),
    });
    cfg.lsm.encryption = encryption.clone();
    cfg.storage.encryption = encryption;
}

fn display(p: Option<&Path>) -> String {
    p.map_or_else(String::new, |p| p.display().to_string())
}

/// Tells in the log what the port of SQL waits for before it takes sessions.
#[derive(Default)]
struct SqlWait(Option<(&'static str, std::time::Instant)>);

impl SqlWait {
    /// Whether it takes them already. If not, what it waits for goes to the log the first time, when it is another thing
    /// and every [`node::READY_REPORT`].
    fn is_over(&mut self, node: &Node, log: &Logger) -> bool {
        let Some(cause) = node.rel_waits_for() else { return true };
        let told = |&(last, at): &(&str, std::time::Instant)| {
            last == cause && at.elapsed() < node::READY_REPORT
        };
        if !self.0.as_ref().is_some_and(told) {
            log.info("SQL does not take sessions yet", &[("waiting_for", &cause)]);
            self.0 = Some((cause, std::time::Instant::now()));
        }
        false
    }
}

/// Says that the node is ready: its line, and in the log.
fn announce(node: &Node, format: Format, log: &Logger, out: &mut dyn Write) {
    let id = node.node_id().0;
    // The address the other nodes call, the one a `--join` of another node gives.
    let peer = node.advertised_peer().to_owned();
    let _ = out.write_all(ready_line(format, id, &node.cluster_id(), &peer).as_bytes());
    let _ = out.flush();
    log.info("node ready", &[("node_id", &id), ("cores", &node.cores())]);
    log::mark_started();
}

/// Waits for the cluster, prints the ready line once the port of SQL, if the node has one, takes sessions, and runs until
/// `stop()`; gives up if the cluster is not ready within `ready_timeout`. SQL has no time of its own: a node that ended
/// halfway through the databases would have to make them again.
pub fn serve(
    node: Node,
    format: Format,
    log: &Logger,
    out: &mut dyn Write,
    stop: &dyn Fn() -> bool,
    ready_timeout: Duration,
) -> i32 {
    log.info("waiting for the cluster to be ready", &[]);
    let report = |v: Option<&logic::Group0View>| {
        let missing = node::not_ready(v);
        // A clock whose bound cannot be written gives no marks, so nothing is proposed: the line
        // says why instead of only what is missing.
        match node.clock_error() {
            Some(e) => log.info(
                "not ready yet",
                &[("missing", &missing), ("clockBoundError", &format!("{e:?}"))],
            ),
            None => log.info("not ready yet", &[("missing", &missing)]),
        }
    };
    if !node.wait_ready_reporting(ready_timeout, node::READY_REPORT, report) {
        log.error("the cluster did not become ready", &[]);
        node.stop();
        return 1;
    }
    // Where the cores run (012 FR-006): every shard is pinned or none is (`engine::shard_cpus`).
    let cpus: Vec<String> = node.cpus().iter().flatten().map(ToString::to_string).collect();
    if !cpus.is_empty() {
        log.info("cores' CPUs", &[("cpus", &cpus.join(","))]);
    }
    for a in node.rel_addrs() {
        log.info("port of SQL", &[("addr", &a.to_string())]);
    }
    if let Some(a) = node.admin_addr() {
        log.info("administration port", &[("addr", &a.to_string())]);
    }
    let mut sql = SqlWait::default();
    let mut announced = sql.is_over(&node, log);
    if announced {
        announce(&node, format, log, out);
    }
    // Whether this node votes in Group 0, and whether it leads the data range, are logged when
    // they change, and so is its role in the data range with its term, which shows how an
    // election went (005 SC-004).
    let (mut voter, mut leading) = (false, false);
    let mut role = None;
    while !stop() && !node.shutdown_requested() {
        if !announced && sql.is_over(&node, log) {
            announced = true;
            announce(&node, format, log, out);
        }
        // As the cores published them at their last tick: asking the cores every 50 ms kept
        // core 0 and the data range's core from resting (H-039).
        let (group0, data) = node.roles();
        if let Some((now_voter, leader)) = group0
            && now_voter != voter
        {
            voter = now_voter;
            log.info("Group 0 membership", &[("voter", &voter), ("leader", &leader.0)]);
        }
        if let Some((now_role, term)) = data {
            if role != Some((now_role, term)) {
                role = Some((now_role, term));
                let name = now_role.map_or_else(|| "none".to_string(), |r| format!("{r:?}"));
                log.info("data range role", &[("role", &name), ("term", &term)]);
            }
            let now_leading = now_role == Some(teseladb_raft::Role::Leader);
            if now_leading != leading {
                leading = now_leading;
                log.info("data range leadership", &[("leader", &leading), ("term", &term)]);
            }
        }
        crate::log::drain(log);
        std::thread::sleep(STOP_POLL);
    }
    crate::log::drain(log);
    log.info("stopping", &[]);
    node.stop();
    0
}

#[cfg(test)]
mod tests {
    /// A release's version is its crate's with the release's suffix (`0.1.0-dev.10` of `0.1.0`): `verify-tag` of the
    /// release workflows refuses any other.
    #[test]
    fn the_version_is_the_crate_s_or_a_release_of_it() {
        assert!(super::VERSION.starts_with(env!("CARGO_PKG_VERSION")), "{}", super::VERSION);
    }

    use super::keytab;

    /// A keytab of MIT's format with one entry of `etype`.
    fn keytab_bytes(etype: u16) -> Vec<u8> {
        let mut e = 1u16.to_be_bytes().to_vec();
        for t in ["TESELA.TEST", teseladb_names::KERBEROS_SERVICE] {
            e.extend_from_slice(&u16::try_from(t.len()).unwrap().to_be_bytes());
            e.extend_from_slice(t.as_bytes());
        }
        e.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 0, 2]);
        e.extend_from_slice(&etype.to_be_bytes());
        e.extend_from_slice(&16u16.to_be_bytes());
        e.extend_from_slice(&[7; 16]);
        let mut out = vec![0x05, 0x02];
        out.extend_from_slice(&i32::try_from(e.len()).unwrap().to_be_bytes());
        out.extend_from_slice(&e);
        out
    }

    #[test]
    fn the_keytab_is_read_with_or_without_file_and_needs_an_aes_key() {
        let dir = std::env::temp_dir().join(format!("teseladb-keytab-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("k.keytab");
        let p = path.to_str().unwrap();
        std::fs::write(&path, keytab_bytes(17)).unwrap();
        assert_eq!(
            keytab(p).unwrap()[0].principal,
            format!("{}@TESELA.TEST", teseladb_names::KERBEROS_SERVICE)
        );
        assert_eq!(keytab(&format!("FILE:{p}")).unwrap().len(), 1);
        std::fs::write(&path, keytab_bytes(23)).unwrap();
        assert_eq!(keytab(p).unwrap_err(), format!("{p}: no AES key"));
        std::fs::write(&path, [0x05, 0x01]).unwrap();
        assert!(keytab(p).unwrap_err().starts_with(&format!("{p}: ")));
        std::fs::remove_dir_all(&dir).unwrap();
        let missing = dir.join("missing.keytab");
        assert!(keytab(missing.to_str().unwrap()).unwrap_err().contains("missing.keytab: "));
    }
}
