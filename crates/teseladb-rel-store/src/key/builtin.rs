//! The encodings of the columns of the catalogs, which are read before any catalog can say them.

use teseladb_rel_core::Oid;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::relation::{ElementLayout, Storage};

use super::{Codec, KeyColumn};

/// The layout of a type of a column of a catalog.
pub fn layout(oid: Oid) -> ElementLayout {
    ElementLayout::builtin(oid).unwrap_or(ElementLayout {
        length: -1,
        align: 4,
        storage: Storage::Bytes,
    })
}

/// A column of an index of a catalog. Their texts are in the collation `C`.
pub fn column(type_oid: Oid) -> KeyColumn {
    let layout = layout(type_oid);
    let codec = match layout.storage {
        Storage::Bool | Storage::Char | Storage::Oid => Codec::Small,
        Storage::Int2 | Storage::Int4 | Storage::Int8 => Codec::Int,
        Storage::Float4 | Storage::Float8 => Codec::Float,
        Storage::Name | Storage::Bytes if type_oid == t::OIDVECTOROID => Codec::OidVector,
        Storage::Name | Storage::Bytes => Codec::Bytes,
    };
    KeyColumn {
        codec,
        type_oid,
        collation: Oid::INVALID,
        compare: Oid::INVALID,
        descending: false,
        nulls_first: false,
        storage: layout.storage,
    }
}
