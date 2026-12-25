//! Logins on a cluster of three nodes that ask for passwords (013 FR-012, 007 FR-001): a role made, or dropped and made
//! again, on one node signs in on any other with the next command, also while Group 0 changes leader. A driver's runner
//! made its user through one node and signed in through another, and was refused while Group 0 changed leader (026 drivers'
//! battery, 7-12-2026).

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
#[path = "common/rel_client.rs"]
mod rel_client;

#[cfg(target_os = "linux")]
fn main() {
    cases::main();
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod cases {
    use std::net::TcpStream;
    use std::process::Command;
    use std::thread;
    use std::time::Duration;

    use teseladb_names::rel::PRODUCT_LOWER;
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeProc, start_self};
    use teseladb_server::rel::{Access, RelPortConfig};

    use crate::common::{self, READY, open_port};
    use crate::procs;
    use crate::rel_client::{Client, MADE, SqlPort};

    pub fn main() {
        procs::main(
            &[(
                "a_role_made_on_one_node_signs_in_on_another_with_the_next_command",
                a_role_made_on_one_node_signs_in_on_another_with_the_next_command,
            )],
            &[("secured", |a| secured(a.join.clone()))],
        );
    }

    /// How many times a role is made on one node and signs in on another.
    const ROUNDS: usize = 9;

    /// A node that only trusts the first role, and asks the others for their passwords.
    fn secured(join: Vec<String>) -> NodeConfig {
        let file = std::env::temp_dir().join(format!("teseladb-logins-{}", std::process::id()));
        let rules = format!("host all {PRODUCT_LOWER} all trust\nhost all all all scram-sha-256\n");
        std::fs::write(&file, rules).unwrap();
        let access = Access { rules_file: Some(file), insecure: true, ..Access::default() };
        NodeConfig { rel: Some(RelPortConfig { access, ..open_port() }), ..common::config(join) }
    }

    fn start(join: &[String]) -> NodeProc {
        let node = start_self("secured", join, None, &[]);
        assert!(node.wait_ready(READY));
        node
    }

    /// Sends `signal` (`STOP`, `CONT`) to the process of `node`.
    fn signal(node: &NodeProc, signal: &str) {
        let sent = Command::new("kill")
            .args([format!("-{signal}"), node.pid().to_string()])
            .status()
            .expect("kill runs");
        assert!(sent.success(), "kill -{signal}");
    }

    /// A role made on one node, or dropped and made again with another password, signs in on another
    /// node with the next command. That node is held stopped while the role is made, so its copy of
    /// Group 0 is behind when the login reaches it; each node is held in turn, Group 0's leader
    /// among them, so Group 0 changes leader during the test.
    fn a_role_made_on_one_node_signs_in_on_another_with_the_next_command() {
        let first = start(&[]);
        let seed = vec![first.peer_addr().to_string()];
        let nodes = [start(&seed), start(&seed), first];
        let mut owners: Vec<Client> = nodes.iter().map(Client::of).collect();
        let mut wrong = Vec::new();
        for round in 0..ROUNDS {
            let (on, then) = ((round + 1) % 3, round % 3);
            // Odd rounds drop the role of the round before and make it again with a new password,
            // as a runner makes its user again at each start.
            let role = format!("u{}", round - round % 2);
            let password = format!("pw-{round}-0123");
            if round % 2 == 1 {
                owners[on].run(&format!("drop role {role}"));
            }
            signal(&nodes[then], "STOP");
            let made =
                owners[on].attempt(&format!("create role {role} login password '{password}'"));
            // The login reaches the held node before it runs again.
            let at = nodes[then].sql_port();
            let login = thread::spawn({
                let role = role.clone();
                move || {
                    let socket = TcpStream::connect(at).unwrap();
                    socket.set_read_timeout(Some(MADE)).unwrap();
                    Client::sign_in(Box::new(socket), &role, &password)
                        .map(|mut c| c.one("select current_user"))
                }
            });
            thread::sleep(Duration::from_millis(100));
            signal(&nodes[then], "CONT");
            assert!(made.is_ok(), "round {round}: {made:?}");
            let came = login.join().unwrap();
            if came.as_ref() != Ok(&role) {
                wrong.push(format!("round {round}: {role} on node {then}: {came:?}"));
            }
        }
        drop(owners);
        assert!(wrong.is_empty(), "{} logins failed: {wrong:#?}", wrong.len());
        for node in nodes {
            assert!(node.stop().success());
        }
    }
}
