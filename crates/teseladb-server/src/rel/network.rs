//! The network as the rules of access ask for it (036 FR-002): the addresses of the node with their networks, and the names
//! of the hosts.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use teseladb_io::engine::blocking;

use crate::sql_thread;

/// How long a name is asked for.
const LOOKUP: Duration = Duration::from_secs(5);

/// The addresses of IPv4: those that the tree of the routes calls of the host, each with the bits of the route of the
/// table without a gateway that has it.
fn addresses_v4(tree: &str, routes: &str) -> Vec<(IpAddr, u8)> {
    let route = |line: &str| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let number = |n: usize| u32::from_str_radix(fields.get(n)?, 16).ok().map(u32::from_be);
        let (network, gateway, mask) = (number(1)?, number(2)?, number(7)?);
        (gateway == 0 && mask != 0).then_some((network, mask))
    };
    let networks: Vec<(u32, u32)> = routes.lines().skip(1).filter_map(route).collect();
    let mut found: Vec<(IpAddr, u8)> = Vec::new();
    let mut last = None;
    for line in tree.lines().map(str::trim) {
        if let Some(address) = line.strip_prefix("|-- ") {
            last = address.parse::<Ipv4Addr>().ok();
        } else if line == "/32 host LOCAL"
            && let Some(address) = last
        {
            let number = u32::from(address);
            let own = networks.iter().filter(|(network, mask)| number & mask == *network);
            let bits = match own.map(|(_, mask)| mask.count_ones()).max() {
                Some(bits) => u8::try_from(bits).unwrap_or(32),
                None if address.is_loopback() => 8,
                None => 32,
            };
            found.push((IpAddr::V4(address), bits));
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

/// The addresses of IPv6, from the list of the system.
fn addresses_v6(list: &str) -> Vec<(IpAddr, u8)> {
    let address = |line: &str| {
        let mut fields = line.split_whitespace();
        let number = u128::from_str_radix(fields.next()?, 16).ok()?;
        let bits = u8::from_str_radix(fields.nth(1)?, 16).ok()?;
        Some((IpAddr::V6(Ipv6Addr::from(number)), bits))
    };
    list.lines().filter_map(address).collect()
}

/// The addresses of the node with the bits of their networks.
pub(super) fn interfaces() -> Vec<(IpAddr, u8)> {
    // What the system does not have, such as IPv6, is not there.
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let mut found = addresses_v4(&read("/proc/net/fib_trie"), &read("/proc/net/route"));
    found.extend(addresses_v6(&read("/proc/net/if_inet6")));
    found
}

/// Whether the name of a host is the one of a rule, or is in its domain when it starts with a dot.
fn is_name(rule: &str, host: &str) -> bool {
    if !rule.starts_with('.') {
        return rule.eq_ignore_ascii_case(host);
    }
    let from = host.len().checked_sub(rule.len());
    from.filter(|n| *n > 0)
        .and_then(|n| host.get(n..))
        .is_some_and(|end| end.eq_ignore_ascii_case(rule))
}

/// Whether an address is of a host: its name is the one of the rule, and that name has the address.
pub(super) fn is_at(address: IpAddr, rule: &str) -> bool {
    let address = address.to_canonical();
    let named = blocking::offload(move || teseladb_sys::host_name::name_of(address));
    let Ok(Ok(name)) = sql_thread::wait(named) else { return false };
    if !is_name(rule, &name) {
        return false;
    }
    sql_thread::wait(blocking::resolve(&name, 0, LOOKUP))
        .is_ok_and(|all| all.iter().any(|a| a.ip().to_canonical() == address))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TREE: &str = "Main:
  +-- 0.0.0.0/0 3 0 5
     |-- 0.0.0.0
        /0 universe UNICAST
     +-- 172.17.0.0/16 2 0 2
        |-- 172.17.0.0
           /16 link UNICAST
        |-- 172.17.0.2
           /32 host LOCAL
        |-- 172.17.255.255
           /32 link BROADCAST
Local:
     |-- 127.0.0.1
        /32 host LOCAL
     |-- 172.17.0.2
        /32 host LOCAL
";
    const ROUTES: &str = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU
eth0\t00000000\t010011AC\t0003\t0\t0\t0\t00000000\t0
eth0\t000011AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0
";

    #[test]
    fn the_addresses_come_with_the_bits_of_their_networks() {
        let found = addresses_v4(TREE, ROUTES);
        let expected = [("127.0.0.1", 8), ("172.17.0.2", 16)]
            .map(|(a, bits)| (a.parse::<IpAddr>().unwrap(), bits));
        assert_eq!(found, expected);
        let list = "fe80000000000000004211fffe110002 05 40 20 80 eth0\n\
                    00000000000000000000000000000001 01 80 10 80 lo\n";
        let expected =
            [("fe80::42:11ff:fe11:2", 64), ("::1", 128)].map(|(a, b)| (a.parse().unwrap(), b));
        assert_eq!(addresses_v6(list), expected);
    }

    #[test]
    fn a_name_that_starts_with_a_dot_is_a_domain() {
        assert!(is_name("db.example.com", "DB.example.com"));
        assert!(is_name(".example.com", "db.example.com"));
        assert!(!is_name(".example.com", "example.com"));
        assert!(!is_name(".example.com", ".example.com"));
        assert!(!is_name("example.com", "db.example.com"));
    }
}
