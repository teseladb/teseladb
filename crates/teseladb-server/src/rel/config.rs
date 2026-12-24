//! What the port of the relational layer is started with (036 FR-002, FR-012): its addresses, the rules of access and the
//! first password.

use std::net::SocketAddr;
use std::path::PathBuf;

use teseladb_rel_catalog::bootstrap::{BOOTSTRAP_SUPERUSER, Initial};
use teseladb_rel_core::ids::pg_authid;
use teseladb_rel_core::{Datum, SqlError, SqlResult};
use teseladb_sqlwire::rel::hba::{self, Rule};
use teseladb_sqlwire::rel::password::build_secret;

use crate::cli::Password;
use crate::tls_port::TlsPort;

/// The default `--sql-port`.
pub const DEFAULT_PORT: u16 = 5432;

/// The rounds of the secret of a password, as `scram_iterations` has them.
const ITERATIONS: u32 = 4096;
const SALT: usize = 16;

/// The rules when there is no file: a password from everywhere.
const SECURE: &str = "local all all scram-sha-256\nhost all all all scram-sha-256\n\
                      host replication all all scram-sha-256\n";
/// Those of a node without security, which only takes the connections of its own machine.
const INSECURE: &str = "host all all 127.0.0.0/8 trust\nhost all all ::1/128 trust\n\
                        host replication all 127.0.0.0/8 trust\nhost replication all ::1/128 trust\n";

/// Who may come in.
#[derive(Clone, Debug, Default)]
pub struct Access {
    /// `--sql-hba-file`: the rules, which are read again when the settings are.
    pub rules_file: Option<PathBuf>,
    /// Whether the node was started without security (`--insecure`).
    pub insecure: bool,
    /// `--sql-password-file`: its first line is the password the first role gets when the cluster is made.
    pub password_file: Option<PathBuf>,
    /// That password without a file.
    pub password: Option<Password>,
}

impl Access {
    /// The rules, in order.
    ///
    /// # Errors
    ///
    /// The file cannot be read, or a line of it is not a rule.
    pub fn rules(&self) -> Result<Vec<Rule>, String> {
        let (name, text) = self.written().map_err(|(name, e)| format!("{name}: {e}"))?;
        hba::parse(&text, &name).map_err(|e| match e.fields.context.first() {
            Some(context) => format!("{}: {context}", e.message),
            None => format!("{name}: {}", e.message),
        })
    }

    /// The name of the file of the rules and what it says now, or its name and why it cannot be read.
    pub(super) fn written(&self) -> Result<(String, String), (String, std::io::Error)> {
        let Some(path) = &self.rules_file else {
            let text = if self.insecure { INSECURE } else { SECURE };
            return Ok(("the default rules".to_owned(), text.to_owned()));
        };
        let name = path.display().to_string();
        match std::fs::read_to_string(path) {
            Ok(text) => Ok((name, text)),
            Err(e) => Err((name, e)),
        }
    }

    /// Reads the password of the file, if there is one.
    pub(super) fn read_password(&mut self) -> Result<(), String> {
        let Some(path) = &self.password_file else { return Ok(()) };
        let name = path.display();
        let text = std::fs::read_to_string(path).map_err(|e| format!("{name}: {e}"))?;
        match text.lines().next().filter(|line| !line.is_empty()) {
            Some(line) => self.password = Some(line.into()),
            None => return Err(format!("{name}: the password file is empty")),
        }
        Ok(())
    }

    /// Puts the password in the row of the first role of a new cluster.
    pub(super) fn set_first_password(&self, initial: &mut Initial) -> SqlResult<()> {
        let Some(password) = &self.password else { return Ok(()) };
        let secret = build_secret(&password.0, &super::random::<SALT>(), ITERATIONS);
        let rows = initial
            .tables
            .iter_mut()
            .find(|(catalog, _)| *catalog == pg_authid::AUTH_ID_RELATION_ID)
            .ok_or_else(|| SqlError::internal("a new cluster without roles"))?;
        let column = usize::from(pg_authid::ROLPASSWORD.unsigned_abs()) - 1;
        let first = BOOTSTRAP_SUPERUSER;
        for row in &mut rows.1 {
            if row.oid(pg_authid::OID)? == first
                && let Some(value) = row.0.get_mut(column)
            {
                *value = Some(Datum::text(&secret));
            }
        }
        Ok(())
    }
}

/// The port.
#[derive(Clone, Debug)]
pub struct RelPortConfig {
    /// Its addresses: `--sql-bind` with `--sql-port`.
    pub addrs: Vec<SocketAddr>,
    /// The TLS of the port of the drivers; `None` with `--insecure`.
    pub tls: Option<TlsPort>,
    /// Who may come in.
    pub access: Access,
}

#[cfg(test)]
mod tests {
    use teseladb_rel_catalog::bootstrap::initial;
    use teseladb_sqlwire::rel::hba::Method;

    use super::*;

    #[test]
    fn without_a_file_a_password_is_asked_for_unless_the_node_is_insecure() {
        let methods = |access: &Access| -> Vec<Method> {
            access.rules().unwrap().iter().map(|r| r.method).collect()
        };
        assert!(methods(&Access::default()).iter().all(|m| *m == Method::Scram));
        let insecure = Access { insecure: true, ..Access::default() };
        assert!(methods(&insecure).iter().all(|m| *m == Method::Trust));
    }

    #[test]
    fn a_file_that_is_not_there_is_an_error_with_its_name() {
        let access = Access { rules_file: Some("/no/such/rules".into()), ..Access::default() };
        assert!(access.rules().unwrap_err().starts_with("/no/such/rules: "));
    }

    #[test]
    fn the_password_is_the_first_line_of_its_file() {
        let path = std::env::temp_dir().join(format!("rel-password-{}", std::process::id()));
        let mut access = Access { password_file: Some(path.clone()), ..Access::default() };
        std::fs::write(&path, "s3cret\nmore\n").unwrap();
        access.read_password().unwrap();
        assert_eq!(access.password.as_ref().unwrap().0, "s3cret");
        std::fs::write(&path, "\n").unwrap();
        assert!(access.read_password().unwrap_err().ends_with(": the password file is empty"));
        std::fs::remove_file(&path).unwrap();
        assert!(access.read_password().is_err());
    }

    #[test]
    fn the_first_role_gets_the_password() {
        let secret = |access: &Access| {
            let mut initial = initial().unwrap();
            access.set_first_password(&mut initial).unwrap();
            let rows = initial.rows(pg_authid::AUTH_ID_RELATION_ID);
            let first = rows.iter().find(|r| r.oid(pg_authid::OID).unwrap() == BOOTSTRAP_SUPERUSER);
            first.unwrap().get(pg_authid::ROLPASSWORD).map(|p| p.as_str().unwrap().to_owned())
        };
        assert_eq!(secret(&Access::default()), None);
        let access = Access { password: Some("s3cret".into()), ..Access::default() };
        let secret = secret(&access).unwrap();
        assert!(teseladb_sqlwire::rel::password::verify_password("", &secret, "s3cret"));
    }
}
