//! Translated from parser/parse_func.c of the reference (see NOTICE). The function a call is of.

mod arguments;
mod call;
mod candidates;
mod detail;
mod lookup;
mod placement;

pub use arguments::*;
pub use call::*;
pub use candidates::*;
pub use detail::*;
pub use lookup::*;
pub use placement::*;

#[cfg(test)]
mod tests;
