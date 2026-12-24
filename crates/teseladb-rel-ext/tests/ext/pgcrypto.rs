//! `pgcrypto`, with the calls of `vectors/pgcrypto.sql`, and what it encrypts read again.

use teseladb_rel_core::ids::pg_type::{RECORDOID, TEXTARRAYOID};
use teseladb_rel_core::{Datum, SqlResult};
use teseladb_rel_ext::pgcrypto::EXTENSION;

use crate::common::{Library, int, text};

/// The name in the library of a function of the scripts.
fn in_library(name: &str, args: usize) -> String {
    match name {
        "gen_salt" if args == 2 => "pg_gen_salt_rounds".to_owned(),
        "gen_random_bytes" => "pg_random_bytes".to_owned(),
        "pgp_key_id" => "pgp_key_id_w".to_owned(),
        "pgp_sym_encrypt" | "pgp_sym_decrypt" | "pgp_pub_encrypt" | "pgp_pub_decrypt" => {
            format!("{name}_text")
        }
        name if name.starts_with("pgp_") => name.to_owned(),
        name => format!("pg_{name}"),
    }
}

/// Whether a function of the scripts gives bytes.
fn gives_bytes(name: &str) -> bool {
    matches!(
        name,
        "digest" | "hmac" | "encrypt" | "decrypt" | "encrypt_iv" | "decrypt_iv" | "dearmor"
    ) || name.ends_with("_bytea")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(text: &str) -> Vec<u8> {
    let Some(digits) = text.strip_prefix("\\x") else { return text.as_bytes().to_vec() };
    digits
        .as_bytes()
        .chunks(2)
        .map(|two| u8::from_str_radix(str::from_utf8(two).unwrap(), 16).unwrap())
        .collect()
}

fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next().unwrap() {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                c => c,
            },
            c => c,
        });
    }
    out
}

fn arg(library: &mut Library, field: &str) -> Datum {
    let (kind, value) = field.split_once(':').unwrap();
    let value = unescape(value);
    match kind {
        "b" => Datum::bytes(from_hex(&value)),
        "t" => Datum::text(&value),
        "i" => value.parse::<i32>().unwrap().into(),
        _ => library.read(TEXTARRAYOID, &value),
    }
}

/// The rows of the headers of a text, as `key|value`.
fn headers(library: &mut Library, args: &[Option<Datum>]) -> SqlResult<Option<Datum>> {
    let rows = library.rows("pgp_armor_headers", args)?;
    if rows.is_empty() {
        return Ok(None);
    }
    let rows = rows.iter().map(|row| {
        let text = library.write(RECORDOID, row.as_ref().unwrap());
        let text = text.trim_start_matches('(').trim_end_matches(')');
        // No value of the vectors has a comma or a quote inside but those that the row adds.
        text.replacen(',', "|", 1).replace('"', "")
    });
    let rows: Vec<String> = rows.collect();
    Ok(Some(Datum::text(rows.join("#"))))
}

fn answer(library: &mut Library, name: &str, fields: &[&str]) -> String {
    let args: Vec<_> = fields.iter().map(|field| Some(arg(library, field))).collect();
    let result = if name == "pgp_armor_headers" {
        headers(library, &args)
    } else {
        library.call(&in_library(name, args.len()), &args, &[])
    };
    match result {
        Ok(None) => "-".to_owned(),
        Ok(Some(value)) if gives_bytes(name) => format!("\\x{}", hex(value.as_bytes().unwrap())),
        Ok(Some(value)) => value.as_str().unwrap().to_owned(),
        Err(error) => format!("{} {}", error.code.as_str(), error.message),
    }
}

#[test]
fn the_functions_answer_as_the_reference() {
    let vectors = String::from_utf8_lossy(include_bytes!("vectors/pgcrypto.tsv"));
    let mut library = Library::new(&EXTENSION);
    let (mut expected, mut wrong, mut count) = (Vec::new(), Vec::new(), 0);
    for line in vectors.lines() {
        if let Some(notice) = line.strip_prefix("NOTICE:  ") {
            expected.push(notice.to_owned());
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        let [name, args @ .., result] = &fields[..] else { panic!("{line}") };
        library.kit.notices.borrow_mut().clear();
        let got = answer(&mut library, name, args);
        let notices: Vec<String> =
            library.kit.notices.borrow().iter().map(|n| n.message.to_string()).collect();
        let result = unescape(result);
        if got != result || notices != expected {
            wrong
                .push(format!("{name} {args:?}\n  {result:?} {expected:?}\n  {got:?} {notices:?}"));
        }
        expected.clear();
        count += 1;
    }
    assert!(count > 1500, "{count}");
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn the_old_digests_are_not_there() {
    // The library of cryptography of the reference has them apart, and it does not load them by itself.
    let mut library = Library::new(&EXTENSION);
    for name in ["md4", "mdc2", "whirlpool"] {
        let error = library.call("pg_digest", &[text("abc"), text(name)], &[]).unwrap_err();
        assert_eq!(error.message, format!("Cannot use \"{name}\": Cipher cannot be initialized"));
    }
}

/// Encrypts and reads the message again, which must not have anything that was not expected.
fn round(library: &mut Library, data: &str, options: &str, expected: &str) {
    let key = || Some(Datum::bytes(b"clave"));
    let made = library.call("pgp_sym_encrypt_text", &[text(data), key(), text(options)], &[]);
    let made = made.unwrap();
    let read = library.call("pgp_sym_decrypt_text", &[made, key(), text(expected)], &[]);
    assert_eq!(read.unwrap().unwrap().as_str().unwrap(), data, "{options}");
    let notices = library.kit.notices.borrow();
    assert!(notices.is_empty(), "{options}: {:?}", notices[0].message);
}

#[test]
fn a_message_says_how_it_was_made() {
    let mut library = Library::new(&EXTENSION);
    let long = "Una línea\n".repeat(5000);
    for data in ["", "x", "Una línea\ny otra", &long] {
        for (options, expected) in [
            (
                "",
                "expect-cipher-algo=aes128,expect-disable-mdc=0,expect-sess-key=0,expect-s2k-mode=3",
            ),
            ("", "expect-s2k-digest-algo=sha1,expect-compress-algo=0,expect-unicode-mode=0"),
            ("cipher-algo=bf", "expect-cipher-algo=bf"),
            ("cipher-algo=3des,disable-mdc=1", "expect-cipher-algo=3des,expect-disable-mdc=1"),
            ("cipher-algo=cast5,s2k-mode=0", "expect-cipher-algo=cast5,expect-s2k-mode=0"),
            ("cipher-algo=aes256,s2k-mode=1", "expect-cipher-algo=aes256,expect-s2k-mode=1"),
            ("s2k-count=5000", "expect-s2k-count=5120"),
            ("s2k-digest-algo=sha512", "expect-s2k-digest-algo=sha512"),
            (
                "sess-key=1,cipher-algo=aes192,s2k-cipher-algo=aes256",
                "expect-sess-key=1,expect-cipher-algo=aes192,expect-s2k-cipher-algo=aes256",
            ),
            ("compress-algo=1", "expect-compress-algo=1"),
            ("compress-algo=2,compress-level=9", "expect-compress-algo=2"),
            ("compress-algo=2,compress-level=0", "expect-compress-algo=0"),
            ("convert-crlf=1,unicode-mode=1", "convert-crlf=1,expect-unicode-mode=1"),
        ] {
            round(&mut library, data, options, expected);
        }
    }
}

/// The vectors of a function with its arguments, whose answer is that of the reference.
fn calls(library: &mut Library, function: &str) -> Vec<Vec<Option<Datum>>> {
    let vectors = String::from_utf8_lossy(include_bytes!("vectors/pgcrypto.tsv"));
    let lines = vectors.lines().map(|line| line.split('\t').collect::<Vec<_>>());
    let of_function = lines.filter(|fields| fields[0] == function);
    of_function
        .map(|f| f[1..f.len() - 1].iter().map(|field| Some(arg(library, field))).collect())
        .collect()
}

#[test]
fn a_message_for_a_key_opens_with_its_secret_part() {
    let mut library = Library::new(&EXTENSION);
    let rings = calls(&mut library, "pgp_key_id");
    // The rings are in the order of the table of the vectors: the public ones first, but for one that has none.
    for (public, secret) in [(0, 6), (1, 7), (5, 11)] {
        let (public, secret) = (rings[public][0].clone(), rings[secret][0].clone());
        for options in ["cipher-algo=aes", "cipher-algo=3des,compress-algo=2", "disable-mdc=1"] {
            let args = [text("Hola"), public.clone(), text(options)];
            let made = library.call("pgp_pub_encrypt_text", &args, &[]).unwrap();
            let id = |library: &mut Library, data| {
                let id = library.call("pgp_key_id_w", &[data], &[]).unwrap().unwrap();
                id.as_str().unwrap().to_owned()
            };
            assert_eq!(id(&mut library, made.clone()), id(&mut library, public.clone()));
            let read = library.call("pgp_pub_decrypt_text", &[made, secret.clone()], &[]);
            assert_eq!(read.unwrap().unwrap().as_str().unwrap(), "Hola", "{options}");
        }
    }
}

#[test]
fn a_salt_made_here_is_good_for_a_password() {
    let mut library = Library::new(&EXTENSION);
    for (name, rounds, start, size) in [
        ("des", 0, "", 2),
        ("xdes", 1001, "_dD..", 9),
        ("md5", 0, "$1$", 11),
        ("bf", 4, "$2a$04$", 29),
        ("sha256crypt", 1000, "$5$rounds=1000$", 31),
        ("SHA512crypt", 1000, "$6$rounds=1000$", 31),
    ] {
        let salt = library.call("pg_gen_salt_rounds", &[text(name), int(rounds)], &[]).unwrap();
        let written = salt.as_ref().unwrap().as_str().unwrap().to_owned();
        assert!(written.starts_with(start) && written.len() == size, "{name}: {written}");
        let kept = library.call("pg_crypt", &[text("password"), salt], &[]).unwrap();
        let again = library.call("pg_crypt", &[text("password"), kept.clone()], &[]).unwrap();
        assert_eq!(again, kept, "{name}");
        let other = library.call("pg_crypt", &[text("Password"), kept.clone()], &[]).unwrap();
        assert_ne!(other, kept, "{name}");
    }
}

#[test]
fn the_passwords_can_be_turned_off() {
    let mut library = Library::new(&EXTENSION);
    for (value, works) in [("on", true), ("fips", true), ("off", false)] {
        library.kit.session.guc.set("pgcrypto.builtin_crypto_enabled", value);
        for (function, args) in
            [("pg_crypt", vec![text("x"), text("NB")]), ("pg_gen_salt", vec![text("nada")])]
        {
            let error = library.call(function, &args, &[]).err().map(|e| e.message);
            let off = error.as_deref() == Some("use of built-in crypto functions is disabled");
            assert_eq!(off, !works, "{function} {value}");
        }
    }
}

#[test]
fn chance_and_the_mode_of_the_library() {
    let mut library = Library::new(&EXTENSION);
    for size in [1, 7, 8, 9, 1024] {
        let made = library.call("pg_random_bytes", &[int(size)], &[]).unwrap().unwrap();
        assert_eq!(made.as_bytes().unwrap().len(), size as usize);
    }
    let one = library.call("pg_random_uuid", &[], &[]).unwrap();
    assert_ne!(one, library.call("pg_random_uuid", &[], &[]).unwrap());
    let fips = library.call("pg_check_fipsmode", &[], &[]).unwrap().unwrap();
    assert!(!fips.as_bool().unwrap());
}
