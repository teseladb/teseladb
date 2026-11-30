//! The documentation of the functions is written next to each one; this builds it once per thread.

use teseladb_sqlplan::doc::DocSection;
use teseladb_sqlplan::doc::scalar_doc_sections::doc_sections_const;

/// The section of the documentation with this label: one of the sections of the scalar functions, or a section of
/// its own that is shown, as the original's documentation macro made it.
pub fn section(label: &'static str) -> DocSection {
    doc_sections_const()
        .iter()
        .find(|section| section.label == label)
        .map(|section| DocSection {
            include: section.include,
            label: section.label,
            description: section.description,
        })
        .unwrap_or(DocSection { include: true, label, description: None })
}

/// `Some` of the documentation `build` makes, built the first time a thread asks for it and kept for the life of the
/// thread: a statement runs on one thread, and each thread keeps one copy of the documentation of each function.
macro_rules! documentation {
    ($build:expr) => {{
        thread_local! {
            static DOCUMENTATION: &'static teseladb_sqlplan::doc::Documentation = Box::leak(Box::new(($build)()));
        }
        Some(DOCUMENTATION.with(|documentation| *documentation))
    }};
}
pub(crate) use documentation;
