//! What the handlers of access/{nbtree,hash,gist,gin,spgist,brin} of the reference (see NOTICE) say of their access methods:
//! `GetIndexAmRoutine`, without the functions, which are of the store.

use teseladb_rel_core::ids::pg_am;
use teseladb_rel_core::ids::pg_type::INT4OID;
use teseladb_rel_core::index_method::{ExtensionMethod, extension_method};
use teseladb_rel_core::{CacheId, Oid, Session, SqlResult};

use crate::forms::{Form, PgAm, PgClass};
use crate::lsyscache::get_function;

/// What the indexes of an access method can do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexMethod {
    /// `amcanorder`: its entries have an order, and `ASC`, `DESC` and `NULLS` mean something.
    pub ordered: bool,
    /// `amcanunique`: it can have only one entry of each.
    pub unique: bool,
    /// `amcanmulticol`: its key can have several columns.
    pub several_columns: bool,
    /// `amoptionalkey`: it can be read without a condition on its first column.
    pub optional_key: bool,
    /// `amclusterable`: a table can be ordered by it.
    pub clusterable: bool,
    /// `amcaninclude`: it can have columns that are not of the key.
    pub include: bool,
    /// `amgettuple`: it gives its rows one by one.
    pub one_by_one: bool,
    /// `amsummarizing`: its entries are of groups of rows.
    pub summarizing: bool,
    /// `amkeytype`: the type of its entries, or 0 when it is that of the column.
    pub key_type: Oid,
    /// `amoptsprocnum`: the number of the support function that reads the options of a class, or 0.
    pub options_function: i16,
    /// `amstrategies`: how many operators a class can have, or 0 when the class says it.
    pub strategies: i16,
    /// `amsupport`: how many support functions.
    pub support: i16,
    /// `amcanorderbyop`: an operator can say how near a row is.
    pub orders_by_operator: bool,
    /// `amcanbackward`: a scan can go back over the rows it gave.
    pub backward: bool,
    /// `amcanhash`: its entries are found by their hash.
    pub hashes: bool,
    /// `amstorage`: the type of its entries can be other than that of the column.
    pub storage: bool,
    /// `amadjustmembers`.
    pub members: Members,
}

/// What says whether a member of a family is a part of a class.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Members {
    /// The command that adds it.
    #[default]
    Command,
    /// Its types.
    Types,
    /// Whether a class can be without that support function of GiST.
    Gist,
    /// The same, of SP-GiST.
    Spgist,
    /// The same, of GIN.
    Gin,
}

const NONE: IndexMethod = IndexMethod {
    ordered: false,
    unique: false,
    several_columns: false,
    optional_key: true,
    clusterable: false,
    include: false,
    one_by_one: false,
    summarizing: false,
    key_type: Oid::INVALID,
    options_function: 0,
    strategies: 0,
    support: 0,
    orders_by_operator: false,
    backward: false,
    hashes: false,
    storage: false,
    members: Members::Command,
};

/// The method of the initial catalogs with the handler of an access method: the method itself or, for one that a client made
/// (`CREATE ACCESS METHOD`), the one it is another name of. `None` for the method of an extension.
pub fn builtin_method(s: &mut Session, method: Oid) -> SqlResult<Option<Oid>> {
    const BUILTIN: [(Oid, &str); 6] = [
        (pg_am::BTREE_AM_OID, "bthandler"),
        (pg_am::HASH_AM_OID, "hashhandler"),
        (pg_am::GIST_AM_OID, "gisthandler"),
        (pg_am::GIN_AM_OID, "ginhandler"),
        (pg_am::SPGIST_AM_OID, "spghandler"),
        (pg_am::BRIN_AM_OID, "brinhandler"),
    ];
    if BUILTIN.iter().any(|(oid, _)| *oid == method) {
        return Ok(Some(method));
    }
    let row = s.need(CacheId::Amoid, &[method.into()])?;
    let source = get_function(s, PgAm::of(&row)?.amhandler)?.prosrc;
    Ok(BUILTIN.iter().find(|(_, handler)| *handler == source).map(|(oid, _)| *oid))
}

/// The method a handler makes (`pg_am.amhandler`).
pub fn index_method(s: &mut Session, handler: Oid) -> SqlResult<IndexMethod> {
    let source = get_function(s, handler)?.prosrc;
    Ok(match source.as_str() {
        "bthandler" => IndexMethod {
            ordered: true,
            unique: true,
            several_columns: true,
            clusterable: true,
            include: true,
            one_by_one: true,
            options_function: 5,
            strategies: 5,
            members: Members::Types,
            support: 6,
            backward: true,
            ..NONE
        },
        "hashhandler" => IndexMethod {
            optional_key: false,
            one_by_one: true,
            key_type: INT4OID,
            options_function: 3,
            strategies: 1,
            members: Members::Types,
            support: 3,
            backward: true,
            hashes: true,
            ..NONE
        },
        "gisthandler" => IndexMethod {
            several_columns: true,
            clusterable: true,
            include: true,
            one_by_one: true,
            options_function: 10,
            support: 12,
            members: Members::Gist,
            orders_by_operator: true,
            storage: true,
            ..NONE
        },
        "ginhandler" => IndexMethod {
            several_columns: true,
            options_function: 7,
            support: 7,
            members: Members::Gin,
            storage: true,
            ..NONE
        },
        "spghandler" => IndexMethod {
            include: true,
            one_by_one: true,
            options_function: 7,
            support: 7,
            members: Members::Spgist,
            orders_by_operator: true,
            storage: true,
            ..NONE
        },
        "brinhandler" => IndexMethod {
            several_columns: true,
            summarizing: true,
            options_function: 5,
            support: 15,
            storage: true,
            ..NONE
        },
        // One of an extension, or a function that makes none.
        _ => {
            let method = extension_method(s, handler)?;
            let searches = matches!(method, ExtensionMethod::Search(_));
            // The last support function of those that go by distance is the one that says the type.
            let support = match method {
                ExtensionMethod::Distance(distance) => distance.type_function as i16,
                ExtensionMethod::Search(_) => 0,
            };
            IndexMethod {
                one_by_one: true,
                several_columns: searches,
                optional_key: !searches,
                orders_by_operator: !searches,
                support,
                ..NONE
            }
        }
    })
}

/// `IndexSupportsBackwardScan`: whether a scan of an index can go back over the rows it gave.
pub fn index_reads_backward(s: &mut Session, index: Oid) -> SqlResult<bool> {
    let class = s.need(CacheId::Reloid, &[index.into()])?;
    let method = s.need(CacheId::Amoid, &[PgClass::of(&class)?.relam.into()])?;
    Ok(index_method(s, PgAm::of(&method)?.amhandler)?.backward)
}
