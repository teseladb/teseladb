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
pub mod admin_apikeys;
pub mod admin_http;
pub mod admin_model_import;
pub mod admin_models;
pub mod admin_providers;
pub mod admin_roles;
pub mod admin_tenant_state;
pub mod admin_tenants;
pub mod archive_cleanup;
pub mod archive_job;
pub mod archive_keys;
pub mod archive_metrics;
pub mod archive_reads;
pub mod at_rest;
pub mod audit_log;
pub mod authz_lease;
pub mod backend;
pub mod backup;
pub mod balancer_refusals;
pub mod catalog_ops;
pub mod certs;
pub mod checksums;
pub mod cli;
pub mod client_listener;
mod client_session;
pub mod client_tasks;
mod client_xdp;
pub mod clock;
pub mod cluster_auth;
pub mod clustertime_keys;
pub mod config;
pub mod config_db;
pub mod coresm;
pub mod data;
pub mod data_wire;
pub mod dev;
pub mod diag;
pub mod diagnostic_capture;
pub mod embed_catalog;
pub mod embed_driver;
pub mod embed_infer;
pub mod embed_leader;
pub mod embed_metrics;
pub mod embed_models;
pub mod embed_outbound;
pub mod embed_prepare;
pub mod embed_provider;
pub mod embed_providers;
pub mod embed_query;
pub mod embed_ranges;
pub mod embed_remote;
pub mod embed_rerank;
pub mod engine_jobs;
pub mod enroll;
pub mod fold_pool;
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
pub mod lookup;
pub mod lsm_stretch;
pub mod mcp_stdio;
pub mod memory;
pub mod merges;
pub mod meta2_ops;
pub mod node;
pub mod node_ports;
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
pub mod pushed;
pub mod ranges;
pub mod rel;
pub mod relocations;
pub mod removals;
pub mod replica_port;
pub mod replicas;
mod rest_embed;
pub mod rest_executor;
pub mod rollback;
pub mod routes;
pub mod rows_wire;
pub mod search_builder;
pub mod search_segments;
pub mod sessions_ops;
pub mod shard_client;
pub mod shard_port;
pub mod shard_tls;
pub mod slow_scans;
pub mod spill;
pub mod sql;
pub mod sql_dist;
pub mod sql_embed;
pub mod sql_exchange;
pub mod sql_filter_trace;
pub mod sql_filters;
pub mod sql_fragments;
pub mod sql_host;
pub mod sql_passages;
pub mod sql_released;
pub mod sql_rerank;
pub mod sql_stage;
pub mod sql_thread;
pub mod sts_client;
pub mod tenant_limits;
pub mod tenant_reading;
pub mod tls_port;
pub mod transfer;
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
use crate::client_listener::ClientConfig;
use crate::diag::ProcessConfig;
use crate::log::{Format, Logger, json_string};
use crate::node::{Node, NodeConfig, lock_dir};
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
            let key = std::env::var(mcp_stdio::API_KEY_VAR).ok().filter(|k| !k.is_empty());
            mcp_stdio::run(&o, &mut io::stdin().lock(), out, err, key)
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
        native_addr: format!("{}:{}", o.bind_ip, o.port),
        http: http_config(o),
        http_advertise: http_advertise(&o.http_bind, o.http_port),
        sql: sql_config(o),
        rel: rel_config(o),
        flight: flight_config(o),
        join: o.join.clone(),
        client: Some(client_config(o)),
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

/// The port of the BI tools of `teseladb start` (025 FR-070): each address of `--sql-bind` with `--bi-port`, without
/// TLS until [`secure`] gives it the clients' port's; `None` with port 0.
pub fn sql_config(o: &StartOpts) -> Option<crate::sql::listener::SqlPortConfig> {
    (o.bi_port != 0).then(|| crate::sql::listener::SqlPortConfig {
        addrs: bind_addrs(&o.sql_bind, o.bi_port),
        tls: None,
    })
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
            password: None,
        },
    })
}

/// The port of Flight SQL of `teseladb start` (025 FR-076): each address of `--sql-bind` with `--flight-port`, without
/// TLS until [`secure`] gives it the clients' port's with HTTP/2 by ALPN; `None` with port 0.
pub fn flight_config(o: &StartOpts) -> Option<crate::sql::flight::FlightPortConfig> {
    (o.flight_port != 0).then(|| crate::sql::flight::FlightPortConfig {
        addrs: bind_addrs(&o.sql_bind, o.flight_port),
        tls: None,
        settings: teseladb_http::server::Settings::default(),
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

/// The clients' port of `teseladb start`: each address of `--bind_ip` (comma separated, names
/// resolved) with `--port`. A name that does not resolve is left out; with none left the
/// listener fails to start and says so.
pub fn client_config(o: &StartOpts) -> ClientConfig {
    use std::net::ToSocketAddrs;
    let addrs = o
        .bind_ip
        .split(',')
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .flat_map(|h| {
            (h, o.port).to_socket_addrs().map(Iterator::collect).unwrap_or_else(|_| Vec::new())
        })
        .collect::<Vec<_>>();
    let process = ProcessConfig {
        argv: o.argv.clone(),
        parsed: parsed_options(o).to_bytes().unwrap_or_default(),
        dbpath: Some(o.dbpath.clone()),
    };
    ClientConfig {
        max_connections: o.max_conns,
        compressors: o.compressors.clone(),
        test_commands: o.test_commands,
        redact_client_log_data: o.redact_client_log_data,
        javascript_enabled: !o.no_scripting,
        audit_authorization_success: o.audit.authorization_success.unwrap_or(false),
        ocsp_enabled: !o.tls.ocsp_disabled,
        use_internal_authz_for_x509: o.use_internal_authz_for_x509,
        cluster_auth_mode: cluster_auth::mode_or_undefined(o),
        tls_outgoing: cluster_auth::outgoing_tls(o),
        transaction_lifetime_secs: o.transaction_lifetime_secs,
        max_concurrent_transactions: o.max_concurrent_transactions,
        startup: o.startup_parameters.clone(),
        process,
        mechanisms: o.mechanisms.clone(),
        archive: o.archive_url.as_ref().map(|url| crate::archive_job::ArchiveConfig {
            url: url.clone(),
            insecure: o.insecure,
            fips: o.tls.fips_mode,
            ..crate::archive_job::ArchiveConfig::default()
        }),
        ..ClientConfig::new(addrs)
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
            "port" => vec![(vec!["net", "port"], Value::Int32(i32::from(o.port)))],
            "maxConns" => vec![(
                vec!["net", "maxIncomingConnections"],
                Value::Int64(i64::try_from(o.max_conns).unwrap_or(i64::MAX)),
            )],
            "networkMessageCompressors" => {
                vec![(vec!["net", "compression", "compressors"], text())]
            }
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
            cli::NO_SCRIPTING => {
                vec![(vec!["security", "javascriptEnabled"], Value::Boolean(false))]
            }
            cli::JAVASCRIPT_ENABLED => {
                vec![(vec!["security", "javascriptEnabled"], Value::Boolean(raw == "true"))]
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

/// The monotonic clock in milliseconds since the process started: the clock of a JavaScript
/// call's deadline (016 FR-007).
fn js_clock_ms() -> u64 {
    u64::try_from(backend::process_start().elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// The wait of `sleep(ms)` in a JavaScript call: its thread sleeps, as on a reference replica set
/// member.
fn js_sleep(ms: u64) {
    // A command on a shard parks its engine thread; any other thread sleeps (023 FR-018).
    teseladb_io::engine::wait::sleep(std::time::Duration::from_millis(ms));
}

/// What the JavaScript calls of a server read from the process: the clock of their deadline and
/// the wait of `sleep` (016 FR-007), for `teseladb start` and `teseladb dev` alike.
pub(crate) fn install_js_host() {
    teseladb_wire::commands::js::set_clock(js_clock_ms);
    teseladb_wire::commands::js::set_sleeper(js_sleep);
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
    install_js_host();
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
    // `--keyFile` and `--clusterAuthMode`, checked as the reference server checks them (013
    // FR-034).
    if let Err(e) = cluster_auth::mode(o) {
        let _ = writeln!(err, "teseladb: {e}");
        return 1;
    }
    for (option, effect) in cluster_auth::relaxations(o) {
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
    // The cache of embedded queries of each core (026 FR-040).
    embed_query::set_capacity(o.embed.query_cache_bytes_per_core);
    // The networks and the mode of the connections to the embedding providers (026 FR-063).
    match embed_outbound::allowed_networks(&o.embed.provider_allowed_networks) {
        Ok(allowed) => embed_provider::configure(allowed, o.tls.fips_mode),
        Err(e) => {
            let _ = writeln!(err, "teseladb: {e}");
            return 1;
        }
    }
    // The memory a document's embedding job keeps from one text to the next (026 FR-028, FR-049).
    search_builder::set_job_memory(o.embed.job_memory_bytes);
    // How long an error of a provider's whole index repeats before the index turns FAILED (026 FR-069).
    embed_driver::set_fail_after(o.embed.provider_fail_after);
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
    if let Some(client) = cfg.client.as_mut() {
        client.audit.clone_from(&audit);
        client.ldap = ldap;
        client.sts = sts;
        client.oidc = oidc;
        client.kerberos = kerberos;
    }
    let data = o.dbpath.clone();
    // The engine's files and O_DIRECT (012 FR-003, 023 FR-010): the engine runs every core's
    // disk; `--direct-io` (`NodeConfig::files`, set above) says what it does where the file
    // system has no O_DIRECT.
    // The clients' port runs on the engine's shards (023 FR-018); AF_XDP as asked (FR-021).
    if let Some(client) = cfg.client.as_mut() {
        client.xdp.clone_from(&o.net_xdp);
    }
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
    let params = pki::PkiParams { now, node_names: pki::node_names(&o.bind_ip) };
    if let Some(token) = o.enroll_token.as_ref().filter(|_| pki::absent(&o.dbpath)) {
        let at = o.join.join(",");
        log.info("enrolling with the cluster", &[("join", &at.as_str())]);
        enroll_node(o, &token.0, &mut random)?;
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
    // The ports of the SQL speak TLS as the clients' port does (025 FR-070, FR-076): Flight SQL is gRPC over HTTP/2.
    if let Some(s) = cfg.sql.as_mut() {
        s.tls = Some(tls.clone());
    }
    if let Some(r) = cfg.rel.as_mut() {
        r.tls = Some(tls.clone());
        r.access.password = pki::root_password(&o.dbpath).map_err(|e| e.to_string())?;
    }
    if let Some(f) = cfg.flight.as_mut() {
        f.tls = Some(tls.with_alpn(&[b"h2".to_vec()]));
    }
    cfg.root_user = pki::root_user(&o.dbpath, &mut random).map_err(|e| e.to_string())?;
    cfg.client = Some(ClientConfig {
        tls,
        auth: true,
        certificates: Some(certificates),
        ..client_config(o)
    });
    cfg.clustertime_sealer = teseladb_auth::clustertime::KeySealer::new(&pki.master_key.0);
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
    // The cold tier's objects are sealed with the cluster's archive keys, which this ring wraps
    // for the node and the PKI's derived ring for every node (025 FR-066, `archive_keys`).
    if let Some(a) = cfg.client.as_mut().and_then(|c| c.archive.as_mut()) {
        // Every node with a PKI has the shared ring, one without encryption at rest too: it takes
        // the keys through it, reads and seals the objects with them.
        let mode =
            encryption.as_ref().map_or(teseladb_crypto::at_rest::CipherMode::Gcm, |e| e.0.mode());
        a.shared = cluster.map(|c| crate::archive_keys::shared_ring(c, mode));
        a.encryption = encryption.clone();
    }
    // The keys of the embedding providers are sealed with the same archive keys (026 FR-063, 013 FR-040), whether
    // the node has a cold tier or not.
    if let Some(c) = cfg.client.as_mut() {
        let mode =
            encryption.as_ref().map_or(teseladb_crypto::at_rest::CipherMode::Gcm, |e| e.0.mode());
        c.provider_keys = Some(crate::embed_providers::ProviderRings {
            own: encryption.clone(),
            shared: cluster.map(|k| crate::archive_keys::shared_ring(k, mode)),
            keys: crate::archive_keys::KeyCell::default(),
        });
    }
    cfg.lsm.encryption = encryption.clone();
    cfg.storage.encryption = encryption;
}

/// Enrolls this node (013 FR-005): steps 1 to 3 of `pki-and-enrollment.md` against the first
/// address of `--join`, then the PKI goes to the data directory. A failure names its step and
/// leaves the directory without a PKI.
fn enroll_node(
    o: &StartOpts,
    text: &str,
    random: &mut dyn FnMut(&mut [u8]) -> std::io::Result<()>,
) -> Result<(), String> {
    use teseladb_tls::{ClientConfig, Trust};
    let token = enroll::Token::parse(text).map_err(|e| e.to_string())?;
    if o.join.is_empty() {
        return Err("--enroll-token needs --join <ip:port>".to_owned());
    }
    let mut seed = [0u8; enroll::KEY_RANDOM_LEN];
    random(&mut seed).map_err(|e| e.to_string())?;
    let node_key =
        teseladb_x509::PrivateKey::generate_ec(teseladb_crypto::ec::NamedCurve::P256, &seed)
            .map_err(|_| enroll::EnrollError::Key.to_string())?;
    seed.fill(0);
    let names: Vec<String> =
        o.bind_ip.split(',').map(str::trim).filter(|h| !h.is_empty()).map(str::to_owned).collect();
    let req = teseladb_io::peer::EnrollRequest {
        token_id: token.id,
        secret: token.secret,
        name: names.join(","),
        public_key: node_key.public_key().to_spki(),
    };
    let trust = Trust { pinned: Some(token.fingerprint), ..Trust::anchors(Vec::new()) };
    let client = ClientConfig::new(trust);
    let client = std::sync::Arc::new(if o.tls.fips_mode { client.fips() } else { client });
    // `--join` is a list of seeds: the first that accepts the request enrolls the node, so a seed that is gone does not
    // stop it while another answers. Each seed's failure goes in the error when none accepts.
    let mut failures = Vec::new();
    let mut accepted = None;
    for addr in &o.join {
        match teseladb_io::handshake::request_enroll(addr, &req, &client) {
            Ok(Ok(a)) => {
                accepted = Some(a);
                break;
            }
            Ok(Err(e)) => failures.push(format!("enrollment, step 3 ({addr} refused it): {e}")),
            Err(e) => failures
                .push(format!("enrollment, steps 1-2 (TLS with {addr} and the request): {e}")),
        }
    }
    let accepted = accepted.ok_or_else(|| failures.join("; "))?;
    let bad = |what: &str| format!("enrollment, step 3: the answer {what}");
    let ca = teseladb_x509::Certificate::from_der(&accepted.ca).map_err(|_| bad("has no CA"))?;
    if enroll::fingerprint(&ca) != token.fingerprint {
        return Err(bad("names another CA"));
    }
    let cert = teseladb_x509::Certificate::from_der(&accepted.certificate)
        .map_err(|_| bad("has no certificate"))?;
    if cert.public_key != node_key.public_key() || cert.verify_signed_by(&ca.public_key).is_err() {
        return Err(bad("has a certificate that is not this node's"));
    }
    let (master, ca_key) =
        enroll::open_sealed(&node_key, &accepted.sealed).map_err(|e| e.to_string())?;
    pki::write_enrolled(&o.dbpath, &master, &ca, &ca_key, &node_key, &cert, random)
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn display(p: Option<&Path>) -> String {
    p.map_or_else(String::new, |p| p.display().to_string())
}

/// Waits for the node to be ready, prints the ready line and runs until `stop()`; gives up if
/// the cluster is not ready within `ready_timeout`.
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
    let id = node.node_id().0;
    // The address the other nodes call, the one a `--join` of another node gives.
    let peer = node.advertised_peer().to_owned();
    let _ = out.write_all(ready_line(format, id, &node.cluster_id(), &peer).as_bytes());
    let _ = out.flush();
    log.info("node ready", &[("node_id", &id), ("cores", &node.cores())]);
    // Where the cores run (012 FR-006): every shard is pinned or none is (`engine::shard_cpus`).
    let cpus: Vec<String> = node.cpus().iter().flatten().map(ToString::to_string).collect();
    if !cpus.is_empty() {
        log.info("cores' CPUs", &[("cpus", &cpus.join(","))]);
    }
    log::mark_started();
    for a in node.client_addrs() {
        log.info("clients' port", &[("addr", &a.to_string())]);
    }
    if let Some(a) = node.admin_addr() {
        log.info("administration port", &[("addr", &a.to_string())]);
    }
    // Whether this node votes in Group 0, and whether it leads the data range, are logged when
    // they change, and so is its role in the data range with its term, which shows how an
    // election went (005 SC-004).
    let (mut voter, mut leading) = (false, false);
    let mut role = None;
    while !stop() && !node.shutdown_requested() {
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
    quiesce(&node, log, QUIESCE_LONGEST, QUIESCE_QUIET);
    log.info("stopping", &[]);
    node.stop();
    0
}

/// The longest quiesce period of a stop: the reference router's default for a signal, 15 s.
pub const QUIESCE_LONGEST: Duration = Duration::from_secs(15);
/// The quiesce period ends earlier once no client has started a command other than the
/// handshake for this long: the drivers learnt from their `hello` that the node stops.
pub const QUIESCE_QUIET: Duration = Duration::from_secs(1);

/// The quiesce period of a stop (007 FR-027): the drivers' monitors get `ShutdownInProgress` and
/// stop choosing the node while its connections still answer, so that none of them closes under
/// a command a driver is starting, which some drivers then wait for forever. It lasts until no
/// client started a command other than the handshake for `quiet`, and never past `longest`.
pub fn quiesce(node: &Node, log: &Logger, longest: Duration, quiet: Duration) {
    let started = std::time::Instant::now();
    node.quiesce();
    log.info("quiesce", &[]);
    while started.elapsed() < longest && node.quiet_for() < quiet {
        std::thread::sleep(STOP_POLL.min(quiet));
    }
    let took = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    log.info("quiesce ended", &[("ms", &took)]);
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
