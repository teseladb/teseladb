//! The commands of the text search against what the reference says.

use teseladb_rel_data::fts::dict::snowball::setup_script;

use crate::testing::{kit, run, script::check};

/// As a new cluster is, in which the dictionaries of the languages are made first.
#[test]
fn the_text_search_is_that_of_the_reference() {
    let mut kit = kit();
    let s = &mut kit.session;
    let path = s.guc.get("search_path").unwrap_or_default().to_owned();
    s.guc.set("search_path", "pg_catalog");
    run(s, &setup_script()).unwrap();
    s.guc.set("search_path", &path);
    check(&mut kit, include_str!("../testing/data/text_search.out"));
}
