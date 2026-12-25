//! The credentials of the HTTP scheme `Basic` (RFC 7617).

use teseladb_http::http1::Request;

/// A credential of the scheme that does not decode to `user:password` in UTF-8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Damaged;

/// The user and the password of `authorization: Basic <base64 of user:password>`; `None` when the field is not of that
/// scheme.
///
/// # Errors
///
/// [`Damaged`] for a field of the scheme that does not decode, or names no user.
pub(crate) fn basic_credentials(request: &Request) -> Option<Result<(String, String), Damaged>> {
    let value = teseladb_rest::api::header(request, "authorization")?;
    let (scheme, encoded) = value.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = teseladb_x509::pem::base64_decode_strict(encoded.trim().as_bytes())
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok());
    let Some(text) = decoded else { return Some(Err(Damaged)) };
    match text.split_once(':') {
        Some((user, password)) if !user.is_empty() => {
            Some(Ok((user.to_owned(), password.to_owned())))
        }
        _ => Some(Err(Damaged)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_authorization(value: &str) -> Request {
        Request::new("POST", "/v1/sql").header("authorization", value)
    }

    /// The password may hold `:`, the scheme is read in any case, and anything else is no Basic credential or a damaged
    /// one.
    #[test]
    fn a_user_and_a_password_of_basic() {
        let encoded = teseladb_x509::pem::base64_encode(b"ana:pa:ss");
        let ana = Some(Ok(("ana".to_owned(), "pa:ss".to_owned())));
        assert_eq!(basic_credentials(&with_authorization(&format!("Basic {encoded}"))), ana);
        assert_eq!(basic_credentials(&with_authorization(&format!("basic {encoded}"))), ana);
        assert!(basic_credentials(&with_authorization("Bearer tdb_x")).is_none());
        assert!(basic_credentials(&Request::new("POST", "/")).is_none());
        // Not base64; "nocolon"; ":pw" with no user.
        for damaged in ["Basic !!!", "Basic bm9jb2xvbg==", "Basic OnB3"] {
            assert_eq!(basic_credentials(&with_authorization(damaged)), Some(Err(Damaged)));
        }
    }
}
