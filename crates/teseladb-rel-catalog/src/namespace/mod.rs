//! Translated from catalog/namespace.c of the reference (see NOTICE).
//!
//! What a name with or without a schema stands for, by the search path of the session.

mod create;
mod functions;
mod names;
mod objects;
mod path;
mod relations;
pub(crate) mod temp;

pub use create::create;
pub use functions::*;
pub use names::*;
pub use objects::{
    by_name, find_default_conversion, find_in_path, is_visible, is_visible_or_missing,
};
pub use path::{
    PathMatcher, check_search_path, fetch_search_path, path_matcher, split_identifiers,
};
pub use relations::*;
pub use temp::{
    Round, TempState, access_temp_namespace, forget_temp_namespace, is_any_temp_namespace,
    is_other_temp_namespace, is_temp_namespace, is_temp_or_toast_namespace,
    is_temp_toast_namespace, note_temp_access, remove_temp_namespace, temp_namespaces,
};

#[cfg(test)]
mod tests;
