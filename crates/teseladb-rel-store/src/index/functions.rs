//! The functions a client calls on its indexes, translated from access/gin/ginfast.c and access/gist/gistutil.c of the
//! reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::acl::owner_check;
use teseladb_rel_core::ids::{pg_am, pg_class};
use teseladb_rel_core::{
    Datum, FnCall, FnTable, Oid, Relation, Session, SqlError, SqlResult, states,
};
use teseladb_rel_nodes::CompareType;

/// An index of an access method, which belongs to who asks. The method comes with what it is called.
pub fn owned(s: &mut Session, oid: Oid, (method, what): (Oid, &str)) -> SqlResult<Rc<Relation>> {
    let catalog = s.catalog();
    let rel = catalog.relation(s, oid)?.ok_or_else(|| {
        SqlError::new(states::UNDEFINED_TABLE, format!("could not open relation with OID {oid}"))
    })?;
    let wrong = |what: &str| {
        let message = format!("\"{}\" is not {what}", rel.name);
        Err(SqlError::new(states::WRONG_OBJECT_TYPE, message))
    };
    if !matches!(rel.kind, pg_class::RELKIND_INDEX | pg_class::RELKIND_PARTITIONED_INDEX) {
        return wrong("an index");
    }
    let has = rel.index.as_ref().map(|i| i.method);
    if rel.kind != pg_class::RELKIND_INDEX || has != Some(method) {
        return wrong(what);
    }
    let user = s.user;
    if !owner_check(s, pg_class::RELATION_RELATION_ID, oid, user)? {
        let message = format!("must be owner of index {}", rel.name);
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
    }
    Ok(rel)
}

/// `gin_clean_pending_list`: the entries go to their place when they are written, so none waits.
fn gin_clean_pending_list(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    owned(s, c.arg_oid(0)?, (pg_am::GIN_AM_OID, "a GIN index"))?;
    Ok(Some(0i64.into()))
}

/// `gist_translate_cmptype_common`: the strategy the common classes give a comparison; 0 for none.
fn gist_translate_cmptype(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    const STRATEGIES: [(CompareType, i16); 7] = [
        (CompareType::CompareEq, 18),
        (CompareType::CompareLt, 20),
        (CompareType::CompareLe, 21),
        (CompareType::CompareGt, 22),
        (CompareType::CompareGe, 23),
        (CompareType::CompareOverlap, 3),
        (CompareType::CompareContainedBy, 8),
    ];
    let asked = c.arg_i32(0)?;
    let found = STRATEGIES.iter().find(|(compare, _)| *compare as i32 == asked);
    Ok(Some(found.map_or(0, |(_, strategy)| *strategy).into()))
}

/// Registers the functions.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("gin_clean_pending_list", gin_clean_pending_list),
        ("gist_translate_cmptype_common", gist_translate_cmptype),
    ]);
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::functions as f;
    use teseladb_rel_core::ids::pg_type::INT4OID;

    use super::*;
    use crate::kv::memory::MemoryKv;
    use crate::testing::Db;

    #[test]
    fn nothing_waits_in_an_index_and_only_its_owner_asks() {
        let mut functions = FnTable::default();
        crate::register(&mut functions);
        let mut db = Db::with(&MemoryKv::new(), functions);
        let t = db.table(&[("id", INT4OID)], &["id"]);
        let index = db.kit.index(t, "i", &[1], false);
        let s = &mut db.kit.session;
        let call = |s: &mut Session, function, with: Datum| {
            let done = s.call(function, Oid::INVALID, &[Some(with)]);
            done.map_err(|e| e.message.to_string())
        };
        let clean = f::F_GIN_CLEAN_PENDING_LIST;
        let refused = |what: &str| Err(what.to_string());
        assert_eq!(call(s, clean, t.into()), refused("\"t\" is not an index"));
        assert_eq!(call(s, clean, index.into()), refused("\"i\" is not a GIN index"));
        let missing = refused("could not open relation with OID 9");
        assert_eq!(call(s, clean, Oid(9).into()), missing);
        let translate = f::F_GIST_TRANSLATE_CMPTYPE_COMMON;
        let strategies = [0, 20, 21, 18, 23, 22, 0, 3, 8, 0i16];
        for (compare, strategy) in strategies.into_iter().enumerate() {
            let found = call(s, translate, (compare as i32).into());
            assert_eq!(found, Ok(Some(strategy.into())), "{compare}");
        }
        let method = [(pg_class::RELAM, pg_am::GIN_AM_OID.into())];
        db.change(pg_class::RELATION_RELATION_ID, index, &method);
        db.name_database();
        let s = &mut db.kit.session;
        assert_eq!(call(s, clean, index.into()), Ok(Some(0i64.into())));
        s.user = Oid(16_999);
        let refused = call(s, clean, index.into());
        assert_eq!(refused, Err("must be owner of index i".to_string()));
    }
}
