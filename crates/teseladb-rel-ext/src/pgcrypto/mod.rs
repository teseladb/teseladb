//! `pgcrypto`: digests, passwords, ciphers and messages of `OpenPGP`. Translated from contrib/pgcrypto/pgcrypto.c of the
//! reference (see NOTICE).

mod blowfish;
mod blowfish_tables;
mod cast5;
mod cast5_tables;
mod cipher;
mod crypt;
mod digest;
mod error;
mod number;
mod pgp;

use teseladb_rel_core::functions::F_GEN_RANDOM_UUID;
use teseladb_rel_core::services::Env;
use teseladb_rel_core::{
    Datum, Extension, FnCall, Oid, PgFn, Session, Setting, SettingKind, SqlError, SqlResult, states,
};
use teseladb_rel_parse::lexer::downcase_truncate;

use cipher::Combo;
use digest::Algorithm;
use error::{Px, PxResult};
use pgp::sql;

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "pgcrypto",
    control: include_str!("../../sql/pgcrypto/pgcrypto.control"),
    scripts: &[
        ("1.3", include_str!("../../sql/pgcrypto/pgcrypto--1.3.sql")),
        ("1.0--1.1", include_str!("../../sql/pgcrypto/pgcrypto--1.0--1.1.sql")),
        ("1.1--1.2", include_str!("../../sql/pgcrypto/pgcrypto--1.1--1.2.sql")),
        ("1.2--1.3", include_str!("../../sql/pgcrypto/pgcrypto--1.2--1.3.sql")),
        ("1.3--1.4", include_str!("../../sql/pgcrypto/pgcrypto--1.3--1.4.sql")),
    ],
    library: "pgcrypto",
    functions: FUNCTIONS,
    settings: &[Setting {
        name: BUILTIN,
        short: "Sets if builtin crypto functions are enabled.",
        long: Some(
            "\"on\" enables builtin crypto, \"off\" unconditionally disables and \"fips\" will disable builtin crypto if OpenSSL is in FIPS mode",
        ),
        kind: SettingKind::Enum { default: "on", values: &["on", OFF, "fips"] },
        context: "superuser",
    }],
};

/// The setting that says whether the passwords can be used, whose digests are not of the standards.
const BUILTIN: &str = "pgcrypto.builtin_crypto_enabled";
const OFF: &str = "off";

const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_digest", |s, c| {
        let algorithm = find(s, c.arg_str(1)?, Algorithm::find)?;
        Ok(Some(Datum::bytes(algorithm.digest(c.arg_bytes(0)?).as_ref())))
    }),
    ("pg_hmac", |s, c| {
        let algorithm = find(s, c.arg_str(2)?, Algorithm::find)?;
        Ok(Some(Datum::bytes(algorithm.hmac(c.arg_bytes(1)?, c.arg_bytes(0)?).as_ref())))
    }),
    ("pg_encrypt", |s, c| by_cipher(s, c, "encrypt", Combo::encrypt)),
    ("pg_decrypt", |s, c| by_cipher(s, c, "decrypt", Combo::decrypt)),
    ("pg_encrypt_iv", |s, c| by_cipher(s, c, "encrypt_iv", Combo::encrypt)),
    ("pg_decrypt_iv", |s, c| by_cipher(s, c, "decrypt_iv", Combo::decrypt)),
    ("pg_crypt", |s, c| {
        check_builtin(s)?;
        let kept = crypt::crypt(s, c.arg_bytes(0)?, c.arg_bytes(1)?)?;
        let kept = kept.ok_or_else(|| {
            let state = states::EXTERNAL_ROUTINE_INVOCATION_EXCEPTION;
            SqlError::new(state, "crypt(3) returned NULL")
        })?;
        Ok(Some(Datum::bytes(&kept)))
    }),
    ("pg_gen_salt", |s, c| gen_salt(s, c.arg_str(0)?, 0)),
    ("pg_gen_salt_rounds", |s, c| gen_salt(s, c.arg_str(0)?, c.arg_i32(1)?)),
    ("pg_random_bytes", |s, c| {
        let size = c.arg_i32(0)?;
        if !(1..=1024).contains(&size) {
            let state = states::EXTERNAL_ROUTINE_INVOCATION_EXCEPTION;
            return Err(SqlError::new(state, "Length not in range"));
        }
        Ok(Some(Datum::bytes(random_bytes(&*s.env(), size as usize))))
    }),
    ("pg_random_uuid", |s, _| s.call(F_GEN_RANDOM_UUID, Oid(0), &[])),
    // The library of the reference has a mode with only what a standard approves, which this one does not.
    ("pg_check_fipsmode", |_, _| Ok(Some(false.into()))),
    ("pgp_sym_encrypt_bytea", sql::SYM_ENCRYPT_BYTEA),
    ("pgp_sym_encrypt_text", sql::SYM_ENCRYPT_TEXT),
    ("pgp_sym_decrypt_bytea", sql::SYM_DECRYPT_BYTEA),
    ("pgp_sym_decrypt_text", sql::SYM_DECRYPT_TEXT),
    ("pgp_pub_encrypt_bytea", sql::PUB_ENCRYPT_BYTEA),
    ("pgp_pub_encrypt_text", sql::PUB_ENCRYPT_TEXT),
    ("pgp_pub_decrypt_bytea", sql::PUB_DECRYPT_BYTEA),
    ("pgp_pub_decrypt_text", sql::PUB_DECRYPT_TEXT),
    ("pgp_key_id_w", sql::key_id),
    ("pg_armor", sql::armor),
    ("pg_dearmor", sql::dearmor),
    ("pgp_armor_headers", sql::armor_headers),
];

/// Bytes by chance, good for keys.
fn random_bytes(env: &dyn Env, size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(size + 8);
    while out.len() < size {
        out.extend(env.random().to_le_bytes());
    }
    out.resize(size, 0);
    out
}

/// What a name means, in any case.
fn find<T>(s: &Session, name: &str, among: fn(&str) -> PxResult<T>) -> SqlResult<T> {
    let name = downcase_truncate(s, name);
    among(&name).map_err(|error| match error {
        Px::NoSize => SqlError::internal(error.message()),
        _ => {
            let message = format!("Cannot use \"{name}\": {}", error.message());
            SqlError::new(states::INVALID_PARAMETER_VALUE, message)
        }
    })
}

type Work = fn(Combo, &[u8], &[u8], &[u8]) -> PxResult<Vec<u8>>;

/// Encrypts or decrypts data with a key, perhaps something that changes the first block, and the name of a cipher.
fn by_cipher(s: &Session, c: &FnCall<'_>, what: &str, work: Work) -> SqlResult<Option<Datum>> {
    let last = c.args.len() - 1;
    let combo = find(s, c.arg_str(last)?, Combo::find)?;
    let iv = if last == 3 { c.arg_bytes(2)? } else { &[] };
    let done = work(combo, c.arg_bytes(1)?, iv, c.arg_bytes(0)?).map_err(|error| {
        let message = format!("{what} error: {}", error.message());
        SqlError::new(states::EXTERNAL_ROUTINE_INVOCATION_EXCEPTION, message)
    })?;
    Ok(Some(Datum::bytes(&done)))
}

fn check_builtin(s: &Session) -> SqlResult<()> {
    if s.guc.get(BUILTIN) == Some(OFF) {
        return Err(SqlError::internal("use of built-in crypto functions is disabled"));
    }
    Ok(())
}

fn gen_salt(s: &Session, name: &str, rounds: i32) -> SqlResult<Option<Datum>> {
    check_builtin(s)?;
    let mut random = [0; 16];
    random.copy_from_slice(&random_bytes(&*s.env(), 16));
    let salt = crypt::gen_salt(name, rounds, random).map_err(|error| {
        let message = format!("gen_salt: {}", error.message());
        SqlError::new(states::INVALID_PARAMETER_VALUE, message)
    })?;
    Ok(Some(Datum::bytes(&salt)))
}
