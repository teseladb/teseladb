//! How the graph keeps each vector for its walk (its view) and how it compares a query with them (its probe):
//! the components as `f32` without quantization or with the scalar one, and packed bits with the binary
//! quantization and RaBitQ (026 FR-094), compared with population counts. A section keeps the packed codes after
//! the links, so that a segment opened again compares the same codes without computing them.

use std::borrow::Cow;

use super::{BAD, Reader, Space};
use crate::segment::Corrupt;
use crate::vector::Quantization;
use crate::vector::bits::{Signs, words_for};
use crate::vector::rabitq::{self, CODE_SCALARS, Code};

/// A vector as the graph's walk compares it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum View {
    /// The components, whole or quantized to a byte's steps.
    Floats(Vec<f32>),
    /// The sign bits of the binary quantization.
    Signs(Signs),
    /// The code of RaBitQ.
    Rabitq(Code),
}

/// The view of a document without one.
pub(super) static EMPTY: View = View::Floats(Vec::new());

/// A query as the walk compares it with the views: a view itself, or with RaBitQ its quantized rotation.
#[derive(Clone, Debug)]
pub(crate) enum Probe<'a> {
    /// A view compared with views.
    Same(Cow<'a, View>),
    /// The probe of RaBitQ.
    Rabitq(rabitq::Probe),
}

impl Probe<'_> {
    /// The probe, owning what it borrowed.
    pub(super) fn into_owned(self) -> Probe<'static> {
        match self {
            Probe::Same(v) => Probe::Same(Cow::Owned(v.into_owned())),
            Probe::Rabitq(p) => Probe::Rabitq(p),
        }
    }
}

/// The bytes a view takes in memory past its slot, by quantization: `compared` components of `f32`, or packed bits.
pub(super) fn heap_bytes(space: &Space, compared: usize) -> usize {
    match (space.quantization, &space.rabitq) {
        (_, Some(r)) => r.code_heap_bytes(),
        (Quantization::Binary, None) => Signs::heap_bytes(compared),
        _ => compared * std::mem::size_of::<f32>(),
    }
}

/// Whether the section of a graph keeps the codes of its views: with packed bits and every component compared.
pub(super) fn codes_in_section(space: &Space) -> bool {
    matches!(space.quantization, Quantization::Binary | Quantization::Rabitq)
        && space.prefix.is_none()
}

/// The section bytes of a document's view: a `u8` 0 without one, else a 1 and its code (the `u32` dimensions and
/// the words of the sign bits, or the three `f32` scalars and the words of RaBitQ).
pub(super) fn encode(view: Option<&View>, out: &mut Vec<u8>) {
    match view {
        Some(View::Signs(s)) => {
            out.push(1);
            s.encode(out);
        }
        Some(View::Rabitq(c)) => {
            out.push(1);
            c.encode(out);
        }
        Some(View::Floats(_)) | None => out.push(0),
    }
}

/// Reads the view [`encode`] wrote for a document whose vector is `vector`, in a section that keeps every
/// component: there is one exactly when the space gives the vector a view, a code of as many dimensions.
pub(super) fn read(
    r: &mut Reader<'_>,
    space: &Space,
    vector: Option<&[f32]>,
) -> Result<Option<View>, Corrupt> {
    let present = match r.u8()? {
        0 => false,
        1 => true,
        _ => return Err(BAD),
    };
    match (vector, &space.rabitq, space.quantization, present) {
        (Some(v), Some(q), Quantization::Rabitq, true) if v.len() == q.centroid().len() => {
            read_code(r, q).map(Some)
        }
        (Some(v), Some(q), Quantization::Rabitq, false) if v.len() == q.centroid().len() => {
            Err(BAD)
        }
        (Some(v), None, Quantization::Binary, true) => read_signs(r, v.len()).map(Some),
        (Some(_), None, Quantization::Binary, false) => Err(BAD),
        (_, _, Quantization::Binary | Quantization::Rabitq, false) => Ok(None),
        _ => Err(BAD),
    }
}

/// Sign bits of `len` dimensions.
fn read_signs(r: &mut Reader<'_>, len: usize) -> Result<View, Corrupt> {
    let n = r.u32()?;
    let words = (0..words_for(n as usize)).map(|_| r.u64()).collect::<Result<_, _>>()?;
    let signs = Signs::from_words(n, words).filter(|s| s.len() == len).ok_or(BAD)?;
    Ok(View::Signs(signs))
}

/// A code of RaBitQ of the quantizer `q`.
fn read_code(r: &mut Reader<'_>, q: &rabitq::Rabitq) -> Result<View, Corrupt> {
    let mut scalars = [0f32; CODE_SCALARS];
    for x in &mut scalars {
        *x = f32::from_bits(r.u32()?);
    }
    let words = (0..q.words()).map(|_| r.u64()).collect::<Result<_, _>>()?;
    Ok(View::Rabitq(q.code_from_parts(scalars, words).ok_or(BAD)?))
}
