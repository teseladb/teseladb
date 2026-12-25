//! What every port of a node shares (039 FR-004): who may come in, with which certificate, how many at once and where it is
//! noted. It belongs to the node and not to one of its ports, so a port can go without taking it along.

use std::sync::Arc;

use crate::certs::Certificates;
use crate::diag::ProcessConfig;
use crate::tls_port::TlsPort;

/// Most open connections of a node when `--maxConns` does not say.
pub const DEFAULT_MAX_CONNECTIONS: usize = 1_000_000;

/// What the ports of a node share.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceConfig {
    /// Most open connections, those of every port counted together (`--maxConns`).
    pub max_connections: usize,
    /// The command line and data directory the diagnostic commands report.
    pub process: ProcessConfig,
    /// TLS on the ports (`--tlsMode` and the certificate options, 013).
    pub tls: TlsPort,
    /// Clients authenticate before anything else (a node started without `--insecure`, 013).
    pub auth: bool,
    /// What the rotation of the certificates loads again (013 FR-006); `None` on a node without a PKI.
    pub certificates: Option<Arc<Certificates>>,
    /// The audit log (013 FR-016).
    pub audit: Option<crate::audit_log::AuditLog>,
    /// The LDAP server of the logins with a plain password (013 FR-025).
    pub ldap: Option<crate::ldap_client::SharedLdap>,
    /// The STS of the logins with an identity of AWS (013 FR-025).
    pub sts: Option<Arc<crate::sts_client::Sts>>,
    /// The identity providers of the logins with OIDC (013 FR-025).
    pub oidc: Option<Arc<crate::oidc_client::Oidc>>,
    /// The keytab of the GSSAPI logins (013 FR-025).
    pub kerberos: Option<Arc<Vec<teseladb_auth::kerberos::ServiceKey>>>,
    /// The mechanisms a client may log in with; empty, the default ones.
    pub mechanisms: Vec<teseladb_auth::sasl::SaslMechanism>,
    /// The rings the keys of the embedding providers are sealed with (026 FR-063); `None`: the node seals none.
    pub provider_keys: Option<crate::embed_providers::ProviderRings>,
    /// Whether the values of the clients stay out of the node's log from its start (`--redactClientLogData`, 013 FR-027).
    pub redact_client_log_data: bool,
}

impl Default for ServiceConfig {
    fn default() -> ServiceConfig {
        ServiceConfig {
            max_connections: DEFAULT_MAX_CONNECTIONS,
            process: ProcessConfig::default(),
            tls: TlsPort::default(),
            auth: false,
            certificates: None,
            audit: None,
            ldap: None,
            sts: None,
            oidc: None,
            kerberos: None,
            mechanisms: Vec::new(),
            provider_keys: None,
            redact_client_log_data: false,
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_node_without_options_lets_everyone_in_and_seals_nothing() {
        let c = ServiceConfig::default();
        assert_eq!(c.max_connections, DEFAULT_MAX_CONNECTIONS);
        assert!(!c.auth && c.certificates.is_none() && c.audit.is_none());
        assert!(c.mechanisms.is_empty() && c.provider_keys.is_none());
    }
}
