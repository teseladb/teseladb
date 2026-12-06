//! The cluster's nodes as Docker containers on a network of their own, each with a fixed address
//! and a volume that outlives it: replacing a node is stopping its container and starting another
//! image on the same volume and address, as an operator upgrading in place does. A recreated
//! container keeps its address, or the nodes that still run would not find it again (seen in the
//! rehearsal of 0.2.0).

use std::process::Command;

/// The network of the test and its addresses: node `k` (1 to 3) at `SUBNET_PREFIX.1k`.
pub const NETWORK: &str = "teseladb-upgrade";
const SUBNET: &str = "172.30.23.0/24";
const SUBNET_PREFIX: &str = "172.30.23";
/// The port between nodes, inside the network.
const PEER_PORT: u16 = 27100;
/// The first port of the host the nodes' clients' ports are published on: node `k` at this plus `k`.
pub const HOST_PORT_BASE: u16 = 27_330;
/// What a container may use, within a laptop's Docker.
const MEMORY: &str = "2g";

/// One node of the cluster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Node(pub u8);

impl Node {
    /// The container's name.
    pub fn container(self) -> String {
        format!("teseladb-upgrade-{}", self.0)
    }

    /// The volume with the node's data.
    pub fn volume(self) -> String {
        format!("teseladb-upgrade-data-{}", self.0)
    }

    /// Its address on the network.
    pub fn ip(self) -> String {
        format!("{SUBNET_PREFIX}.1{}", self.0)
    }

    /// The host's port of its clients' port.
    pub fn host_port(self) -> u16 {
        HOST_PORT_BASE + u16::from(self.0)
    }
}

/// The arguments of `docker run` for `node` on `image`: joining node 1 when `join`, with the
/// environment `env` (`NAME=value`) and the options `extra` of `teseladb start` after the common ones.
pub fn run_args(
    node: Node,
    image: &str,
    join: bool,
    env: &[String],
    extra: &[String],
) -> Vec<String> {
    let mut a: Vec<String> = ["run", "-d", "--name"].map(str::to_owned).to_vec();
    a.push(node.container());
    a.extend(["--network".to_owned(), NETWORK.to_owned(), "--ip".to_owned(), node.ip()]);
    a.extend(["--memory".to_owned(), MEMORY.to_owned()]);
    a.extend(["-v".to_owned(), format!("{}:/data", node.volume())]);
    a.extend(["-p".to_owned(), format!("127.0.0.1:{}:27017", node.host_port())]);
    for e in env {
        a.extend(["-e".to_owned(), e.clone()]);
    }
    a.push(image.to_owned());
    a.extend(
        [
            "start",
            "--dbpath",
            "/data",
            "--bind_ip",
            "0.0.0.0",
            "--insecure",
            "--insecure-allow-remote",
            "--admin-listen",
            "0.0.0.0:27200",
            "--cores",
            "1",
        ]
        .map(str::to_owned),
    );
    a.extend(["--peer-listen".to_owned(), format!("0.0.0.0:{PEER_PORT}")]);
    a.extend(["--advertise".to_owned(), node.ip()]);
    a.extend(extra.iter().cloned());
    // Only at its first start: a node that already joined finds its cluster in its data.
    if join {
        a.extend(["--join".to_owned(), format!("{}:{PEER_PORT}", Node(1).ip())]);
    }
    a
}

/// Runs `docker` with `args`; its standard output, or why it failed.
pub fn docker(args: &[String]) -> Result<String, String> {
    let out = Command::new("docker").args(args).output().map_err(|e| format!("docker: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "docker {}: {}",
            args.first().map_or("", String::as_str),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn docker_strs(args: &[&str]) -> Result<String, String> {
    docker(&args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
}

/// The network and the three volumes, new: what an earlier run left is taken away first.
pub fn create() -> Result<(), String> {
    remove();
    docker_strs(&["network", "create", "--subnet", SUBNET, NETWORK])?;
    for k in 1..=3 {
        docker_strs(&["volume", "create", &Node(k).volume()])?;
    }
    Ok(())
}

/// Takes the containers, the volumes and the network away, whatever is left of them.
pub fn remove() {
    for k in 1..=3 {
        let _ = docker_strs(&["rm", "-f", &Node(k).container()]);
        let _ = docker_strs(&["volume", "rm", "-f", &Node(k).volume()]);
    }
    let _ = docker_strs(&["network", "rm", NETWORK]);
}

/// Starts `node` on `image`, with the options `extra` of `teseladb start`.
pub fn start(
    node: Node,
    image: &str,
    join: bool,
    env: &[String],
    extra: &[String],
) -> Result<(), String> {
    docker(&run_args(node, image, join, env, extra)).map(drop)
}

/// Stops `node` as an operator does (its shutdown runs, within 60 s) and takes its container
/// away; its volume stays.
pub fn stop(node: Node) -> Result<(), String> {
    docker_strs(&["stop", "-t", "60", &node.container()])?;
    docker_strs(&["rm", &node.container()]).map(drop)
}

/// The log of `node`'s container so far (the node logs to its standard streams).
pub fn logs(node: Node) -> Result<String, String> {
    let out = Command::new("docker")
        .args(["logs", &node.container()])
        .output()
        .map_err(|e| format!("docker logs: {e}"))?;
    Ok(format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

/// The lines of `log` that say a range or Group 0 stopped applying: an entry or a snapshot of
/// another version that the node does not read.
pub fn stops(log: &str) -> Vec<&str> {
    const SIGNS: [&str; 3] =
        ["a range stopped", "node is recovering", "its snapshot could not be unwrapped"];
    log.lines().filter(|l| SIGNS.iter().any(|s| l.contains(s))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_runs_on_its_address_volume_and_port_and_joins_only_once() {
        let a = run_args(Node(2), "img@sha256:ab", true, &["X=1".to_owned()], &[]);
        let joined = a.join(" ");
        assert!(joined.starts_with("run -d --name teseladb-upgrade-2 --network teseladb-upgrade"));
        assert!(joined.contains("--ip 172.30.23.12"));
        assert!(joined.contains("-v teseladb-upgrade-data-2:/data"));
        assert!(joined.contains("-p 127.0.0.1:27332:27017"));
        assert!(joined.contains("-e X=1 img@sha256:ab start --dbpath /data"));
        assert!(joined.contains("--advertise 172.30.23.12"));
        assert!(joined.ends_with("--join 172.30.23.11:27100"));
        let again = run_args(Node(2), "img", false, &[], &[]).join(" ");
        assert!(!again.contains("--join"));
        let extra = ["--inference-threads".to_owned(), "1".to_owned()];
        let with = run_args(Node(1), "img", false, &[], &extra).join(" ");
        assert!(with.ends_with("--advertise 172.30.23.11 --inference-threads 1"), "{with}");
    }

    #[test]
    fn the_log_lines_of_a_stop_are_found() {
        let log =
            "ok\n{\"msg\":\"a range stopped: it applies, reads and writes nothing more\"}\nok";
        assert_eq!(stops(log).len(), 1);
        assert!(stops("all good\n").is_empty());
    }
}
