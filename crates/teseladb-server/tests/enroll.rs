//! Node enrollment (013 T016, FR-005, FR-006, contract `pki-and-enrollment.md`): a member issues a
//! token; a new node started with `--join <addr> --enroll-token <token>` gets its certificate, the
//! CA and the master key over TLS anchored at the CA's fingerprint, and joins over mTLS. A used
//! or expired token, and a token with another fingerprint, end the start with a message naming
//! the step and leave the data directory without a PKI; the token of a failed step 1 stays
//! unspent.

#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use teseladb_server::enroll::Token;
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::pki::{self, MASTER_KEY, PkiParams};
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeProc, STOP_WAIT};
#[cfg(target_os = "linux")]
use teseladb_server::run;
#[cfg(target_os = "linux")]
use teseladb_sys::process::{Stop, send_stop};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "a_node_enrolls_with_a_token_once_and_joins_over_mtls",
                a_node_enrolls_with_a_token_once_and_joins_over_mtls,
            ),
            (
                "a_node_enrolls_through_the_next_seed_when_the_first_does_not_answer",
                a_node_enrolls_through_the_next_seed_when_the_first_does_not_answer,
            ),
            (
                "a_drained_node_refuses_an_enrollment_and_leaves_the_token_unused",
                a_drained_node_refuses_an_enrollment_and_leaves_the_token_unused,
            ),
            (
                "the_admin_command_issues_a_token_that_enrolls_a_node",
                the_admin_command_issues_a_token_that_enrolls_a_node,
            ),
            ("a_node_logs_each_step_of_its_start", a_node_logs_each_step_of_its_start),
        ],
        &[("member", |a| member_config(std::path::Path::new(a.param("pki").expect("pki="))))],
    );
}

#[cfg(target_os = "linux")]
const WAIT: Duration = Duration::from_secs(60);

#[cfg(target_os = "linux")]
struct Dir(PathBuf);

#[cfg(target_os = "linux")]
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(target_os = "linux")]
fn dir(name: &str) -> Dir {
    let d = std::env::temp_dir().join(format!("teseladb-enroll-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Dir(d)
}

#[cfg(target_os = "linux")]
fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

/// The first member, a node process ([`member_config`]), ready.
#[cfg(target_os = "linux")]
fn member(data: &Path) -> NodeProc {
    let node = teseladb_server::procs::start_self(
        "member",
        &[],
        None,
        &[&format!("pki={}", data.display())],
    );
    assert!(node.wait_ready(WAIT));
    node
}

/// The first member: a node with a fresh PKI in `data`, TLS between nodes and enrollments.
#[cfg(target_os = "linux")]
fn member_config(data: &Path) -> NodeConfig {
    let params = PkiParams { now: now(), node_names: Vec::new() };
    let mut random = |b: &mut [u8]| teseladb_sys::fill_random(b);
    let pki = pki::load_or_create(data, &params, &mut random).unwrap();
    NodeConfig {
        cores: Some(1),
        peer_tls: Some(pki::peer_tls(&pki, false)),
        enroller: Some(teseladb_server::enroll::Enroller::new(&pki)),
        admin_listen: Some("127.0.0.1:0".parse().unwrap()),
        ..NodeConfig::default()
    }
}

#[cfg(target_os = "linux")]
fn args(data: &Path, log: &Path, join: &str, token: &str) -> Vec<String> {
    [
        "start",
        "--admin-listen",
        "127.0.0.1:0",
        // Several nodes on one machine: none opens the HTTP port of 019 nor the SQL ports of 025.
        "--http-port",
        "0",
        "--sql-port",
        "0",
        "--bi-port",
        "0",
        "--flight-port",
        "0",
        "--cores",
        "1",
        "--port",
        "0",
        "--peer-listen",
        "127.0.0.1:0",
        "--dbpath",
        data.to_str().unwrap(),
        "--logpath",
        log.to_str().unwrap(),
        "--join",
        join,
        "--enroll-token",
        token,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// A start that is expected to fail: its exit code and standard error.
#[cfg(target_os = "linux")]
fn fails(data: &Path, log: &Path, join: &str, token: &str) -> (i32, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&args(data, log, join, token), &mut out, &mut err, &|| true);
    let text = String::from_utf8(err).unwrap() + &std::fs::read_to_string(log).unwrap_or_default();
    (code, text)
}

/// A node started by `teseladb start` in a process of its own, stopped with `SIGTERM` when
/// dropped; it has to end with 0.
#[cfg(target_os = "linux")]
struct Started(std::process::Child);

#[cfg(target_os = "linux")]
impl Drop for Started {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = self.0.kill();
            let _ = self.0.wait();
            return;
        }
        send_stop(self.0.id(), Stop::Terminate).unwrap();
        let until = Instant::now() + STOP_WAIT;
        while self.0.try_wait().unwrap().is_none() {
            if Instant::now() >= until {
                let _ = self.0.kill();
                panic!("the node did not stop in {STOP_WAIT:?}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(self.0.wait().unwrap().code(), Some(0));
    }
}

/// Starts a node that enrolls and waits for its clients' port; it runs until dropped.
#[cfg(target_os = "linux")]
fn enrolls(data: &Path, log: &Path, join: &str, token: &str) -> Started {
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_teseladb"))
        .args(args(data, log, join, token))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let until = Instant::now() + WAIT;
    loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if text.contains("clients' port") {
            break;
        }
        if let Some(status) = child.try_wait().unwrap() {
            let mut err = String::new();
            let _ = std::io::Read::read_to_string(child.stderr.as_mut().unwrap(), &mut err);
            panic!("the node stopped: {status} {err} {text}");
        }
        assert!(Instant::now() < until, "the node did not start: {text}");
        std::thread::sleep(Duration::from_millis(50));
    }
    Started(child)
}

#[cfg(target_os = "linux")]
fn a_node_enrolls_with_a_token_once_and_joins_over_mtls() {
    let d = dir("cluster");
    let first = member(&d.0.join("n1"));
    let join = first.peer_addr().to_string();
    let token = first.create_enroll_token(Duration::from_secs(3600)).unwrap();
    assert!(token.starts_with("tdbe1_"));
    // A complete enrollment: same master key and CA, the node joins the cluster.
    let n2 = d.0.join("n2");
    let second = enrolls(&n2, &d.0.join("n2.log"), &join, &token);
    assert_eq!(
        std::fs::read(n2.join(MASTER_KEY)).unwrap(),
        std::fs::read(d.0.join("n1").join(MASTER_KEY)).unwrap()
    );
    assert_eq!(
        std::fs::read(n2.join(pki::CA_CERT)).unwrap(),
        std::fs::read(d.0.join("n1").join(pki::CA_CERT)).unwrap()
    );
    // Its certificate names `localhost` and the loopback addresses too, as the first node's
    // does, so that a client on the same machine reaches every node by `localhost` (013 T033).
    let pem = std::fs::read_to_string(n2.join(pki::NODE_CERT)).unwrap();
    let cert = teseladb_x509::Certificate::from_pem_all(&pem).unwrap().remove(0);
    use teseladb_x509::ext::GeneralName;
    for name in [
        GeneralName::Dns("localhost".into()),
        GeneralName::Ip(vec![127, 0, 0, 1]),
        GeneralName::Ip(std::net::Ipv6Addr::LOCALHOST.octets().to_vec()),
    ] {
        assert!(cert.subject_alt_names.contains(&name), "{name:?} in {:?}", cert.subject_alt_names);
    }
    let until = Instant::now() + WAIT;
    while first.view(WAIT).is_none_or(|v| v.nodes.len() < 2) {
        assert!(Instant::now() < until, "node 2 never joined");
        std::thread::sleep(Duration::from_millis(100));
    }
    // The same token again: refused at step 3, and nothing is written.
    let n3 = d.0.join("n3");
    let (code, err) = fails(&n3, &d.0.join("n3.log"), &join, &token);
    assert_eq!(code, 1);
    assert!(err.contains("step 3") && err.contains("already used"), "{err}");
    assert!(pki::absent(&n3));
    // An expired token.
    let expired = first.create_enroll_token(Duration::ZERO).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let (code, err) = fails(&n3, &d.0.join("n3.log"), &join, &expired);
    assert_eq!(code, 1);
    assert!(err.contains("expired"), "{err}");
    // A token naming another CA: step 1 fails and the token stays unspent.
    let fresh = first.create_enroll_token(Duration::from_secs(3600)).unwrap();
    let mut forged = Token::parse(&fresh).unwrap();
    forged.fingerprint[0] ^= 1;
    let (code, err) = fails(&n3, &d.0.join("n3.log"), &join, &forged.to_text());
    assert_eq!(code, 1);
    assert!(err.contains("steps 1-2"), "{err}");
    assert!(pki::absent(&n3));
    let third = enrolls(&n3, &d.0.join("n3.log"), &join, &fresh);
    // Not a token at all.
    let (code, err) = fails(&d.0.join("n4"), &d.0.join("n4.log"), &join, "tdbe1_AAAA");
    assert_eq!(code, 1);
    assert!(err.contains("not valid"), "{err}");
    drop(third);
    drop(second);
    first.stop();
}

/// `--join` is a list of seeds: a node enrolls through the first that accepts it, so a seed that is gone (a node
/// drained and removed, a machine that left) does not stop it while another answers (013 FR-005, 021 FR-040).
#[cfg(target_os = "linux")]
fn a_node_enrolls_through_the_next_seed_when_the_first_does_not_answer() {
    let d = dir("seeds");
    let first = member(&d.0.join("n1"));
    let token = first.create_enroll_token(Duration::from_secs(3600)).unwrap();
    let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let seeds = format!("{gone},{}", first.peer_addr());
    let second = enrolls(&d.0.join("n2"), &d.0.join("n2.log"), &seeds, &token);
    let until = Instant::now() + WAIT;
    while first.view(WAIT).is_none_or(|v| v.nodes.len() < 2) {
        assert!(Instant::now() < until, "node 2 never joined");
        std::thread::sleep(Duration::from_millis(100));
    }
    // Every seed refusing: the error names each one.
    let other = first.create_enroll_token(Duration::from_secs(3600)).unwrap();
    let (code, err) =
        fails(&d.0.join("n3"), &d.0.join("n3.log"), &format!("{gone},{gone}"), &other);
    assert_eq!(code, 1);
    assert!(err.matches(&gone.to_string()).count() >= 2, "{err}");
    drop(second);
    first.stop();
}

/// A node that leaves the cluster refuses an enrollment before it uses the token: the token still
/// enrolls the node through the next seed (021 FR-040, a node in while another one leaves).
#[cfg(target_os = "linux")]
fn a_drained_node_refuses_an_enrollment_and_leaves_the_token_unused() {
    let d = dir("drained-seed");
    let first = member(&d.0.join("n1"));
    let token = first.create_enroll_token(Duration::from_secs(3600)).unwrap();
    let second =
        enrolls(&d.0.join("n2"), &d.0.join("n2.log"), &first.peer_addr().to_string(), &token);
    let until = Instant::now() + WAIT;
    while first.view(WAIT).is_none_or(|v| v.nodes.len() < 2) {
        assert!(Instant::now() < until, "node 2 never joined");
        std::thread::sleep(Duration::from_millis(100));
    }
    let log = std::fs::read_to_string(d.0.join("n2.log")).unwrap();
    let second_peer = log
        .lines()
        .find_map(|l| l.split("peer port open addr=").nth(1))
        .map(|a| a.split_whitespace().next().unwrap_or("").to_owned())
        .unwrap_or_default();
    assert!(!second_peer.is_empty(), "{log}");
    let two = first.view(WAIT).unwrap().nodes.into_iter().find(|n| *n != first.node_id()).unwrap();
    let admin = first.admin_addr().unwrap().to_string();
    let drain: Vec<String> = ["admin", "--node", &admin, "node", "drain", &two.0.to_string()]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&drain, &mut out, &mut err, &|| true);
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
    let other = first.create_enroll_token(Duration::from_secs(3600)).unwrap();
    let seeds = format!("{second_peer},{}", first.peer_addr());
    let third = enrolls(&d.0.join("n3"), &d.0.join("n3.log"), &seeds, &other);
    let text = std::fs::read_to_string(d.0.join("n3.log")).unwrap();
    assert!(text.contains("enrolled"), "{text}");
    drop(third);
    drop(second);
    first.stop();
}

/// `teseladb admin token create` (013 T017, FR-005): the token the administration port issues
/// enrolls a new node, which joins over mTLS.
#[cfg(target_os = "linux")]
fn the_admin_command_issues_a_token_that_enrolls_a_node() {
    let d = dir("cli-token");
    let params = PkiParams { now: now(), node_names: Vec::new() };
    let mut random = |b: &mut [u8]| teseladb_sys::fill_random(b);
    let pki = pki::load_or_create(&d.0.join("n1"), &params, &mut random).unwrap();
    // Its debug form leaves the keys out.
    assert_eq!(format!("{:?}", teseladb_server::enroll::Enroller::new(&pki)), "Enroller");
    // The node process loads the PKI just created.
    let first = member(&d.0.join("n1"));
    let admin = first.admin_addr().expect("an administration port").to_string();
    let args: Vec<String> = ["admin", "--node", &admin, "token", "create", "--ttl", "10m"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = teseladb_server::run(&args, &mut out, &mut err, &|| true);
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
    let token = String::from_utf8(out).unwrap().trim().to_owned();
    assert!(token.starts_with("tdbe1_"), "{token}");
    let join = first.peer_addr().to_string();
    let _second = enrolls(&d.0.join("n2"), &d.0.join("n2.log"), &join, &token);
    let until = Instant::now() + WAIT;
    while first.view(WAIT).is_none_or(|v| v.nodes.len() < 2) {
        assert!(Instant::now() < until, "node 2 never joined");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Every step of a start that enrolls and joins leaves its line in the log before the node is
/// ready, so that a start that hangs shows where; the token's secret never goes to the log.
#[cfg(target_os = "linux")]
fn a_node_logs_each_step_of_its_start() {
    let d = dir("steps");
    let first = member(&d.0.join("n1"));
    let join = first.peer_addr().to_string();
    let token = first.create_enroll_token(Duration::from_secs(3600)).unwrap();
    let log = d.0.join("n2.log");
    let second = enrolls(&d.0.join("n2"), &log, &join, &token);
    let text = std::fs::read_to_string(&log).unwrap();
    let steps = [
        "enrolling with the cluster",
        "enrolled",
        "peer port open",
        "joining the cluster",
        "joined the cluster",
        "starting the cores",
        "core started",
        "listening for clients",
        "waiting for the cluster to be ready",
        "node ready",
    ];
    let mut from = 0;
    for step in steps {
        let at =
            text[from..].find(step).unwrap_or_else(|| panic!("no {step:?} after {from}: {text}"));
        from += at + step.len();
    }
    // The token is `tdbe1_` and Base64url, whose alphabet has `_` too: neither the encoded token
    // nor its end, where the secret is, goes to the log (a piece after an `_` inside it can be a
    // couple of characters that any log line has).
    let encoded = token.strip_prefix(teseladb_server::enroll::TOKEN_PREFIX).expect("a token");
    let tail = &encoded[encoded.len() - 32..];
    assert!(!text.contains(encoded) && !text.contains(tail), "{text}");
    drop(second);
    first.stop();
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
