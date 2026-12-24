//! Translated from libpq/hba.c of the reference (see the NOTICE of teseladb-rel-session): the rules that say who may
//! connect, from where and how they prove it. The first rule that fits a connection is the one that counts.

use core::net::IpAddr;

use teseladb_rel_core::{SqlError, SqlResult, states};

use super::start::Replication;

/// A word of a rule. Between quotes it is never a keyword.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    /// Its text.
    pub text: String,
    /// Whether it started with a quote.
    pub quoted: bool,
}

impl Token {
    fn is(&self, keyword: &str) -> bool {
        !self.quoted && self.text == keyword
    }

    /// The expression of a word that starts with a slash.
    fn regex(&self) -> Option<&str> {
        self.text.strip_prefix('/').filter(|_| !self.quoted)
    }
}

/// How a connection has to be encrypted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Kind {
    Local,
    Host,
    Tls,
    Plain,
}

/// Where the client has to be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    /// Anywhere.
    All,
    /// In a network: an address of it and the mask, at the top of its number.
    Network(IpAddr, u128),
    /// At an address of this node.
    SameHost,
    /// In a network of this node.
    SameNet,
    /// At a name, or in a domain when it starts with a dot.
    Name(String),
}

/// How the client proves who it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Method {
    Trust,
    Reject,
    Password,
    /// The name of an older one, for which a password is proved as with the next.
    Md5,
    Scram,
    Ldap,
    Cert,
    OAuth,
}

/// What a certificate of the client has to prove besides the method.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum ClientCert {
    #[default]
    Off,
    /// That an authority of the node signed it.
    Ca,
    /// That, and that its name is the role's.
    Full,
}

/// A rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    /// Its line, from 1.
    pub line: usize,
    /// The kind of connection.
    pub kind: Kind,
    /// The databases.
    pub databases: Vec<Token>,
    /// The roles.
    pub roles: Vec<Token>,
    /// The address.
    pub address: Address,
    /// The method.
    pub method: Method,
    /// What it asks of the certificate.
    pub client_cert: ClientCert,
    /// Whether the whole name of the certificate counts (`clientname=DN`).
    pub whole_name: bool,
    /// The other options, in their order.
    pub options: Vec<(String, String)>,
}

impl Rule {
    /// The value of an option.
    pub fn option(&self, name: &str) -> Option<&str> {
        self.options.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// Whether the name of the client goes through a map of names. The node has none, so such a rule lets nobody in.
    pub fn has_map(&self) -> bool {
        self.option("map").is_some_and(|map| !map.is_empty())
    }
}

/// A connection that asks to come in.
#[derive(Clone, Copy, Debug)]
pub struct Peer<'a> {
    /// Its address; `None` for a local one.
    pub address: Option<IpAddr>,
    /// Whether it is encrypted.
    pub encrypted: bool,
    /// The role it asks for.
    pub user: &'a str,
    /// The database.
    pub database: &'a str,
    /// Whether it is of replication.
    pub replication: Replication,
}

/// What the rules ask of the node.
pub trait Lookup {
    /// Whether a role is `group` or a member of it, without counting that it is a superuser.
    fn is_member(&self, role: &str, group: &str) -> bool;
    /// Whether a text fits an expression.
    fn fits(&self, expression: &str, text: &str) -> bool;
    /// Whether the client is at a name, both ways.
    fn is_at(&self, address: IpAddr, name: &str) -> bool;
    /// The addresses of the node with the bits of their networks.
    fn interfaces(&self) -> Vec<(IpAddr, u8)>;
}

#[cold]
fn wrong(message: impl Into<String>) -> SqlError {
    SqlError::new(states::CONFIG_FILE_ERROR, message)
}

/// The fields of a line, each one a list of words separated by commas.
fn fields(line: &str) -> Vec<Vec<Token>> {
    let (mut out, mut field) = (Vec::new(), Vec::new());
    let mut chars = line.chars().peekable();
    loop {
        while chars.next_if(|c| matches!(c, ' ' | '\t' | '\r' | ',')).is_some() {}
        let (mut text, mut inside, mut quoted, mut any, mut comma) =
            (String::new(), false, false, false, false);
        while let Some(c) = chars.next() {
            match c {
                '"' if inside && chars.peek() == Some(&'"') => {
                    chars.next();
                    text.push('"');
                }
                '"' => {
                    quoted |= text.is_empty() && !any;
                    (inside, any) = (!inside, true);
                }
                _ if inside => text.push(c),
                '#' => {
                    chars.by_ref().for_each(drop);
                    break;
                }
                ',' => {
                    comma = true;
                    break;
                }
                ' ' | '\t' | '\r' => break,
                _ => text.push(c),
            }
        }
        let empty = text.is_empty() && !any;
        if !empty {
            field.push(Token { text, quoted });
        }
        if !comma && !field.is_empty() {
            out.push(std::mem::take(&mut field));
        }
        if chars.peek().is_none() {
            out.extend((!field.is_empty()).then_some(field));
            return out;
        }
    }
}

fn single(field: Vec<Token>, message: &str, hint: &str) -> SqlResult<Token> {
    match <[Token; 1]>::try_from(field) {
        Ok([token]) => Ok(token),
        Err(_) => Err(wrong(message).hint(hint)),
    }
}

fn address(token: &Token, rest: &mut impl Iterator<Item = Vec<Token>>) -> SqlResult<Address> {
    for (keyword, address) in
        [("all", Address::All), ("samehost", Address::SameHost), ("samenet", Address::SameNet)]
    {
        if token.is(keyword) {
            return Ok(address);
        }
    }
    let (text, mask) = match token.text.split_once('/') {
        Some((text, mask)) => (text, Some(mask)),
        None => (token.text.as_str(), None),
    };
    let Ok(ip) = text.parse::<IpAddr>() else {
        if mask.is_some() {
            return Err(wrong(format!(
                "specifying both host name and CIDR mask is invalid: \"{}\"",
                token.text
            )));
        }
        return Ok(Address::Name(token.text.clone()));
    };
    if let Some(mask) = mask {
        let bits = mask.parse::<u8>().ok().filter(|b| *b <= width(ip));
        return bits
            .map(|bits| Address::Network(ip, mask_of(bits)))
            .ok_or_else(|| wrong(format!("invalid CIDR mask in address \"{}\"", token.text)));
    }
    let field = rest.next().ok_or_else(|| {
        wrong("end-of-line before netmask specification")
            .hint("Specify an address range in CIDR notation, or provide a separate netmask.")
    })?;
    let mask = single(field, "multiple values specified for netmask", "Specify one mask.")?;
    let parsed = mask.text.parse::<IpAddr>().ok();
    let parsed = parsed.ok_or_else(|| wrong(format!("invalid IP mask \"{}\"", mask.text)))?;
    if parsed.is_ipv4() != ip.is_ipv4() {
        return Err(wrong("IP address and mask do not match"));
    }
    Ok(Address::Network(ip, bits(parsed)))
}

/// The mask of so many bits, at the top of a number.
fn mask_of(prefix: u8) -> u128 {
    u128::MAX.checked_shl(128 - u32::from(prefix.min(128))).unwrap_or(0)
}

fn width(ip: IpAddr) -> u8 {
    if ip.is_ipv4() { 32 } else { 128 }
}

/// The bits of an address at the top of a number.
fn bits(ip: IpAddr) -> u128 {
    match ip {
        IpAddr::V4(ip) => u128::from(ip.to_bits()) << 96,
        IpAddr::V6(ip) => ip.to_bits(),
    }
}

fn method(token: &Token) -> SqlResult<Method> {
    Ok(match token.text.as_str() {
        "trust" => Method::Trust,
        "reject" => Method::Reject,
        "password" => Method::Password,
        // With a secret of the later mechanism, the one the server keeps, both are the same.
        "md5" => Method::Md5,
        "scram-sha-256" => Method::Scram,
        "ldap" => Method::Ldap,
        "cert" => Method::Cert,
        "oauth" => Method::OAuth,
        name @ ("ident" | "peer" | "gss" | "sspi" | "pam" | "bsd") => {
            return Err(wrong(format!(
                "invalid authentication method \"{name}\": not supported by this build"
            )));
        }
        name => return Err(wrong(format!("invalid authentication method \"{name}\""))),
    })
}

/// The options each method takes, besides those of a certificate.
const OPTIONS: &[(&str, &[Method], &str)] = &[
    ("map", &[Method::Cert, Method::OAuth], "ident, peer, gssapi, sspi, cert, and oauth"),
    ("ldapurl", &[Method::Ldap], "ldap"),
    ("ldaptls", &[Method::Ldap], "ldap"),
    ("ldapscheme", &[Method::Ldap], "ldap"),
    ("ldapserver", &[Method::Ldap], "ldap"),
    ("ldapport", &[Method::Ldap], "ldap"),
    ("ldapbinddn", &[Method::Ldap], "ldap"),
    ("ldapbindpasswd", &[Method::Ldap], "ldap"),
    ("ldapsearchattribute", &[Method::Ldap], "ldap"),
    ("ldapsearchfilter", &[Method::Ldap], "ldap"),
    ("ldapbasedn", &[Method::Ldap], "ldap"),
    ("ldapprefix", &[Method::Ldap], "ldap"),
    ("ldapsuffix", &[Method::Ldap], "ldap"),
    ("issuer", &[Method::OAuth], "oauth"),
    ("scope", &[Method::OAuth], "oauth"),
    ("validator", &[Method::OAuth], "oauth"),
    ("delegate_ident_mapping", &[Method::OAuth], "oauth"),
];

fn option(rule: &mut Rule, name: &str, value: &str) -> SqlResult<()> {
    match name {
        "clientcert" | "clientname" if rule.kind != Kind::Tls => {
            return Err(wrong(format!("{name} can only be configured for \"hostssl\" rows")));
        }
        "clientcert" => {
            rule.client_cert = match value {
                "verify-full" => ClientCert::Full,
                "verify-ca" if rule.method == Method::Cert => {
                    return Err(wrong(
                        "clientcert only accepts \"verify-full\" when using \"cert\" authentication",
                    ));
                }
                "verify-ca" => ClientCert::Ca,
                _ => return Err(wrong(format!("invalid value for clientcert: \"{value}\""))),
            };
            return Ok(());
        }
        "clientname" => {
            rule.whole_name = match value {
                "CN" => false,
                "DN" => true,
                _ => return Err(wrong(format!("invalid value for clientname: \"{value}\""))),
            };
            return Ok(());
        }
        _ => {}
    }
    let Some((_, methods, names)) = OPTIONS.iter().find(|(n, ..)| *n == name) else {
        return Err(wrong(format!("unrecognized authentication option name: \"{name}\"")));
    };
    if !methods.contains(&rule.method) {
        return Err(wrong(format!(
            "authentication option \"{name}\" is only valid for authentication methods {names}"
        )));
    }
    if name == "ldapport" && value.parse::<u16>().is_err() {
        return Err(wrong(format!("invalid LDAP port number: \"{value}\"")));
    }
    if name == "ldapscheme" && !matches!(value, "ldap" | "ldaps") {
        return Err(wrong(format!("invalid ldapscheme value: \"{value}\"")));
    }
    rule.options.push((name.to_owned(), value.to_owned()));
    Ok(())
}

fn needs(rule: &Rule, method: &str, name: &str) -> SqlResult<()> {
    if rule.option(name).is_some() {
        return Ok(());
    }
    Err(wrong(format!("authentication method \"{method}\" requires argument \"{name}\" to be set")))
}

/// What the options of a method have to be together.
fn check_options(rule: &Rule) -> SqlResult<()> {
    let has = |names: &[&str]| names.iter().any(|n| rule.option(n).is_some());
    if rule.method == Method::OAuth {
        needs(rule, "oauth", "issuer")?;
        needs(rule, "oauth", "scope")?;
        if has(&["map"]) && rule.option("delegate_ident_mapping") == Some("1") {
            return Err(wrong("map cannot be used in combination with delegate_ident_mapping"));
        }
    }
    if rule.method == Method::Ldap && !has(&["ldapurl"]) {
        needs(rule, "ldap", "ldapserver")?;
        let searches = ["ldapbasedn", "ldapbinddn", "ldapbindpasswd", "ldapsearchattribute"];
        if has(&["ldapprefix", "ldapsuffix"]) {
            if has(&searches) || has(&["ldapsearchfilter"]) {
                return Err(wrong("cannot mix options for simple bind and search+bind modes"));
            }
        } else if !has(&["ldapbasedn"]) {
            return Err(wrong(
                "authentication method \"ldap\" requires argument \"ldapbasedn\", \"ldapprefix\", or \"ldapsuffix\" to be set",
            ));
        }
        if has(&["ldapsearchattribute"]) && has(&["ldapsearchfilter"]) {
            return Err(wrong("cannot use ldapsearchattribute together with ldapsearchfilter"));
        }
    }
    Ok(())
}

fn rule(line: usize, fields: Vec<Vec<Token>>) -> SqlResult<Rule> {
    let mut fields = fields.into_iter();
    let first = fields.next().unwrap_or_default();
    let kind = single(
        first,
        "multiple values specified for connection type",
        "Specify exactly one connection type per line.",
    )?;
    let kind = match kind.text.as_str() {
        "local" => Kind::Local,
        "host" | "hostnogssenc" => Kind::Host,
        "hostssl" => Kind::Tls,
        "hostnossl" => Kind::Plain,
        "hostgssenc" => {
            return Err(wrong(
                "hostgssenc record cannot match because GSSAPI is not supported by this build",
            ));
        }
        other => return Err(wrong(format!("invalid connection type \"{other}\""))),
    };
    let databases =
        fields.next().ok_or_else(|| wrong("end-of-line before database specification"))?;
    let roles = fields.next().ok_or_else(|| wrong("end-of-line before role specification"))?;
    let mut place = Address::All;
    if kind != Kind::Local {
        let field =
            fields.next().ok_or_else(|| wrong("end-of-line before IP address specification"))?;
        let token = single(
            field,
            "multiple values specified for host address",
            "Specify one address range per line.",
        )?;
        place = address(&token, &mut fields)?;
    }
    let field = fields.next().ok_or_else(|| wrong("end-of-line before authentication method"))?;
    let token = single(
        field,
        "multiple values specified for authentication type",
        "Specify exactly one authentication type per line.",
    )?;
    let method = method(&token)?;
    if method == Method::Cert && kind != Kind::Tls {
        return Err(wrong("cert authentication is only supported on hostssl connections"));
    }
    let client_cert = if method == Method::Cert { ClientCert::Full } else { ClientCert::Off };
    let mut rule = Rule {
        line,
        kind,
        databases,
        roles,
        address: place,
        method,
        client_cert,
        whole_name: false,
        options: Vec::new(),
    };
    for token in fields.flatten() {
        let (name, value) = token.text.split_once('=').ok_or_else(|| {
            wrong(format!("authentication option not in name=value format: {}", token.text))
        })?;
        option(&mut rule, name, value)?;
    }
    check_options(&rule)?;
    Ok(rule)
}

/// The rules of a text, or the first line that is wrong.
pub fn parse(text: &str, file: &str) -> SqlResult<Vec<Rule>> {
    let read = |(line, rule): (usize, SqlResult<Rule>)| {
        rule.map_err(|e| e.within(format!("line {line} of configuration file \"{file}\"")))
    };
    parse_lines(text).into_iter().map(read).collect()
}

/// Each rule of a text with its line, or what is wrong in it.
#[must_use]
pub fn parse_lines(text: &str) -> Vec<(usize, SqlResult<Rule>)> {
    let (mut rules, mut pending, mut start) = (Vec::new(), String::new(), 0);
    for (i, line) in text.lines().enumerate() {
        if pending.is_empty() {
            start = i + 1;
        }
        // A backslash at the end joins the line with the next one.
        if let Some(line) = line.strip_suffix('\\') {
            pending += line;
            continue;
        }
        pending += line;
        let found = fields(&std::mem::take(&mut pending));
        if !found.is_empty() {
            rules.push((start, rule(start, found)));
        }
    }
    rules
}

fn in_network(ip: IpAddr, network: IpAddr, mask: u128) -> bool {
    let ip = ip.to_canonical();
    ip.is_ipv4() == network.is_ipv4() && (bits(ip) ^ bits(network)) & mask == 0
}

impl Rule {
    fn takes_address(&self, peer: &Peer<'_>, lookup: &dyn Lookup) -> bool {
        let Some(ip) = peer.address else { return self.kind == Kind::Local };
        match self.kind {
            Kind::Local => return false,
            Kind::Tls if !peer.encrypted => return false,
            Kind::Plain if peer.encrypted => return false,
            _ => {}
        }
        match &self.address {
            Address::All => true,
            Address::Network(network, mask) => in_network(ip, *network, *mask),
            Address::Name(name) => lookup.is_at(ip, name),
            Address::SameHost => {
                lookup.interfaces().iter().any(|(own, _)| in_network(ip, *own, u128::MAX))
            }
            Address::SameNet => lookup
                .interfaces()
                .iter()
                .any(|(own, prefix)| in_network(ip, *own, mask_of(*prefix))),
        }
    }

    fn takes_database(&self, peer: &Peer<'_>, lookup: &dyn Lookup) -> bool {
        self.databases.iter().any(|token| {
            if peer.replication == Replication::Physical {
                return token.is("replication");
            }
            if token.is("all") {
                return true;
            }
            if token.is("sameuser") {
                return peer.database == peer.user;
            }
            if token.is("samegroup") || token.is("samerole") {
                return lookup.is_member(peer.user, peer.database);
            }
            if token.is("replication") {
                return false;
            }
            match token.regex() {
                Some(expression) => lookup.fits(expression, peer.database),
                None => token.text == peer.database,
            }
        })
    }

    fn takes_role(&self, peer: &Peer<'_>, lookup: &dyn Lookup) -> bool {
        self.roles.iter().any(|token| {
            if let Some(group) = token.text.strip_prefix('+').filter(|_| !token.quoted) {
                return lookup.is_member(peer.user, group);
            }
            match token.regex() {
                Some(expression) => lookup.fits(expression, peer.user),
                None => token.is("all") || token.text == peer.user,
            }
        })
    }
}

/// The rule of a connection.
pub fn find<'a>(rules: &'a [Rule], peer: &Peer<'_>, lookup: &dyn Lookup) -> Option<&'a Rule> {
    rules.iter().find(|rule| {
        rule.takes_address(peer, lookup)
            && rule.takes_database(peer, lookup)
            && rule.takes_role(peer, lookup)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Node;

    impl Lookup for Node {
        fn is_member(&self, role: &str, group: &str) -> bool {
            role == group || (role, group) == ("ana", "staff")
        }
        fn fits(&self, expression: &str, text: &str) -> bool {
            text.starts_with(expression.trim_start_matches('^'))
        }
        fn is_at(&self, _: IpAddr, name: &str) -> bool {
            name == ".example.com"
        }
        fn interfaces(&self) -> Vec<(IpAddr, u8)> {
            vec![("10.0.0.5".parse().unwrap(), 24)]
        }
    }

    const RULES: &str = "
# a comment
hostssl all \"all\" 0.0.0.0/0 reject   # a role whose name is all
hostssl app,\"other db\" ana,+staff 10.0.0.0/8 scram-sha-256
host sameuser /^te 192.168.0.0 255.255.0.0 password
hostssl replication all ::/0 cert \\
  clientname=DN map=m
host samerole all samenet trust
hostnossl db all .example.com ldap ldapserver=s ldapprefix=cn=
";

    fn line(peer: Peer<'_>) -> Option<usize> {
        find(&parse(RULES, "f").unwrap(), &peer, &Node).map(|r| r.line)
    }

    fn peer<'a>(ip: &str, encrypted: bool, user: &'a str, database: &'a str) -> Peer<'a> {
        let address = Some(ip.parse().unwrap());
        Peer { address, encrypted, user, database, replication: Replication::No }
    }

    #[test]
    fn the_first_rule_that_fits_counts() {
        assert_eq!(line(peer("10.9.9.9", true, "all", "app")), Some(3));
        assert_eq!(line(peer("10.9.9.9", true, "ana", "other db")), Some(4));
        assert_eq!(line(peer("::ffff:10.9.9.9", true, "ana", "app")), Some(4));
        assert_eq!(line(peer("10.9.9.9", false, "ana", "app")), None);
        assert_eq!(line(peer("192.168.7.1", false, "test", "test")), Some(5));
        assert_eq!(line(peer("192.168.7.1", false, "test", "x")), None);
        let replication = Replication::Physical;
        assert_eq!(line(Peer { replication, ..peer("::1", true, "bob", "") }), Some(6));
        assert_eq!(line(peer("10.0.0.77", false, "ana", "staff")), Some(8));
        assert_eq!(line(peer("10.0.1.77", false, "ana", "staff")), None);
        assert_eq!(line(peer("8.8.8.8", false, "bob", "db")), Some(9));
        assert_eq!(line(Peer { address: None, ..peer("::1", false, "a", "a") }), None);
    }

    #[test]
    fn the_options_of_a_rule_are_kept() {
        let rules = parse(RULES, "f").unwrap();
        let cert = &rules[3];
        assert_eq!((cert.method, cert.client_cert), (Method::Cert, ClientCert::Full));
        assert_eq!((cert.whole_name, cert.option("map")), (true, Some("m")));
        assert_eq!(rules[5].option("ldapprefix"), Some("cn="));
    }

    #[test]
    fn a_wrong_line_says_what_and_where() {
        let fail = |text: &str| parse(text, "f").unwrap_err();
        let e = fail("\nhosts all all all trust");
        assert_eq!(e.message, "invalid connection type \"hosts\"");
        assert_eq!(e.fields.context, ["line 2 of configuration file \"f\""]);
        for (text, message) in [
            ("host", "end-of-line before database specification"),
            ("host all", "end-of-line before role specification"),
            ("host all all", "end-of-line before IP address specification"),
            ("host all all all", "end-of-line before authentication method"),
            ("host all all 10.0.0.0/33 trust", "invalid CIDR mask in address \"10.0.0.0/33\""),
            ("host all all 10.0.0.0", "end-of-line before netmask specification"),
            ("host all all 10.0.0.0 x trust", "invalid IP mask \"x\""),
            ("host all all ::1 255.0.0.0 trust", "IP address and mask do not match"),
            ("host all all all magic", "invalid authentication method \"magic\""),
            ("host all all all trust map", "authentication option not in name=value format: map"),
            (
                "host all all all cert",
                "cert authentication is only supported on hostssl connections",
            ),
            (
                "host all all all oauth issuer=x",
                "authentication method \"oauth\" requires argument \"scope\" to be set",
            ),
            (
                "host all all all trust map=a",
                "authentication option \"map\" is only valid for authentication methods ident, peer, gssapi, sspi, cert, and oauth",
            ),
        ] {
            assert_eq!(fail(text).message, message, "{text}");
        }
    }
}
