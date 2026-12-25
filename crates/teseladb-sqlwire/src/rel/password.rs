//! Translated from libpq/crypt.c and the secrets of libpq/auth-scram.c of the reference (see the NOTICE of
//! teseladb-rel-session): the password of a role as `pg_authid.rolpassword` keeps it, which is never the password itself.

use teseladb_auth::saslprep::saslprep_of_role;
use teseladb_auth::scram::{Credentials, Mechanism};
use teseladb_crypto::{ct, md5};
use teseladb_names::rel::PRODUCT;
use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, states};
use teseladb_x509::pem::{base64_decode_strict, base64_encode};

/// A secret that no password has, with the work of any other: that of the roles that have none.
pub const NOBODY: &str = "SCRAM-SHA-256$4096:AAAAAAAAAAAAAAAAAAAAAA==$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
/// The bytes of the salt of a new secret.
const SALT_LEN: usize = 16;
/// The bytes of each key of a secret.
const KEY_LEN: usize = 32;
/// The most bytes of a secret.
const MAX_LEN: usize = 512;
const MD5: &str = "md5";
const MD5_LEN: usize = 35;
const DEFAULT_ITERATIONS: i64 = 4_096;

/// How a password is kept (`password_encryption`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasswordType {
    /// As it is, which no role has.
    Plaintext,
    /// The digest of the password and the name of the role.
    Md5,
    /// The secret of SCRAM.
    ScramSha256,
}

impl PasswordType {
    /// That of a value of `password_encryption`.
    #[must_use]
    pub fn of_setting(value: &str) -> PasswordType {
        if value.eq_ignore_ascii_case(MD5) { PasswordType::Md5 } else { PasswordType::ScramSha256 }
    }
}

/// How something given as a password is kept (`get_password_type`).
#[must_use]
pub fn password_type(secret: &str) -> PasswordType {
    let is_hex = |rest: &str| rest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if secret.len() == MD5_LEN && secret.strip_prefix(MD5).is_some_and(is_hex) {
        PasswordType::Md5
    } else if parse_secret(secret).is_some() {
        PasswordType::ScramSha256
    } else {
        PasswordType::Plaintext
    }
}

/// What the catalog keeps of the password of a role (`encrypt_password`). One that comes already as a secret stays as it is.
///
/// # Errors
///
/// The secret is too long, or `target` is the password itself.
pub fn encrypt_password(
    s: &mut Session,
    target: PasswordType,
    role: &str,
    password: &str,
) -> SqlResult<String> {
    let secret = match (password_type(password), target) {
        (PasswordType::Md5 | PasswordType::ScramSha256, _) => password.to_owned(),
        (_, PasswordType::Md5) => md5_secret(role, password),
        (_, PasswordType::ScramSha256) => {
            let iterations = s.guc.int("scram_iterations", DEFAULT_ITERATIONS);
            let env = s.env();
            let mut salt = [0; SALT_LEN];
            salt.chunks_mut(8).for_each(|part| part.copy_from_slice(&env.random().to_le_bytes()));
            build_secret(password, &salt, u32::try_from(iterations).unwrap_or(u32::MAX))
        }
        (_, PasswordType::Plaintext) => {
            return Err(SqlError::internal("cannot encrypt password with 'plaintext'"));
        }
    };
    if secret.len() > MAX_LEN {
        let text = "encrypted password is too long";
        return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, text)
            .detail(format!("Encrypted passwords must be no longer than {MAX_LEN} bytes.")));
    }
    if password_type(&secret) == PasswordType::Md5 && s.guc.on("md5_password_warnings", true) {
        let text = "setting an MD5-encrypted password";
        let warning =
            SqlError::message(Severity::Warning, states::WARNING_DEPRECATED_FEATURE, text);
        s.notice(warning.detail(deprecated()).hint(format!(
            "Refer to the {PRODUCT} documentation for details about migrating to another password type."
        )));
    }
    Ok(secret)
}

/// What is said of a digest that is no longer safe.
#[must_use]
pub fn deprecated() -> String {
    format!(
        "MD5 password support is deprecated and will be removed in a future release of {PRODUCT}."
    )
}

/// Whether a password is that of the secret of a role (`plain_crypt_verify`).
#[must_use]
pub fn verify_password(role: &str, secret: &str, password: &str) -> bool {
    match password_type(secret) {
        PasswordType::Md5 => ct::ct_eq(md5_secret(role, password).as_bytes(), secret.as_bytes()),
        PasswordType::ScramSha256 => parse_secret(secret).is_some_and(|kept| {
            let mech = Mechanism::ScramSha256;
            let given = Credentials::derive(mech, &prepared(password), &kept.salt, kept.iterations);
            ct::ct_eq(&given.server_key, &kept.server_key)
        }),
        PasswordType::Plaintext => false,
    }
}

/// Whether the answer to a challenge is that of the secret of a role (`md5_crypt_verify`).
#[must_use]
pub fn verify_challenge(secret: &str, answer: &[u8], salt: [u8; 4]) -> bool {
    let kept = secret.strip_prefix(MD5).filter(|_| password_type(secret) == PasswordType::Md5);
    kept.is_some_and(|kept| ct::ct_eq(digest(&[kept.as_bytes(), &salt]).as_bytes(), answer))
}

fn md5_secret(role: &str, password: &str) -> String {
    digest(&[password.as_bytes(), role.as_bytes()])
}

fn digest(of: &[&[u8]]) -> String {
    let hex: String = md5(&of.concat()).iter().map(|b| format!("{b:02x}")).collect();
    MD5.to_owned() + &hex
}

/// The parts of a secret of SCRAM.
#[must_use]
pub fn parse_secret(secret: &str) -> Option<Credentials> {
    let rest = secret.strip_prefix("SCRAM-SHA-256$")?;
    let (iterations, rest) = rest.split_once(':')?;
    let (salt, keys) = rest.split_once('$')?;
    let (stored, server) = keys.split_once(':')?;
    let key =
        |text: &str| base64_decode_strict(text.as_bytes()).ok().filter(|k| k.len() == KEY_LEN);
    Some(Credentials {
        iterations: iterations.parse().ok()?,
        salt: base64_decode_strict(salt.as_bytes()).ok()?,
        stored_key: key(stored)?,
        server_key: key(server)?,
    })
}

/// The secret of a password.
#[must_use]
pub fn build_secret(password: &str, salt: &[u8], iterations: u32) -> String {
    let c = Credentials::derive(Mechanism::ScramSha256, &prepared(password), salt, iterations);
    let [salt, stored, server] = [&c.salt, &c.stored_key, &c.server_key].map(|b| base64_encode(b));
    format!("SCRAM-SHA-256${iterations}:{salt}${stored}:{server}")
}

/// The normal form of a password. One that has none, or that would be empty, is used as it is.
pub(super) fn prepared(password: &str) -> Vec<u8> {
    saslprep_of_role(password)
        .ok()
        .filter(|p| !p.is_empty())
        .map_or_else(|| password.as_bytes().to_vec(), String::into_bytes)
}

#[cfg(test)]
mod tests {
    use teseladb_rel_testkit::Kit;

    use super::*;

    // The secrets are those that the reference made.
    const OF_MD5: &str = "md5d2101fda77b5d8d32d7ebea461ddb358";

    #[test]
    fn a_secret_is_written_as_the_catalog_keeps_it() {
        // The example of RFC 7677 with its password `pencil`.
        let salt = base64_decode_strict(b"W22ZaJ0SNY7soEsUEjb6gQ==").unwrap();
        let secret = build_secret("pencil", &salt, 4096);
        assert_eq!(
            secret,
            "SCRAM-SHA-256$4096:W22ZaJ0SNY7soEsUEjb6gQ==$WG5d8oPm3OtcPnkdi4Uo7BkeZkBFzpcXkuLmtbsT4qY=:wfPLwcE6nTWhTAmQ7tl2KeoiWGPlZqQxSrmfPwDl2dU="
        );
        assert!(verify_password("any", &secret, "pencil"));
        assert!(!verify_password("any", &secret, "pen"));
    }

    #[test]
    fn a_secret_is_told_from_a_password() {
        let scram = build_secret("pencil", b"0123456789abcdef", 4_096);
        assert_eq!(password_type(&scram), PasswordType::ScramSha256);
        assert_eq!(password_type(OF_MD5), PasswordType::Md5);
        for other in ["", "md5", "md5D2101fda77b5d8d32d7ebea461ddb358", "SCRAM-SHA-256$1:a$b:c"] {
            assert_eq!(password_type(other), PasswordType::Plaintext, "{other}");
        }
    }

    #[test]
    fn a_password_is_kept_as_the_setting_says() {
        let mut kit = Kit::with_catalogs(&[], Vec::new(), |services| services);
        let s = &mut kit.session;
        let md5 = encrypt_password(s, PasswordType::of_setting("md5"), "lane36r", "pencil");
        assert_eq!(md5.as_deref(), Ok(OF_MD5));
        let scram = PasswordType::of_setting("scram-sha-256");
        let secret = encrypt_password(s, scram, "lane36r", "pencil").unwrap();
        assert!(secret.starts_with("SCRAM-SHA-256$4096:"));
        assert!(verify_password("lane36r", &secret, "pencil"));
        // What is already a secret stays, whatever the setting says.
        assert_eq!(encrypt_password(s, scram, "other", OF_MD5).as_deref(), Ok(OF_MD5));
        assert_eq!(encrypt_password(s, PasswordType::Md5, "other", &secret), Ok(secret));
        let long = build_secret("pencil", &[1; 400], 1);
        let e = encrypt_password(s, scram, "other", &long).unwrap_err();
        assert_eq!(e.message, "encrypted password is too long");
        assert_eq!(e.code, states::PROGRAM_LIMIT_EXCEEDED);
        let told = kit.notices.borrow();
        assert_eq!(told.len(), 2, "one for each digest that was kept");
        assert_eq!(told[0].message, "setting an MD5-encrypted password");
    }

    #[test]
    fn only_the_password_of_a_secret_is_good() {
        assert!(verify_password("lane36r", OF_MD5, "pencil"));
        assert!(
            !verify_password("other", OF_MD5, "pencil") && !verify_password("lane36r", OF_MD5, "")
        );
        assert!(!verify_password("lane36r", "pencil", "pencil"));
        let salt = [1, 2, 3, 4];
        let answer = digest(&[&OF_MD5.as_bytes()[3..], &salt]);
        assert!(verify_challenge(OF_MD5, answer.as_bytes(), salt));
        assert!(!verify_challenge(OF_MD5, answer.as_bytes(), [0; 4]));
    }

    #[test]
    fn a_password_without_a_normal_form_is_used_as_it_is() {
        assert_eq!(prepared("I\u{ad}X"), b"IX");
        assert_eq!(prepared("\u{2168}"), b"IX");
        // Not in the Unicode of the profile, a mark that is not allowed, and nothing left.
        for as_is in ["\u{2168}\u{1f923}", "e\u{340}", "\u{ad}", "\u{7}", "pass\u{2c7c}"] {
            assert_eq!(prepared(as_is), as_is.as_bytes());
        }
        // Between two letters, and one that its normal form writes from right to left with a mark at the end.
        assert_eq!(prepared("a\u{200b}b"), b"a b");
        assert_eq!(prepared("\u{fb1d}"), "\u{5d9}\u{5b4}".as_bytes());
    }
}
