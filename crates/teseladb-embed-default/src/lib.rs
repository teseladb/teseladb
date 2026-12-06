//! The default model's file inside the binary (026 FR-013, SC-016; `contracts/model-catalog.md`, «Copia en cada
//! nodo»).
//!
//! The file of `teseladb/static-multilingual-1`, which `teseladb/default` stands for, as `tools/teseladb-embedgen`
//! writes it from the pinned original (`data/default.tmodel`). It is a read-only `static` aligned to 64 bytes, the
//! alignment of the tensors of a model file, so the node reads its table in place: one copy per process, in the
//! binary's pages, never copied to the heap. `teseladb start` serves an index `autoEmbed` with it and nothing to load.
//! The `NOTICE` and `LICENSE-APACHE` of this crate are those of its original (D-218).
#![forbid(unsafe_code)]

/// Bytes aligned to the 64 bytes of a model file's tensors.
#[repr(C, align(64))]
struct Aligned<T: ?Sized>(T);

/// The default model's file, in the binary's read-only data.
static DEFAULT_MODEL: &Aligned<[u8]> = &Aligned(*include_bytes!("../data/default.tmodel"));

/// The default model's file: the same bytes, at the same address, for the whole process.
#[must_use]
pub fn default_model() -> &'static [u8] {
    &DEFAULT_MODEL.0
}
