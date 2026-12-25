//! A variable of a session as another one that works for it has it. Translated from `serialize_variable` and `RestoreGUCState`
//! of utils/misc/guc.c of the reference (see NOTICE).

use teseladb_rel_core::Oid;
use teseladb_types::{Decoder, Encoder};

use super::state::{Extra, Held};
use super::table::{Context, Source};
use crate::node::message::{Decoded, bad};

/// A variable with its value, which goes from a thread to another.
#[derive(Clone, Debug, PartialEq)]
pub struct Lent {
    pub(super) name: String,
    value: Option<String>,
    /// The role that the value names.
    names: Option<Oid>,
    source: Source,
    context: Context,
    role: Oid,
}

/// Its place among some, which are the same in every node.
fn place<T: PartialEq>(of: T, all: &[T]) -> u8 {
    all.iter().position(|one| *one == of).unwrap_or(0) as u8
}

fn at<T: Copy>(d: &mut Decoder<'_>, all: &[T]) -> Decoded<T> {
    let place = d.u8()?;
    all.get(usize::from(place)).copied().map_or_else(|| bad(d), Ok)
}

impl Lent {
    /// The least bytes one has.
    pub(crate) const LEAST: usize = 9;

    pub(super) fn new(name: &str, held: &Held) -> Lent {
        Lent {
            name: name.to_owned(),
            value: held.value.as_deref().map(str::to_owned),
            // A seed was used when it was set.
            names: if let Extra::Role(oid) = held.extra { Some(oid) } else { None },
            source: held.source,
            context: held.context,
            role: held.role,
        }
    }

    pub(super) fn held(&self) -> Held {
        Held {
            value: self.value.as_deref().map(Into::into),
            extra: self.names.map_or(Extra::None, Extra::Role),
            source: self.source,
            context: self.context,
            role: self.role,
        }
    }

    pub(crate) fn put(&self, e: &mut Encoder) {
        e.str(&self.name).bool(self.value.is_some());
        if let Some(value) = &self.value {
            e.str(value);
        }
        e.bool(self.names.is_some());
        if let Some(oid) = self.names {
            e.u32(oid.0);
        }
        let (source, context) =
            (place(self.source, &Source::ALL), place(self.context, &Context::ALL));
        e.u8(source).u8(context).u32(self.role.0);
    }

    pub(crate) fn get(d: &mut Decoder<'_>) -> Decoded<Lent> {
        Ok(Lent {
            name: d.str()?.to_owned(),
            value: if d.bool()? { Some(d.str()?.to_owned()) } else { None },
            names: if d.bool()? { Some(Oid(d.u32()?)) } else { None },
            source: at(d, &Source::ALL)?,
            context: at(d, &Context::ALL)?,
            role: Oid(d.u32()?),
        })
    }
}
