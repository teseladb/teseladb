//! The command line of the contract `cli-base.md` (001 FR-017): defaults, every option in both
//! forms, `start` without `--insecure` until 013, the insecure-mode rules, the errors and the
//! binary's exit codes.
#![cfg(target_os = "linux")]

/// The writer of the graph format of the importer's tests, shared with them.
#[path = "../../teseladb-embed/src/import/tests/onnx.rs"]
#[allow(dead_code)]
mod onnx;

use std::path::PathBuf;
use std::process::Command as Process;
use teseladb_io::engine::DirectIo;
use teseladb_io::engine::disk::DiskPlace;

use teseladb_server::cli::{Command, StartOpts, USAGE, parse, parse_with};
use teseladb_server::log::{Format, Level};

fn args(s: &str) -> Vec<String> {
    s.split_whitespace().map(String::from).collect()
}

/// `start` with an empty file behind any `--config`.
fn start(s: &str) -> StartOpts {
    match parse_with(&args(s), &|_| Ok(Vec::new())) {
        Ok(Command::Start(o)) => *o,
        other => panic!("{s}: {other:?}"),
    }
}

fn bad(s: &str) -> String {
    parse(&args(s)).expect_err(s).to_string()
}

#[test]
fn start_defaults() {
    let o = start("start --insecure");
    assert_eq!(o.dbpath, PathBuf::from("./teseladb-data"));
    assert_eq!(o.cores, None, "the machine's logical cores");
    assert_eq!(o.memory_limit, None, "three quarters of the process's memory");
    assert_eq!(o.direct_io, DirectIo::Auto);
    assert_eq!(o.cpu_list, None, "the CPUs the process may use");
    assert_eq!((o.bind_ip.as_str(), o.port), ("127.0.0.1", 27017));
    assert_eq!(o.peer_listen.to_string(), "127.0.0.1:27100");
    assert_eq!(o.admin_listen.to_string(), "127.0.0.1:27200");
    assert!(o.join.is_empty());
    assert!(o.insecure && !o.insecure_allow_remote);
    assert_eq!((o.log_format, o.log_level), (Format::Text, Level::Info));
    assert_eq!((o.config, o.logpath, o.logappend), (None, None, false));
}

#[test]
fn every_start_option_in_both_forms() {
    let o = start(
        "start --insecure --dbpath /d --cores 4 --bind_ip localhost --port=27018 \
         --peer-listen 127.0.0.1:7000 --admin-listen=127.0.0.1:7001 \
         --join 127.0.0.1:9,,127.0.0.1:10 --log-format json --config c.yaml \
         --logpath /l.log --logappend=yes --quiet",
    );
    assert_eq!(o.dbpath, PathBuf::from("/d"));
    assert_eq!(o.cores, Some(4));
    assert_eq!((o.bind_ip.as_str(), o.port), ("localhost", 27018));
    assert_eq!(o.peer_listen.to_string(), "127.0.0.1:7000");
    assert_eq!(o.admin_listen.to_string(), "127.0.0.1:7001");
    assert_eq!(o.join, ["127.0.0.1:9", "127.0.0.1:10"]);
    assert_eq!((o.log_format, o.log_level), (Format::Json, Level::Warn));
    assert_eq!(o.config, Some(PathBuf::from("c.yaml")));
    assert_eq!((o.logpath, o.logappend), (Some(PathBuf::from("/l.log")), true));
    assert_eq!(start("start --insecure --verbose").log_level, Level::Debug);
    // The node's memory (012 FR-013), in bytes or with a unit.
    assert_eq!(start("start --insecure --memory-limit 8G").memory_limit, Some(8 << 30));
    assert_eq!(start("start --insecure --memory-limit=1048576").memory_limit, Some(1 << 20));
    assert!(bad("start --insecure --memory-limit 3X").starts_with("--memory-limit: "));
    // The engine's files and the cores' CPUs (012 FR-003, FR-006; 023 FR-027, FR-033).
    let o = start("start --insecure --direct-io off --cpu-list 0-2,7");
    assert_eq!(o.direct_io, DirectIo::Off);
    assert_eq!(o.cpu_list, Some(vec![0, 1, 2, 7]));
    assert_eq!(start("start --insecure --direct-io on").direct_io, DirectIo::On);
    assert!(bad("start --insecure --direct-io yes").starts_with("--direct-io: "));
    // The options that only chose between TeselaDB's own executors are gone (023 FR-033):
    // unknown options, as any other.
    let gone = bad("start --insecure --io-executor uring");
    assert!(gone.contains("unknown option --io-executor"), "{gone}");
    let gone = bad("start --insecure --io-uring-sqpoll");
    assert!(gone.contains("unknown option --io-uring-sqpoll"), "{gone}");
    assert!(!USAGE.contains("--io-executor") && !USAGE.contains("--io-uring-sqpoll"));
    // The options of the dedicated nodes are in the usage (025 FR-080).
    assert!(USAGE.contains("[--tags <key=value>,...] [--non-voting]"), "{}", *USAGE);
    assert!(bad("start --insecure --cpu-list 3-1").starts_with("--cpu-list: "));
    let few = bad("start --insecure --cores 4 --cpu-list 0-1");
    assert!(few.contains("--cpu-list names 2 CPUs for 4 cores"), "{few}");
    assert!(!start("start --insecure --logappend=no").logappend);
    // Addresses that are not loopback with --insecure only when asked for.
    let o = start(
        "start --insecure --insecure-allow-remote --bind_ip 0.0.0.0 --peer-listen 0.0.0.0:1 \
         --advertise 10.0.0.5",
    );
    assert!(o.insecure_allow_remote);
    assert_eq!(o.bind_ip, "0.0.0.0");
    // The bootstrap directory of a first start (013 FR-035), on the command line and in YAML;
    // it gives the PKI, which --insecure does not create.
    assert_eq!(start("start --bootstrap-dir /boot").bootstrap_dir, Some(PathBuf::from("/boot")));
    let yaml = teseladb_server::config::yaml_args(b"teseladb:\n  bootstrapDir: /boot\n").unwrap();
    assert_eq!(yaml, ["--bootstrap-dir=/boot"]);
    let both = bad("start --insecure --bootstrap-dir /boot");
    assert!(both.contains("--bootstrap-dir"), "{both}");
}

#[test]
fn secure_mode_is_the_default_and_listens_anywhere() {
    let o = start("start --dbpath /d");
    assert!(!o.insecure && !o.insecure_allow_remote);
    let o = start(
        "start --bind_ip 0.0.0.0 --peer-listen 0.0.0.0:1 --admin-listen 0.0.0.0:2 --advertise db1",
    );
    assert_eq!(o.bind_ip, "0.0.0.0");
    assert!(bad("start --insecure-allow-remote").contains("--insecure"));
}

/// The address the other nodes call this one at (`--advertise`, `teseladb.advertise`): the IP of
/// `--peer-listen` by default, a name or an IP otherwise, and needed when `--peer-listen` listens
/// on every address, since no node can call 0.0.0.0 and the second would join with the name of
/// the first.
#[test]
fn advertise_names_the_node_to_its_peers() {
    assert_eq!(start("start --insecure").advertise, None);
    assert_eq!(
        start("start --peer-listen 0.0.0.0:1 --advertise tdb-n1").advertise.as_deref(),
        Some("tdb-n1")
    );
    assert_eq!(
        start("start --peer-listen [::]:1 --advertise=fd00::5").advertise.as_deref(),
        Some("fd00::5")
    );
    let yaml = teseladb_server::config::yaml_args(b"teseladb:\n  advertise: tdb-n1\n").unwrap();
    assert_eq!(yaml, ["--advertise=tdb-n1"]);
    for (cmd, what) in [
        (
            "start --peer-listen 0.0.0.0:27100",
            "--peer-listen 0.0.0.0:27100 listens on every address",
        ),
        ("start --peer-listen [::]:27100", "--advertise"),
        ("start --advertise=", "--advertise: expected an IP or a host name"),
        ("start --advertise tdb-n1:27100", "--advertise: the port is the one of --peer-listen"),
        ("start --advertise 0.0.0.0", "--advertise 0.0.0.0: no node can call it"),
        ("start --advertise ::", "--advertise ::: no node can call it"),
        ("start --advertise bad/name", "--advertise: expected an IP or a host name"),
    ] {
        let m = bad(cmd);
        assert!(m.contains(what), "{cmd}: {m}");
    }
}

#[test]
fn errors_name_what_is_wrong() {
    for (cmd, what) in [
        ("bogus", "unknown subcommand `bogus`"),
        ("start --insecure --nope", "unknown option --nope"),
        ("start --insecure --cores", "--cores needs a value"),
        ("start --insecure --cores 0", "--cores: `0` (1 to 256)"),
        ("start --insecure --cores 257", "--cores"),
        ("start --insecure --cores x", "--cores"),
        ("start --insecure --port 70000", "--port"),
        ("start --insecure --peer-listen nowhere", "--peer-listen: expected <ip>:<port>"),
        ("start --insecure --admin-listen 1.2.3", "--admin-listen"),
        ("start --insecure --log-format xml", "--log-format: unknown log format `xml`"),
        ("start --insecure --bind_ip 0.0.0.0", "--bind_ip 0.0.0.0: with --insecure only loopback"),
        ("start --insecure --peer-listen 10.0.0.1:1", "--peer-listen 10.0.0.1"),
        ("start --insecure --admin-listen 10.0.0.1:1", "--admin-listen 10.0.0.1"),
        ("start --insecure-allow-remote", "--insecure-allow-remote only makes sense"),
        ("start --insecure=maybe", "--insecure: expected a boolean, got `maybe`"),
        ("start --insecure --quiet --verbose", "--quiet and --verbose"),
        ("start --insecure stray", "`teseladb start` takes no argument `stray`"),
        ("dev --nodes 0", "--nodes: `0` (1 to 7)"),
        ("dev --nodes 8", "--nodes"),
        ("dev --cores 0", "--cores"),
        ("dev --join x", "unknown option --join"),
        ("dev extra", "`teseladb dev` takes no argument `extra`"),
    ] {
        let m = bad(cmd);
        assert!(m.contains(what), "{cmd}: {m}");
    }
    assert_eq!(bad(""), *USAGE);
}

#[test]
fn dev_version_and_help() {
    match parse(&args("dev")).unwrap() {
        Command::Dev(d) => assert_eq!((d.nodes, d.cores), (3, 1)),
        other => panic!("{other:?}"),
    }
    match parse(&args("dev --nodes 5 --cores=2")).unwrap() {
        Command::Dev(d) => assert_eq!((d.nodes, d.cores, d.test_commands), (5, 2, false)),
        other => panic!("{other:?}"),
    }
    match parse(&args("dev --setParameter enableTestCommands=1")).unwrap() {
        Command::Dev(d) => assert!(d.test_commands),
        other => panic!("{other:?}"),
    }
    assert!(parse(&args("dev --setParameter other=1")).is_err());
    // A node of the development cluster, as `teseladb dev` starts its child processes.
    let member = "dev-member --nodes 3 --cores 2 --port 0 --member 2 --join 127.0.0.1:7,127.0.0.1:8 \
                  --seed 9 --setParameter enableTestCommands=1";
    match parse(&args(member)).unwrap() {
        Command::DevMember(m) => {
            assert_eq!((m.dev.nodes, m.dev.cores, m.dev.port, m.member), (3, 2, 0, 2));
            assert_eq!(m.join, ["127.0.0.1:7", "127.0.0.1:8"]);
            assert_eq!((m.seed, m.dev.test_commands), (Some(9), true));
        }
        other => panic!("{other:?}"),
    }
    match parse(&args("dev-member")).unwrap() {
        Command::DevMember(m) => assert_eq!((m.member, m.join.len(), m.seed), (0, 0, None)),
        other => panic!("{other:?}"),
    }
    assert!(parse(&args("dev-member --seed x")).unwrap_err().0.contains("--seed"));
    assert!(parse(&args("dev-member --member 7")).unwrap_err().0.contains("--member"));
    assert_eq!(parse(&args("--version")).unwrap(), Command::Version);
    assert_eq!(parse(&args("--help")).unwrap(), Command::Help);
    assert_eq!(parse(&args("-h")).unwrap(), Command::Help);
}

fn binary(args: &[&str]) -> (i32, String, String) {
    let out = Process::new(env!("CARGO_BIN_EXE_teseladb")).args(args).output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn the_binary_answers_with_the_contract_exit_codes() {
    let (code, out, _) = binary(&["--version"]);
    assert_eq!(code, 0);
    assert!(out.starts_with("teseladb ") && out.contains(env!("CARGO_PKG_VERSION")), "{out}");
    let (code, out, _) = binary(&["--help"]);
    assert_eq!((code, out.as_str()), (0, *USAGE));
    let (code, _, err) = binary(&["start", "--insecure-allow-remote"]);
    assert_eq!(code, 2);
    assert!(err.contains("--insecure-allow-remote"), "{err}");
    let (code, _, err) = binary(&["start", "--insecure", "--cores", "0"]);
    assert_eq!(code, 2);
    assert!(err.contains("--cores"), "{err}");
    let (code, _, err) = binary(&[]);
    assert_eq!(code, 2);
    assert!(err.contains("usage:"), "{err}");
}

/// The transactions' parameters at startup, with a reference replica set member 9.0.4's messages
/// (008 FR-010, FR-020; measured on 31-10-2026).
#[test]
fn set_parameter_takes_the_transactions_limits() {
    let o = start("start --insecure");
    assert_eq!((o.transaction_lifetime_secs, o.max_concurrent_transactions), (60, 10_000));
    let o = start(
        "start --insecure --setParameter transactionLifetimeLimitSeconds=5 \
         --setParameter maxConcurrentMultiDocumentTransactions=0",
    );
    assert_eq!((o.transaction_lifetime_secs, o.max_concurrent_transactions), (5, 0));
    let name = "maxConcurrentMultiDocumentTransactions";
    for v in ["a", "2.5"] {
        assert_eq!(
            bad(&format!("start --insecure --setParameter {name}={v}")),
            format!("Bad value for parameter \"{name}\": Did not consume whole string.")
        );
    }
    assert_eq!(
        bad(&format!("start --insecure --setParameter {name}=-1")),
        format!(
            "Bad value for parameter \"{name}\": Invalid value for parameter {name}: -1 is not \
             greater than or equal to 0"
        )
    );
    let name = "transactionLifetimeLimitSeconds";
    assert_eq!(
        bad(&format!("start --insecure --setParameter {name}=0")),
        format!(
            "Bad value for parameter \"{name}\": Invalid value for parameter {name}: 0 is not \
             greater than or equal to 1"
        )
    );
}

#[test]
fn set_parameter_turns_the_test_commands_on() {
    assert!(!start("start --insecure").test_commands);
    assert!(start("start --insecure --setParameter enableTestCommands=1").test_commands);
    assert!(start("start --insecure --setParameter=enableTestCommands=true").test_commands);
    // The last one wins, as each repetition adds to the list.
    let o = start(
        "start --insecure --setParameter enableTestCommands=1 --setParameter enableTestCommands=0",
    );
    assert!(!o.test_commands);
    assert_eq!(
        bad("start --insecure --setParameter nope=1"),
        "Illegal --setParameter parameter: \"nope\""
    );
    // useInternalAuthzForX509 takes the four spellings the reference server 9.0.4 takes (013
    // FR-033).
    assert!(!start("start --insecure").use_internal_authz_for_x509);
    for (v, on) in [("true", true), ("1", true), ("false", false), ("0", false)] {
        let o = start(&format!("start --insecure --setParameter useInternalAuthzForX509={v}"));
        assert_eq!(o.use_internal_authz_for_x509, on, "{v}");
    }
    for v in ["yes", "FALSE"] {
        assert_eq!(
            bad(&format!("start --insecure --setParameter useInternalAuthzForX509={v}")),
            "Bad value for parameter \"useInternalAuthzForX509\": Value is not a valid boolean"
        );
    }
    // A parameter that exists but cannot be set at startup (measured on the reference server
    // 9.0.4).
    assert_eq!(
        bad("start --insecure --setParameter authSchemaVersion=5"),
        "Cannot use --setParameter to set \"authSchemaVersion\" at startup"
    );
    assert!(bad("start --insecure --setParameter enableTestCommands=2").contains("boolean"));
    assert!(bad("start --insecure --setParameter enableTestCommands").contains("<name>=<value>"));
}

/// A `--cpu-list` CPU the process may not run on stops the start (012 FR-006).
#[test]
fn a_cpu_the_process_may_not_use_stops_the_start() {
    let dir = std::env::temp_dir().join(format!("teseladb-cli-cpu-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let out = Process::new(env!("CARGO_BIN_EXE_teseladb"))
        .args(["start", "--insecure", "--cores", "1", "--port", "0", "--peer-listen"])
        .args(["127.0.0.1:0", "--admin-listen", "127.0.0.1:0", "--cpu-list", "1023", "--dbpath"])
        .arg(dir.join("data"))
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("--cpu-list: the process may not run on CPU 1023"), "{err}");
}

#[test]
fn gssapi_stops_the_start_without_a_keytab() {
    let dir = std::env::temp_dir().join(format!("teseladb-cli-gssapi-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let keytab = dir.join("missing.keytab");
    let out = Process::new(env!("CARGO_BIN_EXE_teseladb"))
        .args(["start", "--cores", "1", "--port", "0", "--peer-listen", "127.0.0.1:0"])
        .args(["--admin-listen", "127.0.0.1:0", "--dbpath"])
        .arg(dir.join("data"))
        .args(["--setParameter", "authenticationMechanisms=GSSAPI,SCRAM-SHA-256"])
        .env("KRB5_KTNAME", format!("FILE:{}", keytab.display()))
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("gssapi could not acquire server credential: "), "{err}");
    assert!(err.contains("missing.keytab"), "{err}");
}

#[test]
fn tags_are_name_value_pairs_sorted_by_name() {
    let o = start("start --insecure --tags rack=r1,dc=east");
    let want = [("dc", "east"), ("rack", "r1")].map(|(n, v)| (n.to_owned(), v.to_owned()));
    assert_eq!(o.tags, want);
    assert!(start("start --insecure").tags.is_empty());
    assert_eq!(bad("start --insecure --tags dc"), "--tags dc: a tag is name=value");
    assert_eq!(bad("start --insecure --tags =x"), "--tags =x: a tag is name=value");
    assert_eq!(bad("start --insecure --tags dc=a,dc=b"), "--tags: tag dc given twice");
}

/// The HTTP port of 019 (FR-002, contract `cli-base.md`): 27080 on the addresses of `--bind_ip`
/// by default, 0 closes it, and with `--insecure` its addresses are loopback too.
#[test]
fn the_http_port_and_its_addresses() {
    let o = start("start --insecure --bind_ip 127.0.0.1,localhost");
    assert_eq!((o.http_port, o.http_bind.as_str()), (27_080, "127.0.0.1,localhost"));
    let o = start("start --insecure --http-port 0 --http-bind ::1");
    assert_eq!((o.http_port, o.http_bind.as_str()), (0, "::1"));
    assert!(teseladb_server::http_config(&o).is_none());
    let o = start("start --insecure --http-port=28080 --http-bind 127.0.0.1");
    let http = teseladb_server::http_config(&o).expect("the port");
    assert_eq!(http.addrs, ["127.0.0.1:28080".parse().unwrap()]);
    assert!(http.tls.is_none());
    // The URI of `/mcp` comes from the configuration, never from a client's `Host` (FR-027).
    let advertised = teseladb_server::node_config(&o).http_advertise;
    assert_eq!(advertised.as_deref(), Some("127.0.0.1:28080"));
    let advertise = teseladb_server::http_advertise;
    assert_eq!(advertise("0.0.0.0, db.example.com", 1).as_deref(), Some("db.example.com:1"));
    assert_eq!(advertise("::1", 2).as_deref(), Some("[::1]:2"));
    assert_eq!(advertise("[::1]", 2).as_deref(), Some("[::1]:2"));
    assert_eq!(advertise("0.0.0.0,::,[::]", 3), None);
    assert_eq!(advertise("", 3), None);
    let e = bad("start --insecure --http-bind 10.0.0.1");
    assert!(e.contains("--http-bind 10.0.0.1: with --insecure only loopback"), "{e}");
    let e = bad("start --insecure --http-port 70000");
    assert!(e.contains("http-port"), "{e}");
    let file = |_: &std::path::Path| {
        Ok(b"teseladb:\n  insecure: true\n  http:\n    port: 29080\n    bind: 127.0.0.2\n".to_vec())
    };
    match parse_with(&args("start --config c.yaml"), &file) {
        Ok(Command::Start(o)) => {
            assert_eq!((o.http_port, o.http_bind.as_str()), (29_080, "127.0.0.2"))
        }
        other => panic!("{other:?}"),
    }
}

/// 036 FR-012, 025 FR-070, FR-076, FR-094, T173: the port of the SQL sessions on 5432, that of the BI tools on 27300 and
/// that of Flight SQL on 27310, on the addresses of `--sql-bind` (those of `--bind_ip` without it); 0 closes each; with `--insecure` their addresses are
/// loopback; the configuration file names them `teseladb.sql.port`, `teseladb.bi.port`, `teseladb.sql.bind` and
/// `teseladb.flight.port`.
#[test]
fn the_ports_of_the_sql_and_their_addresses() {
    let o = start("start --insecure --bind_ip 127.0.0.1,localhost");
    assert_eq!(
        (o.sql_port, o.bi_port, o.flight_port, o.sql_bind.as_str()),
        (5_432, 27_300, 27_310, "127.0.0.1,localhost")
    );
    let o = start("start --insecure --sql-port 0 --bi-port 0 --flight-port 0 --sql-bind ::1");
    assert!(teseladb_server::rel_config(&o).is_none());
    assert!(teseladb_server::sql_config(&o).is_none());
    assert!(teseladb_server::flight_config(&o).is_none());
    let o = start(
        "start --insecure --sql-port 28432 --bi-port=28300 --flight-port 28310 --sql-bind 127.0.0.1 \
         --sql-hba-file rules.conf --sql-password-file first.txt",
    );
    let rel = teseladb_server::rel_config(&o).expect("the port");
    assert_eq!(rel.addrs, ["127.0.0.1:28432".parse().unwrap()]);
    assert!(rel.access.insecure && rel.tls.is_none());
    assert_eq!(rel.access.rules_file, Some("rules.conf".into()));
    assert_eq!(rel.access.password_file, Some("first.txt".into()));
    let sql = teseladb_server::sql_config(&o).expect("the port");
    assert_eq!(sql.addrs, ["127.0.0.1:28300".parse().unwrap()]);
    assert!(sql.tls.is_none(), "--insecure gives no TLS");
    let flight = teseladb_server::flight_config(&o).expect("the port");
    assert_eq!(flight.addrs, ["127.0.0.1:28310".parse().unwrap()]);
    let cfg = teseladb_server::node_config(&o);
    assert!(cfg.rel.is_some() && cfg.sql.is_some() && cfg.flight.is_some());
    // The stack of a message of a SQL session (027 FR-015).
    assert_eq!(o.sql_stack_size, 512 << 10);
    assert_eq!(start("start --insecure --sql-stack-size 1M").sql_stack_size, 1 << 20);
    let e = bad("start --insecure --sql-stack-size 1K");
    assert!(e.contains("--sql-stack-size: `1K` (128K to 64M)"), "{e}");
    let e = bad("start --insecure --sql-bind 10.0.0.1");
    assert!(e.contains("--sql-bind 10.0.0.1: with --insecure only loopback"), "{e}");
    assert!(bad("start --insecure --flight-port 70000").contains("flight-port"));
    let file = |_: &std::path::Path| {
        Ok(b"teseladb:\n  insecure: true\n  sql:\n    port: 29432\n    bind: 127.0.0.2\n    hbaFile: rules.conf\n    passwordFile: first.txt\n  bi:\n    port: 29300\n  flight:\n    port: 29310\n"
            .to_vec())
    };
    match parse_with(&args("start --config c.yaml"), &file) {
        Ok(Command::Start(o)) => {
            assert_eq!(
                (o.sql_port, o.bi_port, o.flight_port, o.sql_bind.as_str()),
                (29_432, 29_300, 29_310, "127.0.0.2")
            );
            assert_eq!(o.sql_hba_file, Some("rules.conf".into()));
            assert_eq!(o.sql_password_file, Some("first.txt".into()));
        }
        other => panic!("{other:?}"),
    }
}

/// 025 FR-063, FR-080 (`contracts/options-metrics.md`): `--archive-url` is empty and `--non-voting` off by default;
/// both are given on the command line and in the configuration file as `teseladb.archive.url` and
/// `teseladb.nonVoting`, and the file's old spelling `teseladb.archiveUrl` is an unknown key.
#[test]
fn the_archive_store_and_the_non_voting_node_on_the_line_and_in_the_file() {
    let o = start("start --insecure");
    assert_eq!((o.archive_url.as_deref(), o.non_voting), (None, false));
    let o = start("start --insecure --archive-url file:///cold --non-voting");
    assert_eq!((o.archive_url.as_deref(), o.non_voting), (Some("file:///cold"), true));
    assert!(bad("start --insecure --archive-url ftp://x").contains("file:///"));
    let file = |_: &std::path::Path| {
        Ok(b"teseladb:\n  insecure: true\n  nonVoting: true\n  archive:\n    url: file:///var/cold\n".to_vec())
    };
    match parse_with(&args("start --config c.yaml"), &file) {
        Ok(Command::Start(o)) => {
            assert_eq!((o.archive_url.as_deref(), o.non_voting), (Some("file:///var/cold"), true));
        }
        other => panic!("{other:?}"),
    }
    let old = teseladb_server::config::yaml_args(b"teseladb:\n  archiveUrl: file:///var/cold\n");
    assert!(
        old.is_err_and(|e| e.contains("teseladb.archiveUrl")),
        "the contract's key is teseladb.archive.url"
    );
}

/// 013 FR-031 and FR-025: `ocspEnabled` takes `1`/`0` as well as `true`/`false`, the last one
/// given counts, another parameter leaves it on, and in FIPS mode the mechanisms named are kept as
/// given.
#[test]
fn set_parameter_ocsp_and_the_mechanisms_in_fips_mode() {
    use teseladb_auth::sasl::SaslMechanism;
    assert!(!start("start").tls.ocsp_disabled);
    assert!(start("start --setParameter ocspEnabled=0").tls.ocsp_disabled);
    let on = "start --setParameter ocspEnabled=false --setParameter ocspEnabled=1";
    assert!(!start(on).tls.ocsp_disabled);
    let o = start("start --setParameter enableTestCommands=1");
    assert!(!o.tls.ocsp_disabled);
    assert_eq!(o.transaction_lifetime_secs, 60);
    let fips = "start --tlsFIPSMode --setParameter authenticationMechanisms=SCRAM-SHA-256";
    assert_eq!(start(fips).mechanisms, vec![SaslMechanism::ScramSha256]);
}

/// Every parameter `getParameter` marks as settable at startup takes `--setParameter`, with the
/// checks of `setParameter` and the startup messages of a reference replica set member 9.0.4 (006
/// FR-037, T067; measured on 05-11-2026); the node starts with them.
#[test]
fn set_parameter_takes_every_parameter_settable_at_startup() {
    use teseladb_wire::commands::server_params::{
        CURSOR_TIMEOUT_MILLIS, HASH_INTERSECTION, MAX_OPERATION_MEMORY, QUERY_STATS_SAMPLE_RATE,
    };
    use teseladb_wire::ingress::ENABLED;
    let o = start(&format!(
        "start --insecure --setParameter {CURSOR_TIMEOUT_MILLIS}=1000 \
         --setParameter {HASH_INTERSECTION}=true --setParameter {QUERY_STATS_SAMPLE_RATE}=0.5 \
         --setParameter {ENABLED}=true"
    ));
    let s = teseladb_server::client_config(&o).sessions();
    assert_eq!(s.params.cursor_timeout_ms, 1000);
    assert!(s.hot.hash_intersection.load(std::sync::atomic::Ordering::Relaxed));
    assert!((s.params.query_stats_sample_rate() - 0.5).abs() < f64::EPSILON);
    assert_eq!(s.ingress.value(ENABLED), teseladb_bson::Value::Boolean(true));
    let bad_value = |name: &str, v: &str, why: &str| {
        assert_eq!(
            bad(&format!("start --insecure --setParameter {name}={v}")),
            format!("Bad value for parameter \"{name}\": {why}"),
            "{name}={v}"
        );
    };
    bad_value(CURSOR_TIMEOUT_MILLIS, "abc", "Did not consume whole string.");
    bad_value(HASH_INTERSECTION, "yes", "Value is not a valid boolean");
    bad_value(QUERY_STATS_SAMPLE_RATE, "x", "Invalid number");
    bad_value(
        MAX_OPERATION_MEMORY,
        "0",
        &format!("Invalid value for parameter {MAX_OPERATION_MEMORY}: 0 is not greater than 0"),
    );
    assert_eq!(
        bad("start --insecure --setParameter clusterAuthMode=x509"),
        "Cannot use --setParameter to set \"clusterAuthMode\" at startup"
    );
}

/// `teseladb admin --node <at> <args>` in this process: exit code, output and errors.
fn admin(at: &str, args: &[&str]) -> (i32, String, String) {
    let argv: Vec<String> =
        ["admin", "--node", at].iter().chain(args).map(|s| (*s).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = teseladb_server::run(&argv, &mut out, &mut err, &|| true);
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

/// The output of `args`, which must succeed.
fn admin_ok(at: &str, args: &[&str]) -> String {
    let (code, out, err) = admin(at, args);
    assert_eq!(code, 0, "{args:?}: {err}");
    out
}

/// 007 T058 (FR-030, FR-033 to FR-036): `teseladb admin tenant` with each option of `limits`,
/// `access`, `usage`, `suspend` and `resume`, as text and with `--format json`, and `tenant list`
/// with the limits, the list and the state (contract `admin-cli.md`).
#[test]
fn the_tenant_subcommands_take_every_option_as_text_and_json() {
    use std::net::SocketAddr;
    use teseladb_server::node::{Node, NodeConfig};
    let cfg = NodeConfig {
        cores: Some(1),
        admin_listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        ..NodeConfig::default()
    };
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(std::time::Duration::from_secs(30)));
    let at = node.admin_addr().unwrap().to_string();
    assert!(admin_ok(&at, &["tenant", "create", "acme"]).starts_with("tenant acme: "));
    // Every limit, each switch and the service user in one call: the answer has them all.
    let set = [
        ("--storage-bytes", "1048576", "storageBytes\t1048576"),
        ("--max-connections", "20", "maxConnections\t20"),
        ("--ops-per-second", "100", "opsPerSecond\t100"),
        ("--max-api-keys", "3", "maxApiKeys\t3"),
        ("--max-time-ms", "30000", "maxTimeMS\t30000"),
        ("--max-concurrent-ops", "4", "maxConcurrentOps\t4"),
        ("--max-write-bytes-per-second", "65536", "maxWriteBytesPerSecond\t65536"),
        ("--max-databases", "5", "maxDatabases\t5"),
        ("--max-collections", "50", "maxCollections\t50"),
        ("--max-search-indexes", "2", "maxSearchIndexes\t2"),
        ("--http", "off", "httpEnabled\tfalse"),
        ("--mcp", "off", "mcpEnabled\tfalse"),
    ];
    let mut argv = vec!["tenant", "limits", "acme"];
    for (opt, value, _) in &set {
        argv.extend([*opt, *value]);
    }
    argv.extend(["--service-user", "svc"]);
    let out = admin_ok(&at, &argv);
    for (_, _, line) in &set {
        assert!(out.lines().any(|l| l == *line), "{line} in {out}");
    }
    assert!(out.contains("serviceUser\t") && out.contains("svc"), "{out}");
    // Without options it shows them; as JSON, one document.
    assert_eq!(admin_ok(&at, &["tenant", "limits", "acme"]), out);
    let json = admin_ok(&at, &["tenant", "limits", "acme", "--format", "json"]);
    let doc = teseladb_bson::extjson::parse(json.trim()).unwrap();
    assert_eq!(doc.get("httpEnabled"), Some(&teseladb_bson::Value::Boolean(false)), "{json}");
    // A bad value and an option of another subcommand are refused with the usage code.
    let (code, _, err) = admin(&at, &["tenant", "limits", "acme", "--http", "maybe"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("on or off"), "{err}");
    let (code, _, err) = admin(&at, &["tenant", "limits", "acme", "--allow", "10.0.0.0/8"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("does not go with this subcommand"), "{err}");
    let (code, _, err) = admin(&at, &["tenant", "limits", "acme", "--max-databases", "x"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("not a whole number"), "{err}");
    // The access list: replaced, shown, cleared.
    let allow = ["tenant", "access", "acme", "--allow", "10.0.0.0/8", "--allow", "192.168.1.7"];
    assert_eq!(admin_ok(&at, &allow), "10.0.0.0/8\n192.168.1.7\n");
    assert_eq!(admin_ok(&at, &["tenant", "access", "acme"]), "10.0.0.0/8\n192.168.1.7\n");
    let json = admin_ok(&at, &["tenant", "access", "acme", "--format", "json"]);
    assert!(json.contains("allowedSources") && json.contains("192.168.1.7"), "{json}");
    // `tenant list` names each limit set, each switch off, the list and the state.
    assert_eq!(admin_ok(&at, &["tenant", "suspend", "acme"]), "tenant acme suspended\n");
    let list = admin_ok(&at, &["tenant", "list"]);
    let line = list.lines().find(|l| l.contains("acme")).unwrap_or_else(|| panic!("{list}"));
    for word in [
        "opsPerSecond=100",
        "httpEnabled=off",
        "mcpEnabled=off",
        "serviceUser=svc",
        "allowedSources=10.0.0.0/8,192.168.1.7",
        "suspended",
    ] {
        assert!(line.split('\t').any(|w| w == word), "{word} in {line}");
    }
    let json = admin_ok(&at, &["tenant", "list", "--format", "json"]);
    assert!(json.contains("\"suspended\":true") || json.contains("\"suspended\" : true"), "{json}");
    assert_eq!(admin_ok(&at, &["tenant", "resume", "acme"]), "tenant acme resumed\n");
    assert!(!admin_ok(&at, &["tenant", "list"]).contains("\tsuspended"));
    assert_eq!(admin_ok(&at, &["tenant", "access", "acme", "--clear"]), "any source\n");
    // The usage: the five fields of the contract, as text and as JSON.
    let usage = admin_ok(&at, &["tenant", "usage", "acme"]);
    for field in ["storageBytes", "connections", "opsTotal", "throttledSeconds", "lastAuth"] {
        assert!(usage.lines().any(|l| l.starts_with(&format!("{field}\t"))), "{field}: {usage}");
    }
    let json = admin_ok(&at, &["tenant", "usage", "acme", "--format", "json"]);
    assert!(
        teseladb_bson::extjson::parse(json.trim()).unwrap().get("opsTotal").is_some(),
        "{json}"
    );
    // A tenant that does not exist: an error with its name.
    let (code, _, err) = admin(&at, &["tenant", "limits", "nobody"]);
    assert_eq!(code, 1);
    assert!(err.contains("nobody"), "{err}");
    node.stop();
}

/// A static model file of `rows` rows named `name`, of a few portions of the administration port.
fn model_file(name: &str, rows: u64) -> Vec<u8> {
    use teseladb_embed::executor as ex;
    use teseladb_embed::tokenizer::normalize::BertNormalizer;
    use teseladb_embed::tokenizer::settings::{Common, TokenizerSettings};
    use teseladb_embed::weights::descriptor::{
        Descriptor, Kind, Level, ParamValue, Parameter, Pooling, TokenizerKind,
    };
    use teseladb_embed::weights::format::DType;
    use teseladb_embed::weights::model_writer::{TensorData, write_model};
    let settings = TokenizerSettings::WordPiece {
        common: Common { unknown_id: 0, chars_per_token: 0, drop_unknown: false },
        normalizer: BertNormalizer::BERT,
        continuation_prefix: "##",
        max_word_chars: 100,
    };
    let d = Descriptor {
        name,
        version: 1,
        level: Level::Static,
        kind: Kind::Embedding,
        executor: ex::STATIC_NAME,
        architecture: [Parameter { key: ex::PARAM_SCALE, value: ParamValue::Float(0.5) }]
            .into_iter()
            .chain(settings.parameters())
            .collect(),
        dimensions: 4,
        matryoshka_dimensions: vec![],
        tokenizer: TokenizerKind::WordPiece,
        tokenizer_version: 1,
        max_tokens: 512,
        pooling: Pooling::Mean,
        normalize: true,
        query_prefix: "",
        document_prefix: "",
        license: "MIT",
        origin: "test origin at revision 0",
    };
    let n = usize::try_from(rows).unwrap();
    let embeddings: Vec<u8> = (0..n * 4).map(|i| (i % 251) as u8).collect();
    let weights = vec![1u8; n];
    let pieces: [(&[u8], u32); 1] = [(b"[UNK]", 0)];
    let vocab = teseladb_embed::tokenizer::vocab::build(&pieces).unwrap();
    let tensors = [
        TensorData {
            name: ex::TENSOR_EMBEDDINGS,
            dtype: DType::I8,
            shape: &[rows, 4],
            bytes: &embeddings,
        },
        TensorData {
            name: ex::TENSOR_TOKEN_WEIGHTS,
            dtype: DType::U8,
            shape: &[rows],
            bytes: &weights,
        },
        TensorData {
            name: ex::TENSOR_VOCABULARY,
            dtype: DType::U8,
            shape: &[vocab.len() as u64],
            bytes: &vocab,
        },
        TensorData { name: ex::TENSOR_ADDED_TOKENS, dtype: DType::U8, shape: &[0], bytes: &[] },
    ];
    write_model(&d, &[], &tensors).unwrap()
}

/// 026 T085 (FR-014, FR-101): `teseladb admin model list|load|drop` by the routes `/admin/models…` of `admin-cli.md`.
/// A load goes by portions under the port's 1 MiB body cap and goes on from the `nextOffset` of a load an earlier
/// run left half done; `--from` says what it waits for and sends nothing.
#[test]
fn the_model_subcommands_load_list_and_drop_by_portions() {
    use std::net::SocketAddr;
    use teseladb_bson::Value;
    use teseladb_server::admin_http::{Method, request_with};
    use teseladb_server::admin_models::{LOAD, MODELS, PORTION};
    use teseladb_server::node::{Node, NodeConfig};
    let cfg = NodeConfig {
        cores: Some(1),
        admin_listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        ..NodeConfig::default()
    };
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(std::time::Duration::from_secs(30)));
    let at = node.admin_addr().unwrap().to_string();
    let file = model_file("acme/cli", 300_000);
    assert!(file.len() > 2 * PORTION, "three portions");
    let path = std::env::temp_dir().join(format!("teseladb-cli-model-{}", std::process::id()));
    std::fs::write(&path, &file).unwrap();
    // An earlier run sent the first portion and stopped.
    let sha: [u8; 32] = file[file.len() - 32..].try_into().unwrap();
    let first = teseladb_bson::Document::new()
        .with("name", "acme/cli")
        .with("offset", Value::Int64(0))
        .with("totalBytes", Value::Int64(file.len() as i64))
        .with("sha256", Value::Binary { subtype: 0, bytes: sha.to_vec() })
        .with("memoryBytes", Value::Int64(file.len() as i64))
        .with("data", Value::Binary { subtype: 0, bytes: file[..PORTION].to_vec() });
    let body = teseladb_rest::media::encode(&first, teseladb_rest::media::Format::Relaxed).unwrap();
    let (status, _) =
        request_with(&at, None, Method::Post, &format!("{MODELS}/{LOAD}"), &body).unwrap();
    assert_eq!(status, 200);
    let list = admin_ok(&at, &["model", "list"]);
    assert!(list.contains(&format!("load\tacme/cli\t{PORTION}/{}", file.len())), "{list}");
    let out = admin_ok(&at, &["model", "load", path.to_str().unwrap()]);
    assert_eq!(out, "model acme/cli REGISTERING\n");
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let list = admin_ok(&at, &["model", "list"]);
        if list.contains("acme/cli\t1\tREADY\tcustom") {
            assert!(list.contains(&format!("memoryBytes={}", file.len())), "{list}");
            assert!(!list.contains("load\t"), "{list}");
            break;
        }
        assert!(std::time::Instant::now() < end, "never READY: {list}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let json = admin_ok(&at, &["model", "list", "--format", "json"]);
    assert!(json.contains("\"missingOn\""), "{json}");
    assert_eq!(admin_ok(&at, &["model", "drop", "acme/cli"]), "model acme/cli dropped\n");
    let (code, _, err) = admin(&at, &["model", "drop", "acme/none"]);
    assert_eq!(code, 1);
    assert!(err.contains("acme/none"), "{err}");
    // A name of the list's prefix the binary does not convert (every row converts since 026 T304 and T305): refused
    // before anything is read or sent.
    let unlisted = format!("{}none-1", teseladb_names::MODEL_PREFIX);
    assert!(
        teseladb_server::admin_model_import::CLOSED_LIST.iter().all(|r| r.name != unlisted),
        "{unlisted} is a row"
    );
    let (code, _, err) = admin(&at, &["model", "load", &unlisted, "--from", "/originals"]);
    assert_eq!(code, 1);
    assert!(err.contains("closed list"), "{err}");
    // A model of the list without its originals in the folder: the missing file is named and nothing is sent.
    let (code, _, err) =
        admin(&at, &["model", "load", teseladb_names::MODEL_STATIC_EN_1, "--from", "/originals"]);
    assert_eq!(code, 1);
    assert!(err.contains("/originals/") && err.contains("No such file"), "{err}");
    assert!(!admin_ok(&at, &["model", "list"]).contains("load\t"));
    let (code, _, err) = admin(&at, &["model", "load"]);
    assert_eq!(code, 2, "{err}");
    let _ = std::fs::remove_file(&path);
    node.stop();
}

/// A `tokenizer.json` of WordPiece with the BERT normalization and seven pieces, without post-processor.
const ORIGINAL_TOKENIZER: &str = r###"{"version": "1.0", "truncation": null, "padding": null,
    "added_tokens": [
        {"id": 0, "content": "[PAD]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
        {"id": 1, "content": "[UNK]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
        {"id": 2, "content": "[CLS]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
        {"id": 3, "content": "[SEP]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true}],
    "normalizer": {"type": "BertNormalizer", "clean_text": true, "handle_chinese_chars": true, "strip_accents": null, "lowercase": true},
    "pre_tokenizer": {"type": "BertPreTokenizer"}, "post_processor": null, "decoder": null,
    "model": {"type": "WordPiece", "unk_token": "[UNK]", "continuing_subword_prefix": "##",
        "max_input_chars_per_word": 100,
        "vocab": {"[PAD]": 0, "[UNK]": 1, "[CLS]": 2, "[SEP]": 3, "hola": 4, "mundo": 5, "##s": 6}}}"###;

/// The pieces of [`ORIGINAL_TOKENIZER`], the rows of the tables of the originals.
const ORIGINAL_ROWS: usize = 7;

/// A safetensors file with the float32 table `embeddings` of [`ORIGINAL_ROWS`] × 2.
fn original_table() -> Vec<u8> {
    let data: Vec<u8> =
        (0..ORIGINAL_ROWS * 2).flat_map(|i| ((i % 5) as f32 / 4.0 - 0.5).to_le_bytes()).collect();
    let header = format!(
        r#"{{"embeddings":{{"dtype":"F32","shape":[{ORIGINAL_ROWS},2],"data_offsets":[0,{}]}}}}"#,
        data.len()
    );
    let mut out = (header.len() as u64).to_le_bytes().to_vec();
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(&data);
    out
}

/// A query weight table of `terms` weights, the tensor `weight` of float32 in safetensors.
fn query_table(terms: usize) -> Vec<u8> {
    let data: Vec<u8> = (0..terms).flat_map(|i| (i as f32 / 4.0 + 0.5).to_le_bytes()).collect();
    let header = format!(
        r#"{{"weight":{{"dtype":"F32","shape":[{terms}],"data_offsets":[0,{}]}}}}"#,
        data.len()
    );
    let mut out = (header.len() as u64).to_le_bytes().to_vec();
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(&data);
    out
}

/// A new empty folder of the test `name`.
fn fresh_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("teseladb-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 026 T085 (FR-014): `model load <name> --from <dir>` converts the originals of a model of the closed list in the
/// folder, off the node, and the SHA-256 of the result has to be the one of the row of the list; a link is not
/// followed and nothing is downloaded.
#[test]
fn a_load_from_the_originals_converts_them_and_checks_their_sha256() {
    use teseladb_embed::import::{Quantize, ScoreActivation, StaticSources, import_static};
    use teseladb_embed::listed::{ListedModel, ListedSource};
    use teseladb_embed::weights::descriptor::{Kind, Pooling};
    use teseladb_embed::weights::model_file::ModelFile;
    use teseladb_server::admin_model_import::{MODEL_SAFETENSORS, TOKENIZER_JSON, convert_listed};
    let dir = fresh_dir("originals");
    std::fs::write(dir.join(MODEL_SAFETENSORS), original_table()).unwrap();
    std::fs::write(dir.join(TOKENIZER_JSON), ORIGINAL_TOKENIZER).unwrap();
    let row = ListedModel {
        name: teseladb_names::MODEL_STATIC_EN_1,
        version: 1,
        license: "Apache-2.0",
        source: ListedSource::Static {
            table: MODEL_SAFETENSORS,
            tokenizer: TOKENIZER_JSON,
            config: None,
        },
        kind: Kind::Embedding,
        pooling: Pooling::Mean,
        normalize: true,
        max_tokens: 256,
        query_prefix: "query: ",
        document_prefix: "",
        matryoshka_dimensions: &[],
        dimensions: None,
        output: None,
        score_activation: ScoreActivation::Identity,
        quantize: Quantize::None,
        original_sha256: teseladb_hash::sha256(&original_table()),
        sha256: [0; 32],
    };
    let sources = StaticSources {
        weights: &original_table(),
        config: None,
        tokenizer: ORIGINAL_TOKENIZER.as_bytes(),
    };
    let expected = import_static(&sources, &row.options()).unwrap();
    let pinned = ListedModel { sha256: expected.sha256, ..row };
    let got = convert_listed(row.name, &dir, &[pinned]).unwrap();
    assert_eq!(got.file, expected.file);
    let parsed = ModelFile::parse(&got.file).unwrap();
    let d = parsed.descriptor();
    assert_eq!((d.name, d.license, d.max_tokens, d.normalize), (row.name, "Apache-2.0", 256, true));
    assert_eq!(d.query_prefix, "query: ");
    // Other originals than the pinned ones: refused with both SHA-256.
    let err = convert_listed(row.name, &dir, &[row]).unwrap_err();
    assert!(err.contains("SHA-256") && err.contains(&"00".repeat(32)), "{err}");
    // A name of no row.
    let err = convert_listed(teseladb_names::MODEL_ENCODER_EN_1, &dir, &[pinned]).unwrap_err();
    assert!(err.contains("closed list"), "{err}");
    // A link in place of the table is not followed, and a missing tokenizer is named.
    let linked = fresh_dir("originals-link");
    std::os::unix::fs::symlink(dir.join(MODEL_SAFETENSORS), linked.join(MODEL_SAFETENSORS))
        .unwrap();
    std::fs::write(linked.join(TOKENIZER_JSON), ORIGINAL_TOKENIZER).unwrap();
    let err = convert_listed(row.name, &linked, &[pinned]).unwrap_err();
    assert!(err.contains(MODEL_SAFETENSORS) && err.contains("not a regular file"), "{err}");
    let bare = fresh_dir("originals-bare");
    std::fs::copy(dir.join(MODEL_SAFETENSORS), bare.join(MODEL_SAFETENSORS)).unwrap();
    let err = convert_listed(row.name, &bare, &[pinned]).unwrap_err();
    assert!(err.contains(TOKENIZER_JSON), "{err}");
    let _ = std::fs::remove_dir_all(&bare);
    let _ = std::fs::remove_dir_all(&linked);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 026 T305 (FR-014, FR-080): `model load <name> --from <dir>` of a level-2 model of the list reads its graph from
/// the folder by the row's path, refuses a graph whose SHA-256 is not the pinned one before importing it, and imports
/// the pinned one with the row's options; the binary's list carries the level-2 rows.
#[test]
fn a_load_of_a_level_two_model_reads_its_pinned_graph_from_the_folder() {
    use teseladb_embed::import::{Quantize, ScoreActivation};
    use teseladb_embed::listed::{ListedModel, ListedSource};
    use teseladb_embed::weights::descriptor::{Kind, Pooling};
    use teseladb_server::admin_model_import::{CLOSED_LIST, TOKENIZER_JSON, convert_listed};
    let names: Vec<&str> = CLOSED_LIST
        .iter()
        .filter(|r| matches!(r.source, ListedSource::Onnx { .. }))
        .map(|r| r.name)
        .collect();
    assert!(names.contains(&teseladb_names::MODEL_CROSS_ENCODER_EN_1), "{names:?}");
    let dir = fresh_dir("graph-originals");
    std::fs::create_dir_all(dir.join("onnx")).unwrap();
    let graph = b"not a graph".to_vec();
    std::fs::write(dir.join("onnx/model.onnx"), &graph).unwrap();
    std::fs::write(dir.join(TOKENIZER_JSON), ORIGINAL_TOKENIZER).unwrap();
    let row = ListedModel {
        name: teseladb_names::MODEL_CROSS_ENCODER_EN_1,
        version: 1,
        license: "Apache-2.0",
        source: ListedSource::Onnx { graph: "onnx/model.onnx", tokenizer: TOKENIZER_JSON },
        kind: Kind::CrossEncoder,
        pooling: Pooling::None,
        normalize: false,
        max_tokens: 512,
        query_prefix: "",
        document_prefix: "",
        matryoshka_dimensions: &[],
        dimensions: None,
        output: None,
        score_activation: ScoreActivation::Identity,
        quantize: Quantize::Dynamic,
        original_sha256: [3; 32],
        sha256: [0; 32],
    };
    let err = convert_listed(row.name, &dir, &[row]).unwrap_err();
    assert!(err.contains("onnx/model.onnx") && err.contains("pinned original"), "{err}");
    // The pinned digest passes the check and reaches the importer, which refuses these bytes.
    let pinned = ListedModel { original_sha256: teseladb_hash::sha256(&graph), ..row };
    let err = convert_listed(row.name, &dir, &[pinned]).unwrap_err();
    assert!(err.contains("refused") && !err.contains("pinned original"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 026 T181 (FR-063, FR-101): `teseladb admin embedding provider set|show|clear` by the routes
/// `/admin/embedding/providers…` of `admin-cli.md`, on the default tenant and with `--tenant`, which reaches the node
/// as `$tenant`. The keys come from files (or the standard input) and never from the command line, and no answer shows
/// them.
#[test]
fn the_provider_subcommands_set_show_and_clear_without_keys_on_the_line() {
    use std::net::SocketAddr;
    use teseladb_crypto::at_rest::CipherMode;
    use teseladb_server::client_listener::ClientConfig;
    use teseladb_server::embed_providers::ProviderRings;
    use teseladb_server::node::{Node, NodeConfig};
    let rings = ProviderRings {
        own: Some(teseladb_server::at_rest::ring(&[1; 32], CipherMode::Gcm)),
        shared: Some(teseladb_server::archive_keys::shared_ring(&[9; 32], CipherMode::Gcm)),
        keys: teseladb_server::archive_keys::KeyCell::default(),
    };
    let cfg = NodeConfig {
        cores: Some(1),
        admin_listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        client: Some(ClientConfig {
            addrs: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
            provider_keys: Some(rings),
            ..ClientConfig::new(Vec::new())
        }),
        ..NodeConfig::default()
    };
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(std::time::Duration::from_secs(30)));
    let at = node.admin_addr().unwrap().to_string();
    assert!(admin_ok(&at, &["tenant", "create", "acme"]).starts_with("tenant acme: "));
    // Keys made in the test, in files of their own.
    let dir = std::env::temp_dir().join(format!("teseladb-cli-provider-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key = |salt: u8| -> String {
        (0..40u8).map(|i| char::from(b'a' + (i.wrapping_mul(7).wrapping_add(salt) % 26))).collect()
    };
    let (indexing, query) = (key(1), key(2));
    let (fi, fq) = (dir.join("indexing"), dir.join("query"));
    std::fs::write(&fi, format!("{indexing}\n")).unwrap();
    std::fs::write(&fq, format!("{query}\n")).unwrap();
    let api = teseladb_names::PROVIDER_API_WITH_RERANK;
    let set = [
        "embedding",
        "provider",
        "set",
        "--tenant",
        "acme",
        "--name",
        "remote",
        "--api",
        api,
        "--endpoint",
        "https://embeddings.example.net",
        "--model",
        "embed-a:1024:256,512",
        "--model",
        "embed-b:512",
        "--rerank-model",
        "rerank-a",
        "--indexing-key-file",
        fi.to_str().unwrap(),
        "--query-key-file",
        fq.to_str().unwrap(),
    ];
    assert_eq!(admin_ok(&at, &set), "embedding provider remote set\n");
    let shown = admin_ok(&at, &["embedding", "provider", "show", "--tenant", "acme"]);
    assert!(shown.starts_with("remote\t") && shown.contains("models=embed-a,embed-b"), "{shown}");
    assert!(shown.contains("indexingKeySet=true") && shown.contains("queryKeySet=true"), "{shown}");
    let json = admin_ok(
        &at,
        &[
            "embedding",
            "provider",
            "show",
            "--tenant",
            "acme",
            "--name",
            "remote",
            "--format",
            "json",
        ],
    );
    for text in [&shown, &json] {
        assert!(!text.contains(&indexing) && !text.contains(&query), "a key shown: {text}");
    }
    assert!(json.contains("\"rerankModels\""), "{json}");
    // The default tenant has none of the tenant's.
    assert_eq!(admin_ok(&at, &["embedding", "provider", "show"]), "");
    // A key on the command line is no option.
    let (code, _, err) =
        admin(&at, &["embedding", "provider", "set", "--name", "r", "--indexing-key", "x"]);
    assert_eq!(code, 2, "{err}");
    let (code, _, err) = admin(&at, &["embedding", "provider", "set", "--api", api]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("--name"), "{err}");
    // A refusal of the node says why, without the keys.
    let bad = [
        "embedding",
        "provider",
        "set",
        "--name",
        "plain",
        "--api",
        api,
        "--endpoint",
        "http://embeddings.example.net",
        "--indexing-key-file",
        fi.to_str().unwrap(),
    ];
    let (code, _, err) = admin(&at, &bad);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("https") && !err.contains(&indexing), "{err}");
    let clear = ["embedding", "provider", "clear", "--tenant", "acme", "--name", "remote"];
    assert_eq!(admin_ok(&at, &clear), "embedding provider remote cleared\n");
    assert_eq!(admin_ok(&at, &["embedding", "provider", "show", "--tenant", "acme"]), "");
    let (code, _, err) = admin(&at, &clear);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("no embedding provider remote"), "{err}");
    let (code, _, err) = admin(&at, &["embedding", "provider", "show", "--tenant", "nobody"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("nobody"), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();
    node.stop();
}

/// A model of level 2 in the graph format: the rows of its table, `[ORIGINAL_ROWS, 4]`, masked by the attention mask
/// and multiplied by a square weight; the table goes in a file of external data at `location` when one is given.
fn onnx_model(location: Option<&str>) -> (Vec<u8>, Vec<u8>) {
    use onnx::{D, FLOAT, INT64, attr_int, external_tensor, floats, ints, node, value};
    let rows = ORIGINAL_ROWS as i64;
    let table: Vec<f32> = (0..rows * 4).map(|i| ((i % 17) as f32 - 8.0) / 16.0).collect();
    let raw: Vec<u8> = table.iter().flat_map(|v| v.to_le_bytes()).collect();
    let square: Vec<f32> = (0..16).map(|i| (i % 5) as f32 / 4.0 - 0.5).collect();
    let table = match location {
        Some(at) => {
            let length = raw.len().to_string();
            external_tensor("table", FLOAT, &[rows, 4], &[("location", at), ("length", &length)])
        }
        None => floats("table", &[rows, 4], &table),
    };
    let tokens = |name: &str| value(name, INT64, &[D::P("batch"), D::P("tokens")]);
    let graph = onnx::Graph {
        nodes: vec![
            node("Gather", "", "gather", &["table", "input_ids"], &["rows"], &[]),
            node("Cast", "", "cast", &["attention_mask"], &["maskf"], &[attr_int("to", FLOAT)]),
            node("Unsqueeze", "", "unsqueeze", &["maskf", "axes"], &["mask3"], &[]),
            node("Mul", "", "mul", &["rows", "mask3"], &["masked"], &[]),
            node("MatMul", "", "mm", &["masked", "square"], &["last_hidden_state"], &[]),
        ],
        initializers: vec![table, ints("axes", &[1], &[-1]), floats("square", &[4, 4], &square)],
        inputs: vec![tokens("input_ids"), tokens("attention_mask")],
        outputs: vec![value("last_hidden_state", FLOAT, &[D::P("batch"), D::P("tokens"), D::V(4)])],
    };
    (onnx::model(&[("", 17)], &graph, &[]), raw)
}

/// 026 T302 (FR-089, FR-090, FR-101): `model import` imports off the node, from the graph format or from safetensors,
/// with each option of `contracts/onnx-import.md`; the files of external data are read only from the model's folder
/// and no link is followed; a name of the closed list's prefix is refused; `model load --from-onnx` imports and sends.
#[test]
fn the_model_import_writes_the_model_file_off_the_node() {
    use std::net::SocketAddr;
    use teseladb_embed::executor::{
        GRAPH_NAME, PARAM_MEMORY_BYTES, PARAM_SPARSE_ACTIVATION, TENSOR_QUERY_WEIGHTS,
    };
    use teseladb_embed::weights::descriptor::{Kind, Level, ParamValue, Pooling};
    use teseladb_embed::weights::model_file::ModelFile;
    use teseladb_server::admin_model_import::{MODEL_SAFETENSORS, TOKENIZER_JSON};
    use teseladb_server::node::{Node, NodeConfig};
    let cfg = NodeConfig {
        cores: Some(1),
        admin_listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        ..NodeConfig::default()
    };
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(std::time::Duration::from_secs(30)));
    let at = node.admin_addr().unwrap().to_string();
    let dir = fresh_dir("import");
    let (model, table) = onnx_model(Some("weights.bin"));
    std::fs::write(dir.join("model.onnx"), &model).unwrap();
    std::fs::write(dir.join("weights.bin"), &table).unwrap();
    std::fs::write(dir.join(TOKENIZER_JSON), ORIGINAL_TOKENIZER).unwrap();
    let onnx = dir.join("model.onnx");
    let onnx = onnx.to_str().unwrap();
    let out = dir.join("acme-enc.tmodel");
    let out = out.to_str().unwrap();
    let options = [
        "--name",
        "acme/enc",
        "--license",
        "LicenseRef-Acme",
        "--pooling",
        "mean",
        "--normalize",
        "--query-prefix",
        "q: ",
        "--document-prefix",
        "d: ",
        "--max-tokens",
        "128",
        "--matryoshka-dimensions",
        "2",
        "--input-ids",
        "input_ids",
        "--attention-mask",
        "attention_mask",
        "--output",
        "last_hidden_state",
        "--quantize",
        "none",
    ];
    let import: Vec<&str> =
        ["model", "import", "--from-onnx", onnx, "--out", out].into_iter().chain(options).collect();
    let said = admin_ok(&at, &import);
    let file = std::fs::read(out).unwrap();
    let parsed = ModelFile::parse(&file).unwrap();
    let d = parsed.descriptor();
    assert_eq!(
        (d.name, d.license, d.executor, d.level),
        ("acme/enc", "LicenseRef-Acme", GRAPH_NAME, Level::Encoder)
    );
    assert_eq!(
        (d.kind, d.pooling, d.normalize, d.max_tokens),
        (Kind::Embedding, Pooling::Mean, true, 128)
    );
    assert_eq!((d.query_prefix, d.document_prefix, d.dimensions), ("q: ", "d: ", 4));
    assert_eq!(d.matryoshka_dimensions, [2]);
    let memory = d.parameter(PARAM_MEMORY_BYTES).and_then(ParamValue::as_uint).unwrap();
    let hex: String = parsed.digest().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(said, format!("sha256\t{hex}\nmemoryBytes\t{memory}\n"));
    // The same originals and options give the same file.
    std::fs::remove_file(out).unwrap();
    admin_ok(&at, &import);
    assert_eq!(std::fs::read(out).unwrap(), file);
    let json = admin_ok(&at, &[&import[..], &["--format", "json"]].concat());
    assert!(json.contains(&hex) && json.contains("memoryBytes"), "{json}");
    // A name of the closed list's prefix, a value an option does not take and a missing licence: usage errors.
    let with = |name: &str, value: &str| -> Vec<String> {
        let mut args: Vec<String> = import.iter().map(|s| (*s).to_owned()).collect();
        let at = args.iter().position(|a| a == name).unwrap();
        args[at + 1] = value.to_owned();
        args
    };
    for (option, value, words) in [
        ("--name", "teseladb/mine", "teseladb/"),
        ("--name", "mine", "<organization>/<name>"),
        ("--quantize", "static", "dynamic"),
        ("--pooling", "max", "mean"),
        ("--max-tokens", "many", "many"),
    ] {
        let args = with(option, value);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let (code, _, err) = admin(&at, &args);
        assert_eq!(code, 2, "{option} {value}: {err}");
        assert!(err.contains(words), "{option} {value}: {err}");
    }
    // The file of external data is a link: not followed, refused with its name.
    let linked = fresh_dir("import-link");
    std::fs::write(linked.join("model.onnx"), &model).unwrap();
    std::fs::write(linked.join(TOKENIZER_JSON), ORIGINAL_TOKENIZER).unwrap();
    std::os::unix::fs::symlink(dir.join("weights.bin"), linked.join("weights.bin")).unwrap();
    let linked_onnx = linked.join("model.onnx");
    let args: Vec<&str> =
        ["model", "import", "--from-onnx", linked_onnx.to_str().unwrap(), "--out", out]
            .into_iter()
            .chain(options)
            .collect();
    let (code, _, err) = admin(&at, &args);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("weights.bin") && err.contains("not a regular file"), "{err}");
    // A location outside the folder is refused by its name before any file is opened.
    let (outside, _) = onnx_model(Some("../weights.bin"));
    std::fs::write(linked.join("model.onnx"), &outside).unwrap();
    let (code, _, err) = admin(&at, &args);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("../weights.bin"), "{err}");
    // The model file itself as a link.
    std::fs::remove_file(linked.join("model.onnx")).unwrap();
    std::os::unix::fs::symlink(dir.join("model.onnx"), linked.join("model.onnx")).unwrap();
    let (code, _, err) = admin(&at, &args);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("not a regular file"), "{err}");
    let _ = std::fs::remove_dir_all(&linked);
    // A static model from safetensors.
    let statics = fresh_dir("import-static");
    std::fs::write(statics.join(MODEL_SAFETENSORS), original_table()).unwrap();
    std::fs::write(statics.join(TOKENIZER_JSON), ORIGINAL_TOKENIZER).unwrap();
    let static_out = statics.join("static.tmodel");
    let args = [
        "model",
        "import",
        "--from-safetensors",
        statics.to_str().unwrap(),
        "--name",
        "acme/static",
        "--license",
        "MIT",
        "--out",
        static_out.to_str().unwrap(),
    ];
    admin_ok(&at, &args);
    let file = std::fs::read(&static_out).unwrap();
    let parsed = ModelFile::parse(&file).unwrap();
    assert_eq!(
        (parsed.descriptor().name, parsed.descriptor().level),
        ("acme/static", Level::Static)
    );
    // A sparse model with its query weight table and its activation; the table on a static model is a usage error.
    let table = fresh_dir("import-sparse").join("query.safetensors");
    std::fs::write(&table, query_table(4)).unwrap();
    let table = table.to_str().unwrap();
    let sparse_out = statics.join("sparse.tmodel");
    let sparse_args = [
        "model",
        "import",
        "--from-onnx",
        onnx,
        "--name",
        "acme/sparse",
        "--license",
        "MIT",
        "--kind",
        "sparse",
        "--output",
        "last_hidden_state",
        "--query-weights",
        table,
        "--sparse-activation",
        "log1p_relu",
        "--out",
        sparse_out.to_str().unwrap(),
    ];
    admin_ok(&at, &sparse_args);
    let file = std::fs::read(&sparse_out).unwrap();
    let parsed = ModelFile::parse(&file).unwrap();
    assert_eq!(parsed.descriptor().kind, Kind::Sparse);
    assert_eq!(
        parsed.descriptor().parameter(PARAM_SPARSE_ACTIVATION).and_then(ParamValue::as_text),
        Some("log1p_relu")
    );
    assert_eq!(parsed.tensor(TENSOR_QUERY_WEIGHTS).unwrap().shape().dims(), [4]);
    let with_table: Vec<&str> = args.into_iter().chain(["--query-weights", table]).collect();
    let (code, _, err) = admin(&at, &with_table);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("--query-weights"), "{err}");
    let _ = std::fs::remove_dir_all(&statics);
    // `load --from-onnx` imports and sends in one step: the model enters the catalog as one of the user's (the licence
    // of the user's own is the case of `embed_models.rs`).
    let mut options = options;
    options[3] = "MIT";
    let load: Vec<&str> =
        ["model", "load", "--from-onnx", onnx].into_iter().chain(options).collect();
    assert_eq!(admin_ok(&at, &load), "model acme/enc REGISTERING\n");
    let list = admin_ok(&at, &["model", "list"]);
    let line =
        list.lines().find(|l| l.starts_with("acme/enc\t")).unwrap_or_else(|| panic!("{list}"));
    assert!(
        line.contains("\tcustom\t") && line.contains(&format!("memoryBytes={memory}")),
        "{line}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    node.stop();
}
