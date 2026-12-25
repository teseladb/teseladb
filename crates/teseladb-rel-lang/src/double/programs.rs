//! What the shell of the tests has to define functions: the language of the procedures, and the views of the catalogs of
//! functions, conversions, transforms and languages.

use teseladb_rel_catalog::acl::{AclItem, acl_default};
use teseladb_rel_catalog::describe::description;
use teseladb_rel_catalog::forms::*;
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::known::PG_PUBLIC_NAMESPACE;
use teseladb_rel_catalog::lsyscache::format_type_be;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_depend as dep, pg_shdepend as shared, pg_type};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlResult};
use teseladb_rel_nodes::hooks::Settings;
use teseladb_rel_nodes::{
    ACL_CREATE, ACL_USAGE, Node, ObjectType, VariableSetKind, VariableSetStmt,
};

use super::dump::{all, is_new, letter, role_is_first, told};

/// The variables a function sets, as their array in the catalogs.
fn pairs(config: Option<&Datum>) -> SqlResult<Vec<(String, String)>> {
    let layout = ElementLayout::builtin(pg_type::TEXTOID).expect("a layout");
    let Some(config) = config else { return Ok(Vec::new()) };
    let array = Array::from_datum(config, layout)?;
    let pair = |v: &Option<Datum>| -> SqlResult<_> {
        let (name, value) = v.as_ref().expect("a text").as_str()?.split_once('=').expect("a pair");
        Ok((name.to_owned(), value.to_owned()))
    };
    array.values.iter().map(pair).collect()
}

fn config(pairs: &[(String, String)]) -> SqlResult<Option<Datum>> {
    let layout = ElementLayout::builtin(pg_type::TEXTOID).expect("a layout");
    let texts = pairs.iter().map(|(n, v)| Some(Datum::text(format!("{n}={v}")))).collect();
    let array = Array { lower: vec![1], ..Array::vector(pg_type::TEXTOID, texts) };
    (!pairs.is_empty()).then(|| array.to_datum(layout)).transpose()
}

fn value(_: &mut Session, stmt: &VariableSetStmt) -> SqlResult<Option<String>> {
    if stmt.kind != VariableSetKind::VarSetValue {
        return Ok(None);
    }
    let text = |n: &Node| {
        let Node::A_Const(c) = n else { panic!("{n:?}") };
        c.val.as_string().expect("a text").to_owned()
    };
    Ok(Some(stmt.args.iter().map(text).collect::<Vec<_>>().join(", ")))
}

/// The variables of the functions, without looking at their values. There is one level.
pub fn settings() -> Settings {
    Settings {
        value,
        add: |_, before, name, value| {
            let mut all = pairs(before)?;
            match all.iter_mut().find(|(n, _)| n == name) {
                Some(known) => known.1 = value.to_owned(),
                None => all.push((name.to_owned(), value.to_owned())),
            }
            config(&all).map(|c| c.expect("a variable"))
        },
        remove: |_, before, name| {
            let mut all = pairs(before)?;
            all.retain(|(n, _)| n != name);
            config(&all)
        },
        enter: |s, set| {
            let set = pairs(Some(set))?;
            set.iter().for_each(|(name, value)| s.guc.set(name, value));
            s.slot::<Level>().0 = set.into_iter().map(|(name, _)| name).collect();
            Ok(1)
        },
        leave,
        undo: leave,
        ..Settings::default()
    }
}

fn leave(s: &mut Session, level: usize) -> SqlResult<()> {
    assert_eq!(level, 1);
    for name in std::mem::take(&mut s.slot::<Level>().0) {
        s.guc.clear(&name);
    }
    Ok(())
}

/// The names of those a function has set.
#[derive(Default)]
struct Level(Vec<String>);

type Lines = SqlResult<Vec<Vec<String>>>;

fn types(s: &mut Session, of: &[Oid]) -> SqlResult<String> {
    let names: Vec<String> = of.iter().map(|o| format_type_be(s, *o)).collect::<SqlResult<_>>()?;
    Ok(names.join(","))
}

fn function(s: &mut Session, of: Oid) -> SqlResult<String> {
    if !of.is_valid() {
        return Ok("-".to_owned());
    }
    Ok(PgProc::of(&*s.need(CacheId::Procoid, &[of.into()])?)?.proname)
}

fn language(s: &mut Session, of: Oid) -> SqlResult<String> {
    Ok(PgLanguage::of(&*s.need(CacheId::Langoid, &[of.into()])?)?.lanname)
}

fn owner(s: &mut Session, of: Oid) -> SqlResult<String> {
    let name = teseladb_rel_catalog::acl::role_name_opt(s, of)?.unwrap_or_default();
    Ok(if role_is_first(of) { "ref".to_owned() } else { name })
}

/// Lets every role make objects in the schema of the tests.
pub fn open_schema(s: &mut Session) -> SqlResult<()> {
    let row = s.need(CacheId::Namespaceoid, &[PG_PUBLIC_NAMESPACE.into()])?;
    let mut schema = PgNamespace::of(&row)?;
    let mut list = acl_default(ObjectType::ObjectSchema, schema.nspowner)?;
    list.0.push(AclItem {
        grantee: Oid::INVALID,
        grantor: schema.nspowner,
        bits: ACL_USAGE | ACL_CREATE,
    });
    schema.nspacl = Some(list.to_datum()?);
    s.catalog().update(s, PgNamespace::CATALOG, schema.row())?;
    increment(s)
}

/// Of the statements of a function, what they do and the relations they name.
fn statements(tree: &str) -> String {
    let words: Vec<&str> = tree.split(' ').collect();
    let mut out = Vec::new();
    for pair in words.windows(2) {
        let Some(field) = pair[0].strip_prefix(':') else { continue };
        if !["commandType", "isReturn", "relid"].contains(&field) {
            continue;
        }
        let is_known = pair[1].parse().is_ok_and(|n| !is_new(Oid(n))) || field == "isReturn";
        out.push(format!("{field} {}", if is_known { pair[1] } else { "new" }));
    }
    out.join(" ")
}

pub fn functions(s: &mut Session) -> Lines {
    let mut out = Vec::new();
    for p in all::<PgProc>(s)? {
        if !is_new(p.oid) || p.proname.starts_with("plpgsql") {
            continue;
        }
        let modes = p.proargmodes.unwrap_or_default();
        let support =
            if p.prosupport.is_valid() { function(s, p.prosupport)? } else { String::new() };
        let variadic = if p.provariadic.is_valid() { vec![p.provariadic] } else { Vec::new() };
        out.push(vec![
            p.proname,
            if p.pronamespace == PG_PUBLIC_NAMESPACE { "" } else { "temp" }.to_owned(),
            language(s, p.prolang)?,
            p.procost.to_string(),
            p.prorows.to_string(),
            types(s, &variadic)?,
            support,
            letter(p.prokind),
            told(p.prosecdef),
            told(p.proleakproof),
            told(p.proisstrict),
            told(p.proretset),
            letter(p.provolatile),
            letter(p.proparallel),
            p.pronargs.to_string(),
            p.pronargdefaults.to_string(),
            format_type_be(s, p.prorettype)?,
            types(s, &p.proargtypes.0)?,
            types(s, &p.proallargtypes.unwrap_or_default())?,
            modes.into_iter().map(char::from).collect(),
            p.proargnames.unwrap_or_default().join(","),
            p.proargdefaults.unwrap_or_default(),
            types(s, &p.protrftypes.unwrap_or_default())?,
            p.prosrc,
            p.probin.unwrap_or_default(),
            statements(&p.prosqlbody.unwrap_or_default()),
            p.proconfig.unwrap_or_default().join("|"),
            owner(s, p.proowner)?,
        ]);
    }
    Ok(out)
}

/// What these objects depend on, but for the initial ones, and who has them.
pub fn needs(s: &mut Session) -> Lines {
    let own = [PgProc::CATALOG, PgCast::CATALOG, PgTransform::CATALOG, PgLanguage::CATALOG];
    let mut out = Vec::new();
    for row in s.catalog().scan(s, dep::DEPEND_RELATION_ID, &[])? {
        let d = PgDepend::of(&row)?;
        // The schema of the reference was made again, so it is not one of the initial ones there.
        let is_known = !is_new(d.refobjid) && d.refobjid != PG_PUBLIC_NAMESPACE;
        if !own.contains(&d.classid) || d.deptype != b'n' || !is_new(d.objid) || is_known {
            continue;
        }
        let of = ObjectAddress { catalog: d.classid, object: d.objid, sub: d.objsubid };
        let on = ObjectAddress { catalog: d.refclassid, object: d.refobjid, sub: d.refobjsubid };
        let mut text = |of| description(s, of, false).map(Option::unwrap_or_default);
        out.push(vec![text(of)?, text(on)?, letter(d.deptype)]);
    }
    for row in s.catalog().scan(s, shared::SHARED_DEPEND_RELATION_ID, &[])? {
        let d = PgShdepend::of(&row)?;
        if [PgProc::CATALOG, PgLanguage::CATALOG].contains(&d.classid) {
            let of = description(s, ObjectAddress::new(d.classid, d.objid), false)?;
            out.push(vec![of.unwrap_or_default(), owner(s, d.refobjid)?, letter(d.deptype)]);
        }
    }
    Ok(out)
}

pub fn casts(s: &mut Session) -> Lines {
    let mut out = Vec::new();
    for c in all::<PgCast>(s)?.into_iter().filter(|c| is_new(c.oid)) {
        out.push(vec![
            format_type_be(s, c.castsource)?,
            format_type_be(s, c.casttarget)?,
            function(s, c.castfunc)?,
            letter(c.castcontext),
            letter(c.castmethod),
        ]);
    }
    Ok(out)
}

pub fn languages(s: &mut Session) -> Lines {
    let mut out = Vec::new();
    for l in all::<PgLanguage>(s)? {
        if !is_new(l.oid) || l.lanname == "plpgsql" {
            continue;
        }
        out.push(vec![
            l.lanname,
            told(l.lanispl),
            told(l.lanpltrusted),
            function(s, l.lanplcallfoid)?,
            function(s, l.laninline)?,
            function(s, l.lanvalidator)?,
        ]);
    }
    Ok(out)
}

pub fn transforms(s: &mut Session) -> Lines {
    let mut out = Vec::new();
    for t in all::<PgTransform>(s)? {
        out.push(vec![
            format_type_be(s, t.trftype)?,
            language(s, t.trflang)?,
            function(s, t.trffromsql)?,
            function(s, t.trftosql)?,
        ]);
    }
    Ok(out)
}
