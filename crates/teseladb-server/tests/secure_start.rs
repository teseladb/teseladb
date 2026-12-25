//! The secure start (013 T015, SC-001, FR-004, FR-007): `teseladb start` without `--insecure` creates the PKI and the
//! credentials of the first role, serves the port of SQL with TLS only, asks every session for its password, lets the first
//! role in with SCRAM-SHA-256 and the password of the credentials file, and on a restart loads the same PKI and keeps one
//! role. Also the other ways to come in, the audit and the certificates of a node that runs in a process of its own.
#![cfg(target_os = "linux")]

mod started;

use started::*;

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use rel_client::{Client, state};
use teseladb_server::pki::{
    CA_CERT, CA_KEY, FIRST_ROLE, MASTER_KEY, NODE_CERT, NODE_KEY, ROOT_CREDENTIALS,
};
use teseladb_server::run;
use teseladb_sqlwire::messages::Backend;
use teseladb_tls::{CertifiedKey, Trust};
use teseladb_x509::{Certificate, oid};

/// The state of a session that is not let in.
const NOT_AUTHORIZED: &str = "28000";
/// That of one with another password.
const WRONG_PASSWORD: &str = "28P01";

#[test]
fn a_start_without_options_is_secure() {
    let d = dir("first");
    let data = d.0.join("data");
    let log = d.0.join("node.log");
    let node = start(&data, &log);
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.contains("PKI created in"), "{text}");
    assert!(!text.contains("insecure mode"), "{text}");
    let mode = std::fs::metadata(data.join(ROOT_CREDENTIALS)).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let (user, password) = credentials(&data);
    assert!(!text.contains(&password), "the log must not show the password");
    let ca = ca_of(&data);
    // The first role comes in, as soon as the cluster is made.
    let mut c = node.owner(&data);
    c.run("create table kept (a int)");
    assert_eq!(roles(&mut c), [[user.clone()]]);
    // In clear nobody does.
    let (_, answer) = Client::enter(node.sql, &user);
    assert_eq!(state(&answer).as_deref(), Some(NOT_AUTHORIZED), "{answer:?}");
    // With TLS a password is asked for.
    let (_, answer) = Client::enter_over(node.wire(&ca, None), &user);
    assert!(matches!(answer.last(), Some(Backend::AuthenticationSasl(_))), "{answer:?}");
    let wrong = node.sign_in(&ca, &user, "not the password").err();
    assert_eq!(wrong.as_deref(), Some(WRONG_PASSWORD));
    drop((c, node));
    // A restart loads the same PKI and creates no second role.
    let node = start(&data, &log);
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.contains("PKI loaded from"), "{text}");
    assert_eq!(credentials(&data), (user.clone(), password));
    let mut c = node.owner(&data);
    assert_eq!(roles(&mut c), [[user]]);
    assert_eq!(c.one("select count(*) from kept"), "0");
}

/// The roles that may log in.
fn roles(c: &mut Client) -> Vec<Vec<String>> {
    c.rows("select rolname from pg_authid where rolcanlogin order by 1")
}

#[test]
fn a_secure_start_stops_on_a_broken_pki_or_tls() {
    let d = dir("broken");
    let data = d.0.join("data");
    let base = |extra: &[&str]| {
        let mut a = vec![
            "start",
            "--cores",
            "1",
            "--peer-listen",
            "127.0.0.1:0",
            "--admin-listen",
            "127.0.0.1:0",
            // Several nodes on one machine: none opens the HTTP port of 019 nor the port of SQL.
            "--http-port",
            "0",
            "--sql-port",
            "0",
        ];
        a.extend(["--dbpath", data.to_str().unwrap()]);
        a.extend_from_slice(extra);
        a.iter().map(|s| s.to_string()).collect::<Vec<_>>()
    };
    // A missing piece of an existing PKI.
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("master.key"), "AAAA\n").unwrap();
    let args = base(&[]);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let (code, err) = run_once(&refs);
    assert_eq!(code, 1);
    assert!(err.contains("master.key"), "{err}");
    std::fs::remove_dir_all(&data).unwrap();
    // A CA file that does not exist.
    let args =
        base(&["--tlsCAFile", "/nonexistent/ca.pem", "--bind_ip", "127.0.0.1,localhost,node.test"]);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let (code, err) = run_once(&refs);
    assert_eq!(code, 1);
    assert!(err.contains("--tlsCAFile"), "{err}");
    // A credentials file that cannot be read.
    std::fs::remove_file(data.join(ROOT_CREDENTIALS)).unwrap();
    std::fs::create_dir(data.join(ROOT_CREDENTIALS)).unwrap();
    let args = base(&[]);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let (code, err) = run_once(&refs);
    assert_eq!(code, 1);
    assert!(err.contains("PKI"), "{err}");
}

fn disk_leaf(data: &Path) -> Vec<u8> {
    let pem = std::fs::read_to_string(data.join(NODE_CERT)).unwrap();
    Certificate::from_pem_all(&pem).unwrap()[0].der().to_vec()
}

/// A client certificate logs in the role of its common name by a rule that asks for one, and nobody else.
#[test]
fn a_client_certificate_logs_its_role_in() {
    let d = dir("certificates");
    let data = d.0.join("data");
    let log = d.0.join("node.log");
    // Client certificates of the cluster's CA, asked for with `--tlsCAFile`.
    drop(start(&data, &log));
    let ca_file = data.join(CA_CERT);
    let rules = rules(
        &d,
        &format!("hostssl all {FIRST_ROLE} all scram-sha-256\nhostssl all all all cert\n"),
    );
    let options = [
        "--tlsCAFile",
        ca_file.to_str().unwrap(),
        "--tlsAllowConnectionsWithoutCertificates",
        "--sql-hba-file",
        &rules,
    ];
    let node = start_with(&data, &log, &options);
    let ca = ca_of(&data);
    node.owner(&data).run("create role ana login");
    let shown = |name: &str| {
        let subject: [(&[u8], &str); 2] =
            [(oid::ORGANIZATION, "teseladb"), (oid::COMMON_NAME, name)];
        Some(client_identity(&data, &subject))
    };
    let enter = |identity: Option<CertifiedKey>| {
        Client::sign_in(node.wire(&ca, identity), "ana", "")
            .map(|mut c| c.one("select current_user"))
    };
    assert_eq!(enter(shown("ana")).as_deref(), Ok("ana"));
    // Without a certificate, or with that of another.
    assert_eq!(enter(None).unwrap_err(), NOT_AUTHORIZED);
    assert_eq!(enter(shown("nobody")).unwrap_err(), NOT_AUTHORIZED);
}

/// Writes the rules of who may come in, and gives the file.
fn rules(d: &Dir, text: &str) -> String {
    let file = d.0.join("hba.conf");
    std::fs::write(&file, text).unwrap();
    file.to_str().unwrap().to_owned()
}

/// The audit log (013 FR-016): a file created with permissions 0600 that records the startup, the logins, the statements
/// without their values, what is refused, who leaves and the shutdown.
#[test]
fn the_audit_log_records_logins_roles_and_refusals_without_secrets() {
    let d = dir("audit");
    let data = d.0.join("data");
    let log = d.0.join("node.log");
    let path = d.0.join("audit.json");
    let audit = [
        "--auditDestination",
        "file",
        "--auditFormat",
        "JSON",
        "--auditPath",
        path.to_str().unwrap(),
    ];
    let node = start_with(&data, &log, &audit);
    let ca = ca_of(&data);
    node.owner(&data).run("create role auditor login password 'auditor-pw-77'");
    let mut auditor = node.sign_in(&ca, "auditor", "auditor-pw-77").unwrap();
    let refused = auditor.attempt("select rolpassword from pg_authid").unwrap_err();
    assert!(refused.starts_with("42501"), "{refused}");
    let wrong = node.sign_in(&ca, "auditor", "another-pw-78").err();
    assert_eq!(wrong.as_deref(), Some(WRONG_PASSWORD));
    drop((auditor, node));
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let text = std::fs::read_to_string(&path).unwrap();
    let (user, password) = credentials(&data);
    for secret in [password.as_str(), "auditor-pw-77", "another-pw-78"] {
        assert!(!text.contains(secret), "a password is in the audit");
    }
    let atypes: Vec<&str> = text
        .lines()
        .map(|l| l.strip_prefix(r#"{ "atype" : ""#).and_then(|r| r.split('"').next()).unwrap())
        .collect();
    assert_eq!(atypes.first(), Some(&"startup"), "{text}");
    assert_eq!(atypes.last(), Some(&"shutdown"), "{text}");
    let lines = |kind: &str, with: &[&str]| {
        let kind = format!(r#"{{ "atype" : "{kind}""#);
        let has = |l: &&str| l.starts_with(&kind) && with.iter().all(|w| l.contains(w));
        text.lines().filter(has).count()
    };
    let named = |user: &str| format!(r#""user" : "{user}", "db" : "admin""#);
    let (owner, auditor) = (named(&user), named("auditor"));
    let good = r#""result" : 0 }"#;
    assert_eq!(lines("authenticate", &[&owner, "scram-sha-256", good]), 1, "{text}");
    assert_eq!(lines("authenticate", &[&auditor, "scram-sha-256"]), 2, "{text}");
    assert_eq!(lines("authenticate", &[&auditor, "scram-sha-256", good]), 1, "{text}");
    assert_eq!(lines("sqlStatement", &[&owner, "create role auditor", good]), 1, "{text}");
    assert_eq!(lines("sqlStatement", &[&auditor, r#""sqlState" : "42501""#]), 1, "{text}");
    assert_eq!(lines("logout", &[&auditor]), 1, "{text}");
}

/// Bad audit options stop the start with the reference server's message.
#[test]
fn bad_audit_options_stop_the_start() {
    let (code, err) = run_once(&["start", "--auditDestination", "file", "--auditFormat", "JSON"]);
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("auditLog.path must be specified when auditLog.destination is to a file"),
        "{err}"
    );
}

/// Searches that the LDAP server of the tests answered.
static SEARCHES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// An LDAP server for the tests, written from RFC 4511: `uid=<user>,ou=people` binds with `<user>-pw` and nobody with
/// nothing, anything else gets `invalidCredentials`, and a search whose filter names `jane` finds her entry.
fn fake_ldap() -> u16 {
    use teseladb_auth::ldap_ber::{self, tag};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for sock in listener.incoming() {
            let Ok(mut sock) = sock else { return };
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let Ok(n) = sock.read(&mut chunk) else { return };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    while let Ok(Some((_, content, rest))) = ldap_ber::read(&buf) {
                        let used = buf.len() - rest.len();
                        let (id, op) = ldap_ber::expect(content, tag::INTEGER).unwrap();
                        let (t, body, _) = ldap_ber::read_whole(op).unwrap();
                        if t == 0x60 {
                            let parts = ldap_ber::elements(body).unwrap();
                            let dn = String::from_utf8_lossy(parts[1].1).into_owned();
                            let user =
                                dn.strip_prefix("uid=").and_then(|d| d.strip_suffix(",ou=people"));
                            let ok = match user {
                                Some(u) => parts[2].1 == format!("{u}-pw").as_bytes(),
                                None => dn.is_empty() && parts[2].1.is_empty(),
                            };
                            let mut r =
                                ldap_ber::element(tag::ENUMERATED, &[if ok { 0 } else { 49 }]);
                            ldap_ber::put(&mut r, tag::OCTET_STRING, b"");
                            ldap_ber::put(&mut r, tag::OCTET_STRING, b"");
                            let mut m = ldap_ber::element(tag::INTEGER, id);
                            m.extend_from_slice(&ldap_ber::element(0x61, &r));
                            let _ = sock.write_all(&ldap_ber::element(tag::SEQUENCE, &m));
                        }
                        if t == 0x63 {
                            SEARCHES.fetch_add(1, Ordering::SeqCst);
                            let answer = |op: Vec<u8>| {
                                let mut m = ldap_ber::element(tag::INTEGER, id);
                                m.extend_from_slice(&op);
                                ldap_ber::element(tag::SEQUENCE, &m)
                            };
                            if body.windows(4).any(|w| w == b"jane") {
                                let mut e =
                                    ldap_ber::element(tag::OCTET_STRING, b"uid=jane,ou=people");
                                ldap_ber::put(&mut e, tag::SEQUENCE, &[]);
                                let _ = sock.write_all(&answer(ldap_ber::element(0x64, &e)));
                            }
                            let mut r = ldap_ber::element(tag::ENUMERATED, &[0]);
                            ldap_ber::put(&mut r, tag::OCTET_STRING, b"");
                            ldap_ber::put(&mut r, tag::OCTET_STRING, b"");
                            let _ = sock.write_all(&answer(ldap_ber::element(0x65, &r)));
                        }
                        buf.drain(..used);
                    }
                }
            });
        }
    });
    port
}

/// A password that a directory checks (013 FR-025): by the name that the rule writes with the user, and by the entry that a
/// search finds.
#[test]
fn a_rule_asks_the_ldap_server_for_the_password() {
    let d = dir("ldap");
    let data = d.0.join("data");
    let log = d.0.join("node.log");
    let port = fake_ldap();
    let server = format!("ldapserver=127.0.0.1 ldapport={port}");
    let file = rules(
        &d,
        &format!(
            "hostssl all {FIRST_ROLE} all scram-sha-256\n\
             hostssl all jane all ldap {server} ldapprefix=\"uid=\" ldapsuffix=\",ou=people\"\n\
             hostssl all all all reject\n"
        ),
    );
    let node = start_with(&data, &log, &["--sql-hba-file", &file]);
    let ca = ca_of(&data);
    let mut owner = node.owner(&data);
    owner.run("create role jane login");
    let enter = |password: &str| {
        Client::with_password(node.wire(&ca, None), "jane", password)
            .map(|mut c| c.one("select current_user"))
    };
    assert_eq!(enter("jane-pw").as_deref(), Ok("jane"));
    assert_eq!(enter("wrong").unwrap_err(), NOT_AUTHORIZED);
    assert_eq!(SEARCHES.load(Ordering::SeqCst), 0);
    let searches = format!(
        "hostssl all {FIRST_ROLE} all scram-sha-256\n\
         hostssl all jane all ldap {server} ldapbasedn=\"ou=people\"\n"
    );
    std::fs::write(&file, searches).unwrap();
    owner.run("select pg_reload_conf()");
    let until = std::time::Instant::now() + READY_WAIT;
    while enter("jane-pw").is_err() || SEARCHES.load(Ordering::SeqCst) == 0 {
        assert!(std::time::Instant::now() < until, "the rules were not read again");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(enter("wrong").unwrap_err(), NOT_AUTHORIZED);
}

/// A bearer token up to its issuer (013 FR-025): the node looks for the keys of the issuer that the rule names, and one
/// that cannot be reached lets nobody in and tells the client where to get another token. A parameter that does not read
/// stops the start.
#[test]
fn a_token_reaches_the_provider_of_its_issuer() {
    let d = dir("oidc");
    let data = d.0.join("data");
    let log = d.0.join("node.log");
    let issuer = format!("https://{}", free());
    let providers = format!(
        r#"oidcIdentityProviders=[{{"issuer": "{issuer}", "audience": "tdb", "authNamePrefix": "idp", "clientId": "cid", "authorizationClaim": "groups"}}]"#
    );
    let file = rules(
        &d,
        &format!(
            "hostssl all {FIRST_ROLE} all scram-sha-256\n\
             hostssl all alice all oauth issuer={issuer} scope=openid\n"
        ),
    );
    let node = start_with(&data, &log, &["--setParameter", &providers, "--sql-hba-file", &file]);
    let ca = ca_of(&data);
    node.owner(&data).run("create role alice login");
    let b64 = |s: &str| {
        teseladb_x509::pem::base64_encode(s.as_bytes())
            .trim_end_matches('=')
            .replace('+', "-")
            .replace('/', "_")
    };
    let jwt = format!(
        "{}.{}.AAAA",
        b64(r#"{"alg":"RS256","kid":"k1"}"#),
        b64(&format!(r#"{{"iss":"{issuer}","aud":"tdb","sub":"alice","exp":4000000000}}"#))
    );
    let (refused, said) = Client::with_token(node.wire(&ca, None), "alice", &jwt).err().unwrap();
    assert_eq!(refused, NOT_AUTHORIZED);
    assert!(said.contains(&issuer) && said.contains("invalid_token"), "{said}");
    drop(node);
    // The log says why, and not the token.
    let text = std::fs::read_to_string(&log).unwrap();
    let why = "OAuth bearer authentication failed for user \\\"alice\\\"";
    assert!(text.contains(why) || text.contains(&why.replace('\\', "")), "{text}");
    assert!(!text.contains(&jwt), "the token is in the log");
    let (code, err) = run_once(&["start", "--setParameter", "oidcIdentityProviders=[1]"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("oidcIdentityProviders"), "{err}");
    let (code, err) = run_once(&["start", "--setParameter", "awsSTSUrl=http://sts.test"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("STS URL must start with https://"), "{err}");
}

/// The LDAP options and `authenticationMechanisms` stop a start with a bad value.
#[test]
fn bad_ldap_options_stop_the_start() {
    for (v, msg) in [
        ("0", "ldapUserCacheInvalidationInterval must be between 1 and 86400 (24 hours)"),
        ("86401", "ldapUserCacheInvalidationInterval must be between 1 and 86400 (24 hours)"),
        ("x", "ldapUserCacheInvalidationInterval must be a numeric value, 'x' provided"),
    ] {
        let p = format!("ldapUserCacheInvalidationInterval={v}");
        let (code, err) = run_once(&["start", "--setParameter", &p]);
        assert_eq!(code, 2, "{err}");
        assert!(err.contains(msg), "{err}");
    }
    // A data directory of its own: these starts get as far as the PKI.
    let d = dir("bad-ldap");
    let data = d.0.join("data");
    let data = data.to_str().unwrap();
    let (code, err) = run_once(&["start", "--dbpath", data, "--ldapAuthzQueryTemplate", "dc=x"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("need --ldapServers"), "{err}");
    let (code, err) = run_once(&[
        "start",
        "--dbpath",
        data,
        "--ldapServers",
        "127.0.0.1:1",
        "--ldapAuthzQueryTemplate",
        "dc=x?a?wrong",
    ]);
    assert_ne!(code, 0, "{err}");
    assert!(err.contains("authz.queryTemplate"), "{err}");
    let (code, err) = run_once(&["start", "--setParameter", "authenticationMechanisms=FOO"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("Mechanism FOO is not supported"), "{err}");
    let (code, err) = run_once(&["start", "--ldapTimeoutMS", "soon"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("ldapTimeoutMS"), "{err}");
}

/// `teseladb admin cert rotate` (013 T018, FR-006): a new node key and certificate of the cluster's CA, served at once on
/// the port of SQL without a restart. One that cannot be made leaves the certificate there was.
#[test]
fn the_admin_command_rotates_the_node_certificate() {
    let d = dir("cert-rotate");
    let data = d.0.join("data");
    let log = d.0.join("node.log");
    let node = start(&data, &log);
    let ca = ca_of(&data);
    let admin = node.admin.clone();
    let mut open = node.owner(&data);
    let first = node.leaf(&ca);
    assert_eq!(first, disk_leaf(&data));
    let rotate = |extra: &[&str]| {
        let args = [&["admin", "--node", &admin], extra, &["cert", "rotate"]].concat();
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(&args, &mut out, &mut err, &|| true);
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    };
    // Without credentials the port refuses the command (013 FR-017).
    let none = d.0.join("none");
    let (code, _, err) = rotate(&["--dbpath", none.to_str().unwrap()]);
    assert_eq!(code, 1);
    assert_eq!(
        err,
        "teseladb admin: the administration port needs a client certificate over TLS\n"
    );
    assert_eq!(node.leaf(&ca), first);
    // On the node, the node's own certificate is a member of the cluster.
    let (code, out, err) = rotate(&["--dbpath", data.to_str().unwrap()]);
    assert_eq!((code, out.as_str()), (0, "certificates rotated\n"), "{err}");
    let renewed = disk_leaf(&data);
    assert_ne!(renewed, first);
    assert_eq!(node.leaf(&ca), renewed);
    let leaf = Certificate::from_der(&renewed).unwrap();
    assert!(leaf.verify_signed_by(&ca.public_key).is_ok());
    // The connection open before the rotation keeps working.
    assert_eq!(open.one("select 1"), "1");
    // Without the key of the CA there is no other one, and the renewed one stays.
    open.run("create role ops login superuser");
    let ops = d.0.join("ops.pem");
    std::fs::write(&ops, pem_of(&client_identity(&data, &[(oid::COMMON_NAME, "ops")]))).unwrap();
    std::fs::write(data.join(CA_KEY), b"garbage").unwrap();
    let ca_file = data.join(CA_CERT);
    let own = [
        "--tlsCertificateKeyFile",
        ops.to_str().unwrap(),
        "--tlsCAFile",
        ca_file.to_str().unwrap(),
    ];
    let (code, _, err) = rotate(&own);
    assert!(code == 1 && err.contains(CA_KEY), "{err}");
    assert_eq!(node.leaf(&ca), renewed);
}

/// A certificate and its key in the text of a PEM file.
fn pem_of(id: &CertifiedKey) -> String {
    let key = teseladb_x509::pem::encode("PRIVATE KEY", &id.key.to_pkcs8());
    format!("{}{key}", id.chain[0].to_pem())
}

/// The administration port of a secure node (013 FR-017): TLS, `/healthz` for anyone, and the
/// rest for a client certificate whose common name is a role of SQL that may (039 FR-006): a member of `pg_monitor`
/// reads the metrics and the nodes, and what changes something needs a superuser.
#[test]
fn the_administration_port_asks_for_tls_and_roles() {
    use teseladb_server::admin_http::{Method, request, request_with};
    let d = dir("admin-roles");
    let data = d.0.join("data");
    let log = d.0.join("node.log");
    let node = start(&data, &log);
    let ca_file = data.join(CA_CERT);
    let ca = ca_of(&data);
    let admin = node.admin.clone();
    let mut owner = node.owner(&data);
    let subject = "CN=ops,OU=operators,O=teseladb";
    // Without TLS only `/healthz` answers.
    assert_eq!(request(&admin, Method::Get, "/healthz", b"").unwrap(), (200, Vec::new()));
    assert_eq!(request(&admin, Method::Get, "/metrics", b"").unwrap().0, 401);
    // The operator's certificate, of the cluster's CA but not of a node, in a PEM file.
    let name: [(&[u8], &str); 3] = [
        (oid::ORGANIZATION, "teseladb"),
        (oid::ORGANIZATIONAL_UNIT, "operators"),
        (oid::COMMON_NAME, "ops"),
    ];
    let id = client_identity(&data, &name);
    let pem_file = d.0.join("ops.pem");
    std::fs::write(&pem_file, pem_of(&id)).unwrap();
    let mut client = teseladb_tls::ClientConfig::new(Trust::anchors(vec![ca.clone()]));
    client.identity = Some(id);
    let client = Arc::new(client);
    let metrics =
        || request_with(&admin, Some(client.clone()), Method::Get, "/metrics", b"").unwrap();
    assert_eq!(metrics().0, 403, "nobody has that name");
    owner.run("create role ops in role pg_monitor");
    assert_eq!(metrics().0, 403, "it may not log in");
    owner.run("alter role ops login");
    let (status, body) = metrics();
    assert_eq!(status, 200);
    let text = String::from_utf8(body).unwrap();
    assert!(text.contains("teseladb_up 1"), "{text}");
    assert!(text.contains("teseladb_sql_connections{database="), "{text}");
    let cli = |extra: &[&str], words: &[&str]| {
        let args: Vec<String> = ["admin", "--node", &admin]
            .iter()
            .chain(extra)
            .chain(words)
            .map(|s| s.to_string())
            .collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(&args, &mut out, &mut err, &|| true);
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    };
    let (pem_arg, ca_arg) = (pem_file.to_str().unwrap(), ca_file.to_str().unwrap());
    let own = ["--tlsCertificateKeyFile", pem_arg, "--tlsCAFile", ca_arg];
    let (code, out, err) = cli(&own, &["nodes"]);
    assert!(code == 0 && !out.is_empty(), "{err}");
    // `pg_monitor` is not enough to change something.
    let (code, _, err) = cli(&own, &["token", "create"]);
    let refused =
        format!("teseladb admin: {subject} is not authorized: /admin/tokens needs a superuser\n");
    assert_eq!((code, err), (1, refused));
    let out_dir = d.0.join("backup");
    let back_up = ["backup", "--out", out_dir.to_str().unwrap()];
    assert_eq!(cli(&own, &back_up).0, 1);
    owner.run("grant pg_read_all_data, pg_checkpoint to ops");
    let (code, _, err) = cli(&own, &back_up);
    assert_eq!(code, 0, "{err}");
    owner.run("alter role ops superuser");
    let (code, out, err) = cli(&own, &["token", "create"]);
    assert!(code == 0 && !out.is_empty(), "{err}");
    // Who did it is in the log.
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.contains("A backup begins") && text.contains(subject), "{text}");
    // A certificate file without its CA file, and files that do not read, stop the command.
    let (code, _, err) = cli(&["--tlsCertificateKeyFile", pem_arg], &["nodes"]);
    assert_eq!(
        (code, err.as_str()),
        (1, "teseladb admin: --tlsCertificateKeyFile needs --tlsCAFile\n")
    );
    let missing = d.0.join("missing.pem");
    let missing = missing.to_str().unwrap();
    for args in [
        ["--tlsCertificateKeyFile", missing, "--tlsCAFile", ca_arg],
        ["--tlsCertificateKeyFile", pem_arg, "--tlsCAFile", missing],
        ["--tlsCertificateKeyFile", ca_arg, "--tlsCAFile", ca_arg],
        ["--tlsCertificateKeyFile", pem_arg, "--tlsCAFile", pem_arg.trim_end_matches(".pem")],
    ] {
        let (code, _, err) = cli(&args, &["nodes"]);
        assert_eq!(code, 1, "{args:?}: {err}");
    }
    // A data directory whose PKI does not load.
    let broken = d.0.join("broken");
    std::fs::create_dir_all(broken.join("pki")).unwrap();
    std::fs::write(broken.join(CA_CERT), "garbage").unwrap();
    let (code, _, err) = cli(&["--dbpath", broken.to_str().unwrap()], &["nodes"]);
    assert_eq!(code, 1, "{err}");
    drop(node);
}

/// The lines of the secret files of the data directory that could show up in a log: the master
/// key in base64 and in hexadecimal, the body of each private key and the password of the first role.
fn data_secrets(data: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for file in [MASTER_KEY, CA_KEY, NODE_KEY] {
        let text = std::fs::read_to_string(data.join(file)).unwrap();
        for line in text.lines().map(str::trim).filter(|l| l.len() >= 12 && !l.starts_with("-----"))
        {
            out.push((file.to_owned(), line.to_owned()));
        }
    }
    let master = std::fs::read_to_string(data.join(MASTER_KEY)).unwrap();
    let raw = teseladb_x509::pem::base64_decode(master.trim().as_bytes()).unwrap();
    let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    out.push((format!("{MASTER_KEY} (hex)"), hex.to_uppercase()));
    out.push((format!("{MASTER_KEY} (hex)"), hex));
    out.push(("the password of the first role".to_owned(), credentials(data).1));
    out
}

/// No password or key of the node in its log, in what it says of itself or in its metrics (013 FR-023, T030): on one node
/// with logins, a refused login, a role with a password and an operator that reads `/metrics`.
#[test]
fn secrets_stay_out_of_the_log_the_views_and_the_metrics() {
    use teseladb_server::admin_http::{Method, request_with};
    const PASSWORD: &str = "scanned-pw-0123456789";
    const WRONG: &str = "wrong-pw-9876543210";
    const NEXT: &str = "new-pw-0123456789";
    let d = dir("secrets");
    let data = d.0.join("data");
    let log = d.0.join("node.log");
    let node = start(&data, &log);
    let ca = ca_of(&data);
    let mut owner = node.owner(&data);
    owner.run("set log_statement = 'none'");
    owner.run(&format!("create role scanned login password '{PASSWORD}' in role pg_monitor"));
    assert_eq!(node.sign_in(&ca, "scanned", WRONG).err().as_deref(), Some(WRONG_PASSWORD));
    let mut scanned = node.sign_in(&ca, "scanned", PASSWORD).unwrap();
    owner.run(&format!("alter role scanned password '{NEXT}'"));
    // What the node says of itself. The session that wrote a password shows its last statement to itself and to who reads
    // everything, as in the reference, so it does something else first.
    owner.run("select 1");
    let mut seen = String::new();
    for view in ["pg_stat_activity", "pg_settings", "pg_hba_file_rules", "pg_stat_ssl", "pg_roles"]
    {
        seen.push_str(&format!("{:?}\n", scanned.attempt(&format!("select * from {view}"))));
        seen.push_str(&format!("{:?}\n", owner.rows(&format!("select * from {view}"))));
    }
    // The metrics, read by a member of `pg_monitor`.
    let mut client = teseladb_tls::ClientConfig::new(Trust::anchors(vec![ca.clone()]));
    client.identity = Some(client_identity(&data, &[(oid::COMMON_NAME, "scanned")]));
    let (status, body) =
        request_with(&node.admin, Some(Arc::new(client)), Method::Get, "/metrics", b"").unwrap();
    assert_eq!(status, 200);
    seen.push_str(&String::from_utf8(body).unwrap());
    drop((scanned, owner, node));
    seen.push_str(&std::fs::read_to_string(&log).unwrap());
    let mut secrets = data_secrets(&data);
    secrets.extend([PASSWORD, WRONG, NEXT].map(|p| ("a password".to_owned(), p.to_owned())));
    for (name, value) in &secrets {
        // The name of what leaked, never its value.
        assert!(!seen.contains(value.as_str()), "{name} is in the log, the views or the metrics");
    }
}

/// A client that checks the name reaches the node by the host of `--advertise`, whatever addresses it listens on.
#[test]
fn a_client_that_checks_the_name_connects_by_the_advertised_host() {
    let d = dir("advertised");
    let data = d.0.join("data");
    let options = ["--bind_ip", "0.0.0.0", "--advertise", "node-01"];
    let node = start_with(&data, &d.0.join("node.log"), &options);
    let ca = ca_of(&data);
    for host in ["node-01", "localhost"] {
        assert_eq!(tls_to(node.sql, &ca, host, None).err(), None, "{host}");
    }
    for host in ["node-02", "0.0.0.0"] {
        assert!(tls_to(node.sql, &ca, host, None).is_err(), "{host}");
    }
}

fn start(data: &Path, log: &Path) -> Started {
    start_with(data, log, &[])
}
