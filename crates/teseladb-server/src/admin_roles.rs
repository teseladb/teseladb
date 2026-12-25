//! Who may ask what of the administration port (039 FR-006, contract `backup-admin.md`): the user of a client
//! certificate is the role of SQL that its common name says, as in the port of SQL, and each route needs something of it.

use std::fmt;

use crate::admin::{METRICS, NODES, RANGES};
use crate::admin_zones::ZONES;
use crate::backup::{BACKUP, RESTORE};

/// What a route asks of a role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needs {
    /// Membership of `pg_monitor`.
    Monitor,
    /// Membership of `pg_read_all_data` and of `pg_checkpoint`.
    Backup,
    /// A superuser.
    Superuser,
    /// The credential of a node: no role reaches it, because there are none while the cluster waits for a backup.
    Node,
}

impl fmt::Display for Needs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Needs::Monitor => "a member of pg_monitor",
            Needs::Backup => "a member of pg_read_all_data and pg_checkpoint",
            Needs::Superuser => "a superuser",
            Needs::Node => "the certificate of a node of the cluster",
        })
    }
}

/// What the route of `path` asks.
pub fn needs(path: &str) -> Needs {
    let under =
        |root: &str| path.strip_prefix(root).is_some_and(|r| r.is_empty() || r.starts_with('/'));
    match path {
        METRICS | NODES | RANGES | ZONES => Needs::Monitor,
        _ if under(BACKUP) => Needs::Backup,
        _ if under(RESTORE) => Needs::Node,
        _ => Needs::Superuser,
    }
}

/// The common name in `subject`, a name as RFC 4514 writes it; `None` if it has none, or several.
pub fn common_name(subject: &str) -> Option<String> {
    let mut found = None;
    for part in attributes(subject) {
        let Some(value) = part.strip_prefix("CN=") else { continue };
        // One in hexadecimal is not text.
        if found.is_some() || value.is_empty() || value.starts_with('#') {
            return None;
        }
        found = Some(unescaped(value)?);
    }
    found
}

/// The attributes of a name: what the commas and the plus signs that are not escaped part.
fn attributes(subject: &str) -> Vec<&str> {
    let (mut all, mut from, mut escaped) = (Vec::new(), 0, false);
    for (at, c) in subject.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            ',' | '+' => {
                all.push(&subject[from..at]);
                from = at + 1;
            }
            _ => {}
        }
    }
    all.push(&subject[from..]);
    all
}

/// A value without its escapes: a character after a backslash, or a byte as two digits.
fn unescaped(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let (mut out, mut at) = (Vec::with_capacity(bytes.len()), 0);
    while let Some(b) = bytes.get(at) {
        if *b != b'\\' {
            out.push(*b);
            at += 1;
            continue;
        }
        let pair = value.get(at + 1..at + 3).and_then(crate::backup::manifest::unhex);
        match pair.as_deref() {
            Some([byte]) => {
                out.push(*byte);
                at += 3;
            }
            _ => {
                out.push(*bytes.get(at + 1)?);
                at += 2;
            }
        }
    }
    // A name with a zero inside would be another one for whoever stops at it.
    String::from_utf8(out).ok().filter(|name| !name.contains('\0'))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn each_route_asks_what_it_needs() {
        for (path, asks) in [
            (METRICS, Needs::Monitor),
            (NODES, Needs::Monitor),
            (RANGES, Needs::Monitor),
            (ZONES, Needs::Monitor),
            ("/admin/zones/set", Needs::Superuser),
            ("/admin/zones/unset", Needs::Superuser),
            ("/admin/ranges/split", Needs::Superuser),
            ("/admin/backup", Needs::Backup),
            ("/admin/backup/7/0", Needs::Backup),
            ("/admin/backup/end", Needs::Backup),
            ("/admin/restore", Needs::Node),
            ("/admin/restore/prepare", Needs::Node),
            ("/admin/backups", Needs::Superuser),
            ("/admin/restored", Needs::Superuser),
            ("/admin/nodes/3/drain", Needs::Superuser),
            ("/admin/ranges/3/split", Needs::Superuser),
            ("/admin/tokens", Needs::Superuser),
            ("/debug/heap", Needs::Superuser),
            ("/whatever", Needs::Superuser),
        ] {
            assert_eq!(needs(path), asks, "{path}");
        }
    }

    #[test]
    fn the_role_is_the_common_name_of_the_certificate() {
        let name = |s: &str| common_name(s);
        assert_eq!(name("CN=ann").as_deref(), Some("ann"));
        assert_eq!(name("CN=ann,OU=ops,O=acme").as_deref(), Some("ann"));
        assert_eq!(name("O=acme+CN=ann").as_deref(), Some("ann"));
        assert_eq!(name("CN=a\\,b\\+c\\\\").as_deref(), Some("a,b+c\\"));
        assert_eq!(name("CN=\\C3\\B1u").as_deref(), Some("ñu"));
        assert_eq!(name("CN=ñu").as_deref(), Some("ñu"));
    }

    #[test]
    fn a_name_inside_another_attribute_is_nobody() {
        for odd in [
            "",
            "O=acme",
            "O=a\\,CN=root",
            "O=a\\+CN=root",
            "CN=ann,CN=root",
            "CN=",
            "CN=#0c03616e6e",
            "CN=root\\00.example.net",
            "CN=ann\\",
        ] {
            assert_eq!(common_name(odd), None, "{odd}");
        }
    }
}
