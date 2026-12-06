//! `teseladb start --config <file.yaml>` (001 FR-021): the keys of the reference server file and
//! the `teseladb.*` section, the command line over the file, and unknown keys as usage errors.
#![cfg(target_os = "linux")]

use std::io;
use std::path::{Path, PathBuf};

use teseladb_server::cli::{Command, StartOpts, parse_with};
use teseladb_server::config::yaml_args;
use teseladb_server::inference_pool::PoolOpts;
use teseladb_server::log::{Format, Level};

const FULL: &str = "\
storage:
  dbPath: /var/lib/teseladb
net:
  bindIp: localhost
  port: 27018
systemLog:
  destination: file
  path: /var/log/teseladb.log
  logAppend: true
  verbosity: 1
teseladb:
  cores: 4
  memoryLimit: 6G
  directIo: off
  cpuList: 0-3
  peerListen: 127.0.0.1:7100
  adminListen: 127.0.0.1:7200
  join:
    - 127.0.0.1:7101
    - 127.0.0.1:7102
  insecure: true
  logFormat: json
";

/// Parses `args` with `file` as the content of any configuration file.
fn with_file(args: &str, file: &str) -> Result<StartOpts, String> {
    let read = |_: &Path| -> io::Result<Vec<u8>> { Ok(file.as_bytes().to_vec()) };
    let args: Vec<String> = args.split_whitespace().map(String::from).collect();
    match parse_with(&args, &read) {
        Ok(Command::Start(o)) => Ok(*o),
        Ok(other) => panic!("{other:?}"),
        Err(e) => Err(e.to_string()),
    }
}

#[test]
fn every_key_of_the_file() {
    let o = with_file("start --config c.yaml", FULL).unwrap();
    assert_eq!(o.dbpath, PathBuf::from("/var/lib/teseladb"));
    assert_eq!((o.bind_ip.as_str(), o.port), ("localhost", 27018));
    assert_eq!((o.logpath, o.logappend), (Some(PathBuf::from("/var/log/teseladb.log")), true));
    assert_eq!((o.log_level, o.log_format), (Level::Debug, Format::Json));
    assert_eq!(o.cores, Some(4));
    assert_eq!(o.memory_limit, Some(6 << 30));
    assert_eq!(o.direct_io, teseladb_io::engine::DirectIo::Off);
    assert_eq!(o.cpu_list, Some(vec![0, 1, 2, 3]));
    assert_eq!(o.peer_listen.to_string(), "127.0.0.1:7100");
    assert_eq!(o.admin_listen.to_string(), "127.0.0.1:7200");
    assert_eq!(o.join, ["127.0.0.1:7101", "127.0.0.1:7102"]);
    assert!(o.insecure && !o.insecure_allow_remote);
    assert_eq!(o.config, Some(PathBuf::from("c.yaml")));
}

#[test]
fn the_command_line_wins_over_the_file() {
    let o =
        with_file("start --port 1234 --config c.yaml --join 127.0.0.1:9 --log-format text", FULL)
            .unwrap();
    assert_eq!(o.port, 1234);
    assert_eq!(o.join, ["127.0.0.1:9"]);
    assert_eq!(o.log_format, Format::Text);
    assert_eq!(o.dbpath, PathBuf::from("/var/lib/teseladb"), "the rest comes from the file");
    // `--insecure` may come from either; without it the node starts in secure mode.
    let o =
        with_file("start --insecure --config c.yaml", "teseladb:\n  join: 127.0.0.1:5\n").unwrap();
    assert_eq!(o.join, ["127.0.0.1:5"]);
    let secure = with_file("start --config c.yaml", "net:\n  port: 1\n").unwrap();
    assert!(!secure.insecure);
    assert_eq!(secure.port, 1);
    // Quiet, verbosity 0 and null values add nothing.
    let o = with_file(
        "start --config c.yaml",
        "teseladb:\n  insecure: true\n  join: ~\nsystemLog:\n  quiet: true\n  verbosity: 0\n",
    )
    .unwrap();
    assert_eq!((o.log_level, o.join.len()), (Level::Warn, 0));
}

#[test]
fn bad_files_are_usage_errors_that_name_the_file() {
    for (file, what) in [
        ("net:\n  bindIpAll: true\n", "--config c.yaml: unknown key `net.bindIpAll`"),
        ("replication:\n  replSetName: rs0\n", "unknown key `replication.replSetName`"),
        ("net: 5\n", "unknown key `net`"),
        // It only chose between TeselaDB's own executors (023 FR-033).
        ("teseladb:\n  ioExecutor: threads\n", "unknown key `teseladb.ioExecutor`"),
        // An empty mapping is a value of its key, not a section.
        ("net: {}\n", "unknown key `net`"),
        ("teseladb:\n  cores: [1, 2]\n", "`teseladb.cores` takes one value"),
        (
            "teseladb:\n  join: [[a]]\n",
            "--config c.yaml: YAML outside the supported subset at line 2",
        ),
        ("systemLog:\n  destination: syslog\n", "`systemLog.destination`: only `file`"),
        (
            "systemLog:\n  destination: file\n",
            "`systemLog.destination: file` needs `systemLog.path`",
        ),
        ("systemLog:\n  verbosity: x\n", "`systemLog.verbosity`: a number from 0 to 5"),
        ("teseladb:\n  insecure: true\n  cores: 0\n", "--cores: `0` (1 to 256)"),
        ("- a\n", "--config c.yaml: the file is not a mapping"),
    ] {
        let e = with_file("start --config c.yaml", file).unwrap_err();
        assert!(e.contains(what), "{file:?}: {e}");
    }
    let read = |_: &Path| -> io::Result<Vec<u8>> { Err(io::Error::other("no such file")) };
    let args: Vec<String> = ["start", "--config", "gone.yaml"].map(String::from).to_vec();
    let e = parse_with(&args, &read).unwrap_err();
    assert_eq!(e.to_string(), "--config gone.yaml: no such file");
}

#[test]
fn yaml_args_are_command_line_options() {
    assert_eq!(
        yaml_args(b"net:\n  port: 27017\nteseladb:\n  insecure: false\n  join: [a, b]\n").unwrap(),
        ["--port=27017", "--insecure=false", "--join=a,b"]
    );
    assert_eq!(yaml_args(b"").unwrap(), Vec::<String>::new());
}

#[test]
fn set_parameter_in_the_file() {
    let file = "setParameter:\n  enableTestCommands: 1\n";
    assert_eq!(yaml_args(file.as_bytes()), Ok(vec!["--setParameter=enableTestCommands=1".into()]));
    assert!(with_file("start --insecure --config f", file).unwrap().test_commands);
}

#[test]
fn the_parameters_of_the_sql_in_the_file() {
    let file = "setParameter:\n  sqlEnabled: false\n  sqlBatchRows: 2048\n  sqlMaxConcurrentStatements: 4\n  \
                sqlStatementMemoryLimitBytes: 1048576\n  sqlExchangeCreditBytes: 2097152\n  sqlStepBudgetMicros: 300\n  \
                sqlShares: 50\n  sqlSchemaSampleSize: 10\n";
    assert_eq!(
        yaml_args(file.as_bytes()),
        Ok(vec![
            "--setParameter=sqlEnabled=false".into(),
            "--setParameter=sqlBatchRows=2048".into(),
            "--setParameter=sqlMaxConcurrentStatements=4".into(),
            "--setParameter=sqlStatementMemoryLimitBytes=1048576".into(),
            "--setParameter=sqlExchangeCreditBytes=2097152".into(),
            "--setParameter=sqlStepBudgetMicros=300".into(),
            "--setParameter=sqlShares=50".into(),
            "--setParameter=sqlSchemaSampleSize=10".into(),
        ])
    );
}

/// The security file of the battery's `enterprise-auth` and `enterprise-ldap-authz` (013 T036,
/// T037; `tests/compat/tools/external_auth.sh`), the same one the reference server's enterprise
/// edition reads.
const EXTERNAL_AUTH: &str = r#"security:
  ldap:
    servers: ldap:389
    transportSecurity: none
    bind:
      method: simple
      queryUser: "cn=admin,dc=tesela,dc=test"
      queryPassword: "q-pass-1234"
    userToDNMapping: '[{"match": "(.+)", "substitution": "uid={0},ou=people,dc=tesela,dc=test"}]'
    authz:
      queryTemplate: "ou=groups,dc=tesela,dc=test??sub?(&(objectClass=groupOfNames)(member={USER}))"
setParameter:
  authenticationMechanisms: PLAIN,GSSAPI,${name:SASL_AWS},${name:SASL_OIDC},SCRAM-SHA-256
  awsSTSUrl: https://sts:8443
  oidcIdentityProviders: '[{"issuer": "https://idp:8443", "audience": "teseladb", "authNamePrefix": "idp", "clientId": "teseladb-compat", "useAuthorizationClaim": true, "authorizationClaim": "groups", "supportsHumanFlows": false}]'
"#;

#[test]
fn the_security_file_of_the_external_identities() {
    use teseladb_auth::sasl::SaslMechanism;
    let o =
        with_file("start --config c.yaml", teseladb_names::expand_static(EXTERNAL_AUTH)).unwrap();
    assert_eq!(o.ldap.servers.as_deref(), Some("ldap:389"));
    assert_eq!(o.ldap.transport.as_deref(), Some("none"));
    assert_eq!(o.ldap.bind_method.as_deref(), Some("simple"));
    assert_eq!(o.ldap.query_user.as_deref(), Some("cn=admin,dc=tesela,dc=test"));
    assert!(o.ldap.query_password.is_some());
    assert_eq!(
        o.ldap.mapping.as_deref(),
        Some(r#"[{"match": "(.+)", "substitution": "uid={0},ou=people,dc=tesela,dc=test"}]"#)
    );
    assert_eq!(
        o.ldap.authz_query_template.as_deref(),
        Some("ou=groups,dc=tesela,dc=test??sub?(&(objectClass=groupOfNames)(member={USER}))")
    );
    assert_eq!(
        o.mechanisms,
        [
            SaslMechanism::Plain,
            SaslMechanism::Gssapi,
            SaslMechanism::Aws,
            SaslMechanism::Oidc,
            SaslMechanism::ScramSha256
        ]
    );
    assert_eq!(o.aws_sts_url.as_deref(), Some("https://sts:8443"));
    assert!(o.oidc_providers.as_deref().is_some_and(|p| p.contains(r#""authNamePrefix": "idp""#)));
}

/// The embedding options (026 T109, `contracts/options-metrics.md`): their defaults without them.
#[test]
fn the_embedding_options_have_their_defaults() {
    use teseladb_server::cli::EmbedOpts;
    let o = with_file("start", "").unwrap();
    assert_eq!(
        o.embed,
        EmbedOpts {
            query_cache_bytes_per_core: 16 << 20,
            step_tokens: 512,
            job_memory_bytes: 1 << 20,
            model_memory_bytes: 512 << 20,
            queue_bytes_per_core: 64 << 20,
            provider_fail_after: std::time::Duration::from_secs(15 * 60),
            provider_allowed_networks: Vec::new(),
            inference: PoolOpts {
                threads: 0,
                cpu_list: Vec::new(),
                cpu_quota_percent: 100,
                memory_bytes: 1 << 30,
                job_threads: 1,
                queue_jobs: 0,
            },
        }
    );
    assert_eq!(o.embed, EmbedOpts::default());
}

/// 026 T316 (FR-082, FR-102, FR-124): the options of the inference threads, from the command line or the
/// `teseladb.inference` section, with their limits.
#[test]
fn the_inference_options_from_the_command_line_or_the_file_within_their_limits() {
    let o = with_file(
        "start --inference-threads 4 --inference-cpu-list 6-7 --inference-cpu-quota 50% \
         --inference-memory-bytes 256M --inference-job-threads 2",
        "",
    )
    .unwrap();
    let want = PoolOpts {
        threads: 4,
        cpu_list: vec![6, 7],
        cpu_quota_percent: 50,
        memory_bytes: 256 << 20,
        job_threads: 2,
        queue_jobs: PoolOpts::default().queue_jobs,
    };
    assert_eq!(o.embed.inference, want);
    let file = "teseladb:\n  inference:\n    threads: 4\n    cpuList: \"6-7\"\n    cpuQuota: 50\n    \
                memoryBytes: 256M\n    jobThreads: 2\n";
    assert_eq!(with_file("start --config c.yaml", file).unwrap().embed.inference, want);
    for bad in [
        "--inference-threads 257",
        "--inference-cpu-quota 0",
        "--inference-cpu-quota 101",
        "--inference-memory-bytes 1K",
        "--inference-job-threads 0",
        "--inference-cpu-list x",
    ] {
        assert!(with_file(&format!("start {bad}"), "").is_err(), "{bad}");
    }
}

/// 026 T183 (FR-069, FR-079, FR-102): `--embed-queue-bytes`, `--embed-provider-fail-after` and
/// `--embed-provider-allowed-networks`, from the command line or the `teseladb.embed` section, with their limits.
#[test]
fn the_provider_options_from_the_command_line_or_the_file_within_their_limits() {
    use std::time::Duration;
    let o = with_file(
        "start --embed-queue-bytes 128M --embed-provider-fail-after 30m \
         --embed-provider-allowed-networks 10.1.0.0/16,fd00::/8",
        "",
    )
    .unwrap();
    assert_eq!(o.embed.queue_bytes_per_core, 128 << 20);
    assert_eq!(o.embed.provider_fail_after, Duration::from_secs(30 * 60));
    assert_eq!(o.embed.provider_allowed_networks, ["10.1.0.0/16", "fd00::/8"]);
    let file = "teseladb:\n  embed:\n    queueBytes: 1G\n    providerFailAfter: 2h\n    \
                providerAllowedNetworks:\n      - 192.168.10.0/24\n      - 172.16.0.0/12\n";
    assert_eq!(
        yaml_args(file.as_bytes()).unwrap(),
        [
            "--embed-queue-bytes=1G",
            "--embed-provider-fail-after=2h",
            "--embed-provider-allowed-networks=192.168.10.0/24,172.16.0.0/12",
        ]
    );
    let o = with_file("start --config c.yaml", file).unwrap();
    assert_eq!(o.embed.queue_bytes_per_core, 1 << 30);
    assert_eq!(o.embed.provider_fail_after, Duration::from_secs(2 * 3600));
    assert_eq!(o.embed.provider_allowed_networks, ["192.168.10.0/24", "172.16.0.0/12"]);
    for (args, what) in [
        ("--embed-queue-bytes 512K", "--embed-queue-bytes: `512K` (1M to 16G)"),
        ("--embed-queue-bytes 17G", "--embed-queue-bytes: `17G` (1M to 16G)"),
        ("--embed-provider-fail-after 30s", "--embed-provider-fail-after: `30s` (1m to 7d)"),
        ("--embed-provider-fail-after 8d", "--embed-provider-fail-after: `8d` (1m to 7d)"),
        (
            "--embed-provider-fail-after soon",
            "--embed-provider-fail-after: `soon` is not a duration",
        ),
        (
            "--embed-provider-allowed-networks 10.0.0.0/33",
            "--embed-provider-allowed-networks: `10.0.0.0/33` is not a network in CIDR notation",
        ),
        (
            "--embed-provider-allowed-networks example.net",
            "--embed-provider-allowed-networks: `example.net` is not a network in CIDR notation",
        ),
    ] {
        let e = with_file(&format!("start {args}"), "").unwrap_err();
        assert!(e.contains(what), "{args}: {e}");
    }
    let o = with_file("start --embed-queue-bytes 1M --embed-provider-fail-after 7d", "").unwrap();
    assert_eq!(o.embed.queue_bytes_per_core, 1 << 20);
    assert_eq!(o.embed.provider_fail_after, Duration::from_secs(7 * 86_400));
    for opt in
        ["--embed-queue-bytes", "--embed-provider-fail-after", "--embed-provider-allowed-networks"]
    {
        assert!(teseladb_server::cli::USAGE.contains(opt), "{opt} in the usage");
    }
}

/// From the command line, with the units of `--memory-limit`, or from the `teseladb.embed`
/// section of the file; the command line wins.
#[test]
fn the_embedding_options_from_the_command_line_or_the_file() {
    let o = with_file(
        "start --embed-query-cache-bytes 32M --embed-step-tokens 256 \
         --embed-job-memory-bytes 2M --embed-model-memory-bytes 1G",
        "",
    )
    .unwrap();
    assert_eq!(o.embed.query_cache_bytes_per_core, 32 << 20);
    assert_eq!(o.embed.step_tokens, 256);
    assert_eq!(o.embed.job_memory_bytes, 2 << 20);
    assert_eq!(o.embed.model_memory_bytes, 1 << 30);
    let file = "teseladb:\n  embed:\n    queryCacheBytes: 8M\n    stepTokens: 1024\n    \
                jobMemoryBytes: 524288\n    modelMemoryBytes: 2G\n";
    assert_eq!(
        yaml_args(file.as_bytes()).unwrap(),
        [
            "--embed-query-cache-bytes=8M",
            "--embed-step-tokens=1024",
            "--embed-job-memory-bytes=524288",
            "--embed-model-memory-bytes=2G",
        ]
    );
    let o = with_file("start --config c.yaml", file).unwrap();
    assert_eq!(o.embed.query_cache_bytes_per_core, 8 << 20);
    assert_eq!(o.embed.step_tokens, 1024);
    assert_eq!(o.embed.job_memory_bytes, 512 << 10);
    assert_eq!(o.embed.model_memory_bytes, 2 << 30);
    let o = with_file("start --config c.yaml --embed-step-tokens 64", file).unwrap();
    assert_eq!(o.embed.step_tokens, 64);
}

/// The node announces as its free memory of models what `--embed-model-memory-bytes` gives, its
/// default without it (026 FR-014, `data-model.md` §12).
#[test]
fn the_announced_model_memory_follows_the_option() {
    let free = |args: &str| {
        let o = with_file(args, "").unwrap();
        teseladb_server::node_config(&o).inference.model_memory_free
    };
    assert_eq!(free("start --embed-model-memory-bytes 1G"), 1 << 30);
    assert_eq!(free("start --embed-model-memory-bytes 16M"), 16 << 20);
    assert_eq!(free("start"), teseladb_server::cli::EmbedOpts::default().model_memory_bytes);
}

/// `teseladb start` carries the default model (026 FR-012, FR-013, FR-014): the node announces every row of the
/// closed list, the default model's as built-in with the version and SHA-256 of the file in the binary and the others
/// as loadable, and gives Group 0's leader the default model's entry, `READY` and built-in, to register once every node
/// announces it. The process holds the file's static model, which a query finds by the file's SHA-256.
#[test]
fn the_node_carries_and_announces_the_default_model() {
    use teseladb_embed::builtin_list::CLOSED_LIST;
    use teseladb_meta::embedding_models::{ModelSource, ModelState};
    let o = with_file("start", "").unwrap();
    let cfg = teseladb_server::node_config(&o);
    let listed = &cfg.inference.listed;
    assert_eq!(listed.len(), CLOSED_LIST.len(), "every row of the closed list");
    for (row, closed) in listed.iter().zip(CLOSED_LIST) {
        assert_eq!(
            (row.name.as_str(), row.version, row.sha256),
            (closed.name, closed.version, closed.sha256)
        );
        let default = row.name == teseladb_names::MODEL_STATIC_MULTILINGUAL_1;
        assert_eq!(row.builtin, default, "{}: built-in only for the default model", row.name);
    }
    let [entry] = cfg.builtin_models.as_slice() else {
        panic!("one built-in model: {:?}", cfg.builtin_models)
    };
    assert_eq!(entry.name, teseladb_names::MODEL_STATIC_MULTILINGUAL_1);
    assert_eq!((entry.source, entry.state), (ModelSource::Builtin, ModelState::Ready));
    let file = teseladb_embed_default::default_model();
    assert_eq!(entry.sha256, file[file.len() - 32..], "the SHA-256 the file ends with");
    teseladb_server::embed_models::hold_builtins();
    let held = teseladb_server::embed_models::static_model(&entry.sha256)
        .expect("the built-in static model");
    assert_eq!(held.bytes().as_ptr(), file.as_ptr(), "read in place, in the binary's pages");
}

/// Each limit is a usage error that names the option, its value and its range; the edges pass.
#[test]
fn the_embedding_options_out_of_their_limits_are_usage_errors() {
    for (args, what) in [
        ("--embed-query-cache-bytes 32K", "--embed-query-cache-bytes: `32K` (64K to 4G)"),
        ("--embed-query-cache-bytes 5G", "--embed-query-cache-bytes: `5G` (64K to 4G)"),
        ("--embed-query-cache-bytes 0", "--embed-query-cache-bytes: \"0\" is out of range"),
        ("--embed-query-cache-bytes x", "--embed-query-cache-bytes: \"x\" is not a size"),
        ("--embed-step-tokens 15", "--embed-step-tokens: `15` (16 to 8192)"),
        ("--embed-step-tokens 8193", "--embed-step-tokens: `8193` (16 to 8192)"),
        ("--embed-step-tokens -1", "--embed-step-tokens: `-1` (16 to 8192)"),
        ("--embed-job-memory-bytes 32K", "--embed-job-memory-bytes: `32K` (64K to 64M)"),
        ("--embed-job-memory-bytes 65M", "--embed-job-memory-bytes: `65M` (64K to 64M)"),
        ("--embed-model-memory-bytes 8M", "--embed-model-memory-bytes: `8M` (16M to 1T)"),
        ("--embed-model-memory-bytes 2T", "--embed-model-memory-bytes: `2T` (16M to 1T)"),
    ] {
        let e = with_file(&format!("start {args}"), "").unwrap_err();
        assert!(e.contains(what), "{args}: {e}");
    }
    let o = with_file(
        "start --embed-query-cache-bytes 64K --embed-step-tokens 8192 \
         --embed-job-memory-bytes 64M --embed-model-memory-bytes 16M",
        "",
    )
    .unwrap();
    assert_eq!(o.embed.query_cache_bytes_per_core, 64 << 10);
    assert_eq!(o.embed.step_tokens, 8192);
    assert_eq!(o.embed.job_memory_bytes, 64 << 20);
    assert_eq!(o.embed.model_memory_bytes, 16 << 20);
    let e = with_file("start --config c.yaml", "teseladb:\n  embed:\n    stepTokens: 1\n");
    assert!(e.unwrap_err().contains("--embed-step-tokens: `1` (16 to 8192)"));
    assert!(teseladb_server::cli::USAGE.contains("[--embed-step-tokens <n>]"));
}

#[test]
fn redaction_from_the_file_or_the_command_line() {
    let file = "security:\n  redactClientLogData: true\n";
    assert!(with_file("start --config c.yaml", file).unwrap().redact_client_log_data);
    assert!(with_file("start --redactClientLogData", "").unwrap().redact_client_log_data);
    assert!(!with_file("start", "").unwrap().redact_client_log_data);
}

/// `--noscripting` and `security.javascriptEnabled: false` turn JavaScript off, and
/// `getCmdLineOpts` shows `security.javascriptEnabled: false` for both (measured on a reference
/// replica set member 9.0.4 started with `--noscripting` on 02-11; 016 FR-009).
#[test]
fn javascript_is_turned_off_from_the_file_or_the_command_line() {
    let file = "security:\n  javascriptEnabled: false\n";
    let from_file = with_file("start --config c.yaml", file).unwrap();
    let from_flag = with_file("start --noscripting", "").unwrap();
    for o in [&from_file, &from_flag] {
        assert!(o.no_scripting);
        let shown = format!("{:?}", teseladb_server::parsed_options(o));
        assert!(shown.contains(r#"("javascriptEnabled", Boolean(false))"#), "{shown}");
    }
    assert!(!with_file("start", "").unwrap().no_scripting);
    let on = with_file("start --config c.yaml", "security:\n  javascriptEnabled: true\n").unwrap();
    assert!(!on.no_scripting);
}
