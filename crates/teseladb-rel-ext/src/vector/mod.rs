//! `vector`: vectors of numbers of 32 bits, of 16 bits or with most of them zero, the distances between them and their
//! indexes.

mod access;
mod average;
mod check;
mod dense;
mod half;
mod rows;
mod sparse;
mod text;

use std::cmp::Ordering;

use teseladb_rel_core::ids::pg_type::FLOAT4OID;
use teseladb_rel_core::{Datum, Extension, FnCall, PgFn, Session, SqlResult};
use teseladb_rel_types::bit::View;
use teseladb_rel_types::support::Arg;
use teseladb_rel_types::vector::array;
use teseladb_rel_types::wire::Message;

pub use access::CHECKS;
use dense::{Dense, Element, Half, converted, to_datum};
use sparse::Sparse;

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "vector",
    control: include_str!("../../sql/vector/vector.control"),
    scripts: &[("1.0.0", include_str!("../../sql/vector/vector--1.0.0.sql"))],
    library: "vector",
    functions: FUNCTIONS,
    settings: access::SETTINGS,
};

type Return = SqlResult<Option<Datum>>;

const FUNCTIONS: &[(&str, PgFn)] = &[
    ("vector_in", read::<f32>),
    ("vector_out", write::<f32>),
    ("vector_typmod_in", |_, c| ok(f32::KIND.type_mod(c.arg(0)?))),
    ("vector_recv", receive::<f32>),
    ("vector_send", send::<f32>),
    ("vector", resize::<f32>),
    ("array_to_vector", from_array::<f32>),
    ("vector_to_float4", to_array::<f32>),
    ("halfvec_to_vector", convert::<Half, f32>),
    ("sparsevec_to_vector", from_sparse::<f32>),
    ("l2_distance", |_, c| two::<f32, _>(c, euclidean)),
    ("vector_l2_squared_distance", |_, c| two::<f32, _>(c, |a, b| a.squared_distance(b))),
    ("inner_product", |_, c| two::<f32, _>(c, |a, b| a.inner_product(b))),
    ("vector_negative_inner_product", |_, c| two::<f32, _>(c, negative_product)),
    ("cosine_distance", |_, c| two::<f32, _>(c, |a, b| a.cosine_distance(b))),
    ("vector_spherical_distance", |_, c| two::<f32, _>(c, spherical)),
    ("l1_distance", |_, c| two::<f32, _>(c, |a, b| a.taxicab_distance(b))),
    ("vector_dims", |_, c| ok(Ok(dense::<f32>(c, 0)?.dimensions()))),
    ("vector_norm", |_, c| ok(Ok(dense::<f32>(c, 0)?.norm()))),
    ("l2_normalize", |_, c| ok(dense::<f32>(c, 0)?.normalized())),
    ("vector_add", |_, c| two::<f32, _>(c, |a, b| a.each(b, |a, b| a + b))),
    ("vector_sub", |_, c| two::<f32, _>(c, |a, b| a.each(b, |a, b| a - b))),
    ("vector_mul", |_, c| two::<f32, _>(c, |a, b| a.product(b))),
    ("vector_concat", |_, c| two::<f32, _>(c, |a, b| a.followed_by(b))),
    ("binary_quantize", |_, c| ok(Ok(dense::<f32>(c, 0)?.signs()))),
    ("subvector", part::<f32>),
    ("vector_lt", |_, c| order::<f32, _>(c, Ordering::is_lt)),
    ("vector_le", |_, c| order::<f32, _>(c, Ordering::is_le)),
    ("vector_eq", |_, c| order::<f32, _>(c, Ordering::is_eq)),
    ("vector_ne", |_, c| order::<f32, _>(c, Ordering::is_ne)),
    ("vector_ge", |_, c| order::<f32, _>(c, Ordering::is_ge)),
    ("vector_gt", |_, c| order::<f32, _>(c, Ordering::is_gt)),
    ("vector_cmp", |_, c| order::<f32, _>(c, |o| o as i32)),
    ("vector_accum", |_, c| {
        ok(average::accumulate(c.arg(0)?, dense::<f32>(c, 1)?, "vector_accum"))
    }),
    ("vector_combine", |_, c| ok(average::combine(c.arg(0)?, c.arg(1)?))),
    ("vector_avg", |_, c| average::finish::<f32>(c.arg(0)?, "vector_avg")),
    ("halfvec_in", read::<Half>),
    ("halfvec_out", write::<Half>),
    ("halfvec_typmod_in", |_, c| ok(Half::KIND.type_mod(c.arg(0)?))),
    ("halfvec_recv", receive::<Half>),
    ("halfvec_send", send::<Half>),
    ("halfvec", resize::<Half>),
    ("array_to_halfvec", from_array::<Half>),
    ("halfvec_to_float4", to_array::<Half>),
    ("vector_to_halfvec", convert::<f32, Half>),
    ("sparsevec_to_halfvec", from_sparse::<Half>),
    ("halfvec_l2_distance", |_, c| two::<Half, _>(c, euclidean)),
    ("halfvec_l2_squared_distance", |_, c| two::<Half, _>(c, |a, b| a.squared_distance(b))),
    ("halfvec_inner_product", |_, c| two::<Half, _>(c, |a, b| a.inner_product(b))),
    ("halfvec_negative_inner_product", |_, c| two::<Half, _>(c, negative_product)),
    ("halfvec_cosine_distance", |_, c| two::<Half, _>(c, |a, b| a.cosine_distance(b))),
    ("halfvec_spherical_distance", |_, c| two::<Half, _>(c, spherical)),
    ("halfvec_l1_distance", |_, c| two::<Half, _>(c, |a, b| a.taxicab_distance(b))),
    ("halfvec_vector_dims", |_, c| ok(Ok(dense::<Half>(c, 0)?.dimensions()))),
    ("halfvec_l2_norm", |_, c| ok(Ok(dense::<Half>(c, 0)?.norm()))),
    ("halfvec_l2_normalize", |_, c| ok(dense::<Half>(c, 0)?.normalized())),
    ("halfvec_add", |_, c| two::<Half, _>(c, |a, b| a.each(b, |a, b| a + b))),
    ("halfvec_sub", |_, c| two::<Half, _>(c, |a, b| a.each(b, |a, b| a - b))),
    ("halfvec_mul", |_, c| two::<Half, _>(c, |a, b| a.product(b))),
    ("halfvec_concat", |_, c| two::<Half, _>(c, |a, b| a.followed_by(b))),
    ("halfvec_binary_quantize", |_, c| ok(Ok(dense::<Half>(c, 0)?.signs()))),
    ("halfvec_subvector", part::<Half>),
    ("halfvec_lt", |_, c| order::<Half, _>(c, Ordering::is_lt)),
    ("halfvec_le", |_, c| order::<Half, _>(c, Ordering::is_le)),
    ("halfvec_eq", |_, c| order::<Half, _>(c, Ordering::is_eq)),
    ("halfvec_ne", |_, c| order::<Half, _>(c, Ordering::is_ne)),
    ("halfvec_ge", |_, c| order::<Half, _>(c, Ordering::is_ge)),
    ("halfvec_gt", |_, c| order::<Half, _>(c, Ordering::is_gt)),
    ("halfvec_cmp", |_, c| order::<Half, _>(c, |o| o as i32)),
    ("halfvec_accum", |_, c| {
        ok(average::accumulate(c.arg(0)?, dense::<Half>(c, 1)?, "halfvec_accum"))
    }),
    ("halfvec_avg", |_, c| average::finish::<Half>(c.arg(0)?, "halfvec_avg")),
    ("sparsevec_in", |_, c| match text::parse_sparse(c.arg_str(0)?, c.arg_i32(2)?) {
        Ok(vector) => made(vector),
        Err(error) => c.soft_fail(error),
    }),
    ("sparsevec_out", |_, c| ok(Ok(text::write_sparse(&sparse(c, 0)?)))),
    ("sparsevec_typmod_in", |_, c| ok(sparse::KIND.type_mod(c.arg(0)?))),
    ("sparsevec_recv", |_, c| {
        made(Message::whole(c.arg_bytes(0)?, |m| Sparse::receive(m, c.arg_i32(2)?))?)
    }),
    ("sparsevec_send", |_, c| ok(Ok(sparse(c, 0)?.send()))),
    ("sparsevec", |_, c| {
        check::expected(c.arg_i32(1)?, sparse(c, 0)?.dimensions)?;
        Ok(Some(c.arg(0)?.clone()))
    }),
    ("array_to_sparsevec", |s, c| {
        let type_mod = c.arg_i32(1)?;
        let values = sparse::KIND.numbers(s, c.arg(0)?, type_mod)?;
        made(Sparse::from_all(type_mod, values.into_iter())?)
    }),
    ("vector_to_sparsevec", to_sparse::<f32>),
    ("halfvec_to_sparsevec", to_sparse::<Half>),
    ("sparsevec_l2_distance", |_, c| both(c, |a, b| Ok(a.squared_distance(b)?.sqrt()))),
    ("sparsevec_l2_squared_distance", |_, c| both(c, |a, b| a.squared_distance(b))),
    ("sparsevec_inner_product", |_, c| both(c, |a, b| a.inner_product(b))),
    ("sparsevec_negative_inner_product", |_, c| both(c, |a, b| Ok(-a.inner_product(b)?))),
    ("sparsevec_cosine_distance", |_, c| both(c, |a, b| a.cosine_distance(b))),
    ("sparsevec_l1_distance", |_, c| both(c, |a, b| a.taxicab_distance(b))),
    ("sparsevec_vector_dims", |_, c| ok(Ok(sparse(c, 0)?.dimensions))),
    ("sparsevec_l2_norm", |_, c| ok(Ok(sparse(c, 0)?.norm()))),
    ("sparsevec_l2_normalize", |_, c| made(sparse(c, 0)?.normalized()?)),
    ("sparsevec_lt", |_, c| both(c, |a, b| Ok(a.compare(b).is_lt()))),
    ("sparsevec_le", |_, c| both(c, |a, b| Ok(a.compare(b).is_le()))),
    ("sparsevec_eq", |_, c| both(c, |a, b| Ok(a.compare(b).is_eq()))),
    ("sparsevec_ne", |_, c| both(c, |a, b| Ok(a.compare(b).is_ne()))),
    ("sparsevec_ge", |_, c| both(c, |a, b| Ok(a.compare(b).is_ge()))),
    ("sparsevec_gt", |_, c| both(c, |a, b| Ok(a.compare(b).is_gt()))),
    ("sparsevec_cmp", |_, c| both(c, |a, b| Ok(a.compare(b) as i32))),
    ("hamming_distance", |_, c| ok(hamming(c.arg(0)?, c.arg(1)?))),
    ("jaccard_distance", |_, c| ok(jaccard(c.arg(0)?, c.arg(1)?))),
    ("ivfflathandler", access::ivfflat),
    ("hnswhandler", access::hnsw),
    ("ivfflat_halfvec_support", access::halfvec),
    ("ivfflat_bit_support", access::bit),
    ("hnsw_halfvec_support", access::halfvec),
    ("hnsw_bit_support", access::bit),
    ("hnsw_sparsevec_support", access::sparsevec),
];

fn ok<T: Into<Datum>>(value: SqlResult<T>) -> Return {
    Ok(Some(value?.into()))
}

fn made(vector: Sparse) -> Return {
    Ok(Some(vector.to_datum()))
}

fn dense<'a, E: Element>(c: &'a FnCall<'_>, n: usize) -> SqlResult<Dense<'a, E>> {
    Dense::from_datum(c.arg(n)?)
}

fn sparse(c: &FnCall<'_>, n: usize) -> SqlResult<Sparse> {
    Sparse::from_datum(c.arg(n)?)
}

/// What is worked out from the two vectors of a call.
fn two<E: Element, T: Into<Datum>>(
    c: &FnCall<'_>,
    of: impl Fn(Dense<'_, E>, Dense<'_, E>) -> SqlResult<T>,
) -> Return {
    ok(of(dense(c, 0)?, dense(c, 1)?))
}

/// The same with two that say only what is not zero.
fn both<T: Into<Datum>>(c: &FnCall<'_>, of: impl Fn(&Sparse, &Sparse) -> SqlResult<T>) -> Return {
    ok(of(&sparse(c, 0)?, &sparse(c, 1)?))
}

fn order<E: Element, T: Into<Datum>>(c: &FnCall<'_>, is: impl Fn(Ordering) -> T) -> Return {
    two::<E, _>(c, |a, b| Ok(is(a.compare(b))))
}

fn euclidean<E: Element>(a: Dense<'_, E>, b: Dense<'_, E>) -> SqlResult<f64> {
    Ok(a.squared_distance(b)?.sqrt())
}

fn negative_product<E: Element>(a: Dense<'_, E>, b: Dense<'_, E>) -> SqlResult<f64> {
    Ok(-a.inner_product(b)?)
}

/// The angle between two vectors of length one, where half a turn is 1.
fn spherical<E: Element>(a: Dense<'_, E>, b: Dense<'_, E>) -> SqlResult<f64> {
    Ok(a.inner_product(b)?.clamp(-1.0, 1.0).acos() / std::f64::consts::PI)
}

fn read<E: Element>(_: &mut Session, c: &mut FnCall<'_>) -> Return {
    match text::parse::<E>(c.arg_str(0)?, c.arg_i32(2)?) {
        Ok(values) => Ok(Some(to_datum(values.into_iter()))),
        Err(error) => c.soft_fail(error),
    }
}

fn write<E: Element>(_: &mut Session, c: &mut FnCall<'_>) -> Return {
    ok(Ok(text::write(dense::<E>(c, 0)?.reals())))
}

fn receive<E: Element>(_: &mut Session, c: &mut FnCall<'_>) -> Return {
    let type_mod = c.arg_i32(2)?;
    let values = Message::whole(c.arg_bytes(0)?, |message| {
        let [dimensions, unused] = [message.i16()?, message.i16()?].map(i32::from);
        E::KIND.dimensions(dimensions)?;
        check::expected(type_mod, dimensions)?;
        check::unused(unused)?;
        let mut values = Vec::with_capacity(dimensions as usize);
        for _ in 0..dimensions {
            let value = E::receive(message)?;
            check::finite(E::KIND.name, value.real())?;
            values.push(value);
        }
        Ok(values)
    })?;
    Ok(Some(to_datum(values.into_iter())))
}

fn send<E: Element>(_: &mut Session, c: &mut FnCall<'_>) -> Return {
    let vector = dense::<E>(c, 0)?;
    let mut out = (vector.dimensions() as i16).to_be_bytes().to_vec();
    out.extend_from_slice(&[0; 2]);
    vector.elements().for_each(|v| v.send(&mut out));
    ok(Ok(out))
}

/// Checks that a vector has the dimensions of its column.
fn resize<E: Element>(_: &mut Session, c: &mut FnCall<'_>) -> Return {
    check::expected(c.arg_i32(1)?, dense::<E>(c, 0)?.dimensions())?;
    Ok(Some(c.arg(0)?.clone()))
}

fn from_array<E: Element>(s: &mut Session, c: &mut FnCall<'_>) -> Return {
    let values = E::KIND.numbers(s, c.arg(0)?, c.arg_i32(1)?)?;
    let values = values.into_iter().map(converted::<E>).collect::<SqlResult<Vec<E>>>()?;
    values.iter().try_for_each(|v| check::finite(E::KIND.name, v.real()))?;
    Ok(Some(to_datum(values.into_iter())))
}

fn to_array<E: Element>(_: &mut Session, c: &mut FnCall<'_>) -> Return {
    Ok(Some(array(FLOAT4OID, dense::<E>(c, 0)?.reals().collect())?))
}

/// A vector whose numbers are of another size.
fn convert<A: Element, B: Element>(_: &mut Session, c: &mut FnCall<'_>) -> Return {
    let vector = dense::<A>(c, 0)?;
    B::KIND.dimensions(vector.dimensions())?;
    check::expected(c.arg_i32(1)?, vector.dimensions())?;
    let values = vector.reals().map(converted::<B>).collect::<SqlResult<Vec<B>>>()?;
    Ok(Some(to_datum(values.into_iter())))
}

fn from_sparse<E: Element>(_: &mut Session, c: &mut FnCall<'_>) -> Return {
    let vector = sparse(c, 0)?;
    E::KIND.dimensions(vector.dimensions)?;
    check::expected(c.arg_i32(1)?, vector.dimensions)?;
    let values = vector.all()?.into_iter().map(converted::<E>).collect::<SqlResult<Vec<E>>>()?;
    Ok(Some(to_datum(values.into_iter())))
}

fn to_sparse<E: Element>(_: &mut Session, c: &mut FnCall<'_>) -> Return {
    made(Sparse::from_all(c.arg_i32(1)?, dense::<E>(c, 0)?.reals())?)
}

fn part<E: Element>(_: &mut Session, c: &mut FnCall<'_>) -> Return {
    ok(dense::<E>(c, 0)?.part(c.arg_i32(1)?, c.arg_i32(2)?))
}

/// How many bits two strings do not have in common.
fn hamming(a: &Datum, b: &Datum) -> SqlResult<f64> {
    let [count] = counts(a, b, |a, b| [(a ^ b).count_ones()])?;
    Ok(count.into())
}

/// The part of the bits set in one of two strings that are not set in both.
fn jaccard(a: &Datum, b: &Datum) -> SqlResult<f64> {
    let [common, first, second] =
        counts(a, b, |a, b| [(a & b).count_ones(), a.count_ones(), b.count_ones()])?;
    let all = f64::from(first + second - common);
    Ok(if common == 0 { 1.0 } else { 1.0 - f64::from(common) / all })
}

/// Adds up some counts of the bytes of two strings of bits.
fn counts<const N: usize>(
    a: &Datum,
    b: &Datum,
    of: impl Fn(u64, u64) -> [u32; N],
) -> SqlResult<[u32; N]> {
    let [a, b] = [View::read(a)?, View::read(b)?];
    if a.length != b.length {
        let message = format!("different bit lengths {} and {}", a.length, b.length);
        return Err(check::bad_data(message));
    }
    let word = |bytes: &[u8]| {
        let mut word = [0; 8];
        word[..bytes.len()].copy_from_slice(bytes);
        u64::from_le_bytes(word)
    };
    let mut all = [0; N];
    for (a, b) in a.bytes.chunks(8).zip(b.bytes.chunks(8)) {
        let some = of(word(a), word(b));
        all.iter_mut().zip(some).for_each(|(all, some)| *all += some);
    }
    Ok(all)
}
