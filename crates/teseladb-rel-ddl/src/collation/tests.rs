//! The collations against what the reference says.

use teseladb_rel_types::collation::actual_version;

use crate::testing::{fails, kit, rows, run, script::check, told, told_all};

#[test]
fn the_collations_are_those_of_the_reference() {
    let mut kit = kit();
    run(&mut kit.session, "select pg_import_system_collations('pg_catalog'::regnamespace)")
        .unwrap();
    check(&mut kit, include_str!("../testing/data/collation.out"));
}

#[test]
fn the_locales_of_the_provider_are_made_once() {
    let mut kit = kit();
    let s = &mut kit.session;
    let import = "select pg_import_system_collations('pg_catalog'::regnamespace)";
    assert_eq!(rows(s, import).unwrap(), "907\n");
    assert_eq!(rows(s, import).unwrap(), "0\n");
    let comment =
        "select description from pg_description where objoid = '\"en-US-x-icu\"'::regcollation";
    assert_eq!(rows(s, comment).unwrap(), "English (United States)\n");
}

#[test]
fn a_collation_of_another_version_is_told_of_until_it_is_refreshed() {
    let mut kit = kit();
    run(&mut kit.session, "create collation old (provider = icu, locale = 'en', version = 'x')")
        .unwrap();
    let now = actual_version(b'i').unwrap();
    let whole = told_all(&kit).concat();
    let hint = format!(
        "HINT:  Rebuild all objects affected by this collation and run ALTER COLLATION public.old REFRESH VERSION, \
         or build {} with the right library version.",
        teseladb_names::rel::PRODUCT
    );
    assert!(whole.contains(&hint), "{whole}");
    run(&mut kit.session, "alter collation old refresh version").unwrap();
    assert_eq!(told(&kit), [format!("changing version from x to {now}")]);
    run(&mut kit.session, "alter collation old refresh version").unwrap();
    assert_eq!(told(&kit), ["version has not changed"]);
}

#[test]
fn a_locale_of_the_system_has_to_be_of_the_encoding_of_the_database() {
    let mut kit = kit();
    let s = &mut kit.session;
    run(s, "create collation c1 (locale = 'es_ES.UTF-8')").unwrap();
    assert_eq!(
        fails(s, "create collation c2 (locale = 'es_ES.ISO8859-1')"),
        "encoding \"UTF8\" does not match locale \"es_ES.ISO8859-1\"\n\
         DETAIL: The chosen LC_CTYPE setting requires encoding \"LATIN1\"."
    );
}

#[test]
fn a_locale_that_the_system_does_not_have_makes_no_collation() {
    let mut kit = kit();
    let s = &mut kit.session;
    for name in ["en", "es_ES.nope", "xx_YY", "es-ES", "es_ZZ"] {
        assert_eq!(
            fails(s, &format!("create collation c (locale = '{name}')")),
            format!(
                "could not create locale \"{name}\": No such file or directory\n\
                 DETAIL: The operating system could not find any locale data for the locale name \"{name}\"."
            )
        );
    }
    run(s, "create collation c1 (locale = 'es_ES')").unwrap();
    run(s, "create collation c2 (locale = 'zh_CN.UTF-8')").unwrap();
}
