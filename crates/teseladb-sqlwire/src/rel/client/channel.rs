//! Translated from fe-secure-openssl.c and fe-secure-common.c of the client library of the reference (see the NOTICE of
//! teseladb-rel-session): the bytes of a connection, in the clear or encrypted.

use std::rc::Rc;

use teseladb_crypto::HashAlgorithm;
use teseladb_names::rel::ALPN;
use teseladb_tls::{
    CertifiedKey, ClientConfig, Connection, ENTROPY_LEN, Error, Trust, Verify, Version,
};
use teseladb_x509::ext::GeneralName;
use teseladb_x509::{Certificate, Crl, CrlCheck, PrivateKey, SignatureAlgorithm, ip, oid};

use super::options::{Options, SslMode};

const HINT: &str = "Either provide the file, use the system's trusted roots with sslrootcert=system, or change sslmode to disable server certificate verification.";

/// The files the options name.
pub trait Files {
    /// What a file has, or why it cannot be read; `None` when there is no such file.
    fn read(&self, path: &str) -> Option<Result<String, String>>;
    /// Whether others than its owner can read a file of a key.
    fn is_shared(&self, path: &str) -> bool;
    /// The authorities the system trusts.
    fn system_roots(&self) -> Result<Vec<Certificate>, String>;
}

fn identity(o: &Options, files: &dyn Files) -> Result<Option<CertifiedKey>, String> {
    let Some((certificate, key)) = &o.certificate else { return Ok(None) };
    let chain = match files.read(certificate) {
        // The server says whether it can do without one.
        None => return Ok(None),
        Some(text) => {
            text.map_err(|e| format!("could not open certificate file \"{certificate}\": {e}"))?
        }
    };
    let chain =
        Certificate::from_pem_all(&chain).ok().filter(|c| !c.is_empty()).ok_or_else(|| {
            format!("could not read certificate file \"{certificate}\": no start line")
        })?;
    let text = files
        .read(key)
        .ok_or_else(|| format!("certificate present, but not private key file \"{key}\""))?
        .map_err(|e| format!("could not stat private key file \"{key}\": {e}"))?;
    if files.is_shared(key) {
        return Err(format!(
            "private key file \"{key}\" has group or world access; file must have permissions u=rw (0600) or less if owned by the current user, or permissions u=rw,g=r (0640) or less if owned by root"
        ));
    }
    let key = PrivateKey::from_pem(&text, o.key_password.as_deref().map(str::as_bytes))
        .map_err(|e| format!("could not load private key file \"{key}\": {e}"))?;
    Ok(Some(CertifiedKey { chain, key }))
}

/// What the encryption of a connection needs, with the files its options name.
pub fn tls_config(o: &Options, files: &dyn Files) -> Result<Rc<ClientConfig>, String> {
    let roots = match o.root.as_deref() {
        Some("system") => Some(
            files
                .system_roots()
                .map_err(|e| format!("could not load system root certificate paths: {e}"))?,
        ),
        None if o.ssl >= SslMode::VerifyCa => {
            return Err(format!(
                "could not get home directory to locate root certificate file\n{HINT}"
            ));
        }
        None => None,
        Some(path) => match files.read(path) {
            None if o.ssl >= SslMode::VerifyCa => {
                return Err(format!("root certificate file \"{path}\" does not exist\n{HINT}"));
            }
            None => None,
            Some(text) => {
                let fail =
                    |e: &str| format!("could not read root certificate file \"{path}\": {e}");
                let all = Certificate::from_pem_all(&text.map_err(|e| fail(&e))?)
                    .map_err(|e| fail(&e.to_string()))?;
                if all.is_empty() {
                    return Err(fail("no certificate or crl found"));
                }
                Some(all)
            }
        },
    };
    // The authorities are checked in any mode if there are some.
    let verify = if roots.is_some() { Verify::Chain } else { Verify::Nothing };
    // A list that cannot be read is as if it were not given.
    let lists = o.revoked.as_deref().and_then(|p| files.read(p)?.ok());
    let crls = lists.and_then(|t| Crl::from_pem_all(&t).ok()).unwrap_or_default();
    let crl_check = if crls.is_empty() { CrlCheck::None } else { CrlCheck::All };
    let trust = Trust { crls, crl_check, ..Trust::anchors(roots.unwrap_or_default()) };
    let version = |v: u8| if v >= 3 { Version::Tls13 } else { Version::Tls12 };
    Ok(Rc::new(ClientConfig {
        identity: identity(o, files)?,
        verify,
        alpn: vec![ALPN.as_bytes().to_vec()],
        min_version: version(o.versions.0),
        max_version: version(o.versions.1),
        request_ocsp: false,
        ..ClientConfig::new(trust)
    }))
}

/// The bytes that go and come.
#[derive(Default)]
pub(super) struct Channel {
    tls: Option<Box<Connection>>,
    out: Vec<u8>,
    /// Whether the server said that it sends no more.
    ended: bool,
}

/// Whether a name with a wildcard at its start is that of a host; the wildcard is one label.
fn wildcard(pattern: &str, host: &str) -> bool {
    let Some(rest) = pattern.strip_prefix('*').filter(|r| r.starts_with('.')) else {
        return false;
    };
    if rest.len() < 2 || host.len() <= rest.len() {
        return false;
    }
    let start = host.len() - rest.len();
    let tail = host.is_char_boundary(start).then(|| host.split_at(start));
    tail.is_some_and(|(label, tail)| tail.eq_ignore_ascii_case(rest) && !label.contains('.'))
}

/// Whether the certificate of a server is of a host.
fn check_name(leaf: &Certificate, host: &str) -> Result<(), String> {
    let address = ip::parse(host);
    let is = |name: &str| name.eq_ignore_ascii_case(host) || wildcard(name, host);
    let mut names = Vec::new();
    // A name of the same class as that of the host leaves the common name out.
    let mut common = true;
    for name in &leaf.subject_alt_names {
        let (text, found) = match name {
            GeneralName::Dns(name) => {
                common &= address.is_some();
                (name.clone(), is(name))
            }
            GeneralName::Ip(bytes) => {
                common &= address.is_none();
                let text = match <[u8; 16]>::try_from(bytes.as_slice()) {
                    Ok(v6) => core::net::Ipv6Addr::from(v6).to_string(),
                    Err(_) => <[u8; 4]>::try_from(bytes.as_slice())
                        .map(|v4| core::net::Ipv4Addr::from(v4).to_string())
                        .map_err(|_| {
                            format!(
                                "certificate contains IP address with invalid length {}",
                                bytes.len()
                            )
                        })?,
                };
                (text, address.as_ref() == Some(bytes))
            }
            _ => continue,
        };
        if found {
            return Ok(());
        }
        names.push(text);
    }
    if let Some(name) = leaf.subject.values(oid::COMMON_NAME).into_iter().next().filter(|_| common)
    {
        if name.contains('\0') {
            return Err("SSL certificate's name contains embedded null".into());
        }
        if is(&name) {
            return Ok(());
        }
        names.push(name);
    }
    let Some(first) = names.first() else {
        return Err("could not get server's host name from server certificate".into());
    };
    let others = match names.len() - 1 {
        0 => String::new(),
        1 => " (and 1 other name)".into(),
        n => format!(" (and {n} other names)"),
    };
    Err(format!("server certificate for \"{first}\"{others} does not match host name \"{host}\""))
}

fn told(e: &Error) -> String {
    match e {
        Error::Certificate(_) => "SSL error: certificate verify failed".into(),
        Error::Closed => "SSL connection has been closed unexpectedly".into(),
        other => format!("SSL error: {other}"),
    }
}

impl Channel {
    /// Starts the encryption with a host.
    pub(super) fn encrypt(
        &mut self,
        config: &ClientConfig,
        host: Option<&str>,
        now_ms: i64,
        entropy: &[u8; ENTROPY_LEN],
    ) -> Result<(), String> {
        let config = config.clone().into();
        let session = Connection::client(config, host, now_ms, entropy, None);
        self.tls = Some(Box::new(session.map_err(|e| told(&e))?));
        Ok(())
    }

    pub(super) fn is_encrypted(&self) -> bool {
        self.tls.is_some()
    }

    /// Whether the encryption is still being agreed on.
    pub(super) fn is_starting(&self) -> bool {
        self.tls.as_ref().is_some_and(|t| t.is_handshaking())
    }

    /// Whether the certificate of the server is of a host.
    pub(super) fn check_name(&self, host: &str) -> Result<(), String> {
        let leaf = self.tls.as_ref().and_then(|t| t.peer_certificates().first());
        check_name(leaf.ok_or("certificate could not be obtained")?, host)
    }

    /// The protocol agreed on for what goes inside.
    pub(super) fn protocol(&self) -> Option<&[u8]> {
        self.tls.as_ref()?.alpn_protocol()
    }

    /// Whether the server closed it as it should.
    pub(super) fn is_ended(&self) -> bool {
        self.ended
    }

    /// Takes what came, and gives what it says.
    pub(super) fn receive(&mut self, bytes: &[u8]) -> Result<Vec<u8>, String> {
        let Some(tls) = &mut self.tls else { return Ok(bytes.to_vec()) };
        let done = tls.feed(bytes);
        let plain = tls.read();
        self.ended = tls.peer_closed();
        match done {
            Ok(()) => Ok(plain),
            Err(_) if self.ended => Ok(plain),
            Err(e) => Err(told(&e)),
        }
    }

    /// Sends something.
    pub(super) fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
        match &mut self.tls {
            Some(tls) => tls.write(bytes).map_err(|e| told(&e)),
            None => {
                self.out.extend_from_slice(bytes);
                Ok(())
            }
        }
    }

    /// The bytes to put on the wire.
    pub(super) fn output(&mut self) -> Vec<u8> {
        let mut out = std::mem::take(&mut self.out);
        if let Some(tls) = &mut self.tls {
            out.append(&mut tls.take_output());
        }
        out
    }

    /// The hash of the certificate of the server, which the proof of the password is bound to.
    pub(super) fn end_point(&self) -> Option<Vec<u8>> {
        let leaf = self.tls.as_ref()?.peer_certificates().first()?;
        let hash = match leaf.signature_algorithm {
            SignatureAlgorithm::RsaPkcs1(h)
            | SignatureAlgorithm::Ecdsa(h)
            | SignatureAlgorithm::RsaPss { hash: h, .. } => h,
            SignatureAlgorithm::Ed25519 => HashAlgorithm::Sha256,
        };
        let hash = if hash == HashAlgorithm::Sha1 { HashAlgorithm::Sha256 } else { hash };
        Some(hash.hash(leaf.der()).as_ref().to_vec())
    }
}
