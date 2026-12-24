//! What the classes of operators for GiST have to keep to: an index never leaves out a row that meets the condition, and is
//! right when it says it is sure.

use teseladb_rel_core::ids::pg_collation::C_COLLATION_OID;
use teseladb_rel_core::index_support::{
    Extra, GistConsistent, GistEntry, GistPenalty, GistSame, GistSplit, GistUnion, OpclassOptions,
    PLACEHOLDER,
};
use teseladb_rel_core::{Datum, Oid, SqlResult};

use crate::common::{Library, asks};

/// A class: how the names of its functions start, but for the one that reads a key, and its options.
#[derive(Clone, Copy)]
pub struct Class<'a> {
    pub prefix: &'a str,
    pub decompress: &'a str,
    pub options: &'a Extra,
}

fn support<T: 'static>(
    library: &mut Library,
    class: Class<'_>,
    function: &str,
    args: &[Option<Datum>],
    data: T,
) -> SqlResult<(Option<Datum>, T)> {
    let name = if function == "decompress" {
        class.decompress
    } else {
        &format!("{}_{function}", class.prefix)
    };
    library.support(name, args, C_COLLATION_OID, class.options, data)
}

/// The options of a class whose signatures have a length, from the function that reads them.
pub fn options(library: &mut Library, function: &str, length: &str) -> SqlResult<Extra> {
    let given = vec![("siglen".to_owned(), length.to_owned())];
    let data = OpclassOptions { given, made: None };
    library
        .support(function, &[Some(PLACEHOLDER)], Oid::INVALID, &None, data)
        .map(|(_, options)| options.made)
}

/// The key as the index has it.
pub fn stored(library: &mut Library, class: Class<'_>, key: &Datum, leaf: bool) -> Datum {
    let entry = GistEntry { key: key.clone(), leaf };
    let entry = support(library, class, "compress", &[Some(PLACEHOLDER)], entry).unwrap().1;
    let entry = GistEntry { leaf: false, ..entry };
    support(library, class, "decompress", &[Some(PLACEHOLDER)], entry).unwrap().1.key
}

/// The key of a page with these ones.
pub fn union(library: &mut Library, class: Class<'_>, entries: &[Datum]) -> Datum {
    let args = [Some(PLACEHOLDER), Some(PLACEHOLDER)];
    let data = GistUnion { entries: entries.to_vec() };
    let key = support(library, class, "union", &args, data).unwrap().0.unwrap();
    stored(library, class, &key, false)
}

/// What a class says of a key: whether it can meet the condition and whether the row has to be looked at.
pub fn gives(
    library: &mut Library,
    class: Class<'_>,
    (number, query): (i16, &Datum),
    key: &Datum,
    leaf: bool,
) -> SqlResult<(bool, bool)> {
    let args = [
        Some(PLACEHOLDER),
        Some(query.clone()),
        Some(number.into()),
        Some(Oid::INVALID.into()),
        Some(PLACEHOLDER),
    ];
    let data = GistConsistent { key: key.clone(), leaf, recheck: true };
    let (value, data) = support(library, class, "consistent", &args, data)?;
    Ok((value.unwrap().as_bool().unwrap(), data.recheck))
}

/// Checks a class with pages of six rows and gives how many times a page was left out.
pub fn check(
    library: &mut Library,
    class: Class<'_>,
    rows: &[Datum],
    questions: &[(i16, &str, Datum)],
) -> usize {
    let l = library;
    let keys: Vec<Datum> = rows.iter().map(|r| stored(l, class, r, true)).collect();
    let pages: Vec<Datum> = keys.chunks(6).map(|k| union(l, class, k)).collect();
    let upper: Vec<Datum> = pages.chunks(5).map(|k| union(l, class, k)).collect();
    let mut left_out = 0;
    for (number, function, query) in questions {
        let asked = (*number, query);
        for (i, row) in rows.iter().enumerate() {
            let meets = asks(l, function, [row, query]);
            let (of_row, recheck) = gives(l, class, asked, &keys[i], true).unwrap();
            assert!(
                if recheck { of_row || !meets } else { of_row == meets },
                "{} {number} {query:?} {row:?}",
                class.prefix
            );
            for page in [&pages[i / 6], &upper[i / 30]] {
                let above = gives(l, class, asked, page, false).unwrap().0;
                assert!(above || !meets, "{} {number} {query:?} {row:?}", class.prefix);
                left_out += usize::from(!above);
            }
        }
    }
    left_out
}

/// Splits a page and checks that each key goes to one of the two.
pub fn split(library: &mut Library, class: Class<'_>, entries: &[Datum]) -> GistSplit {
    let data = GistSplit { entries: entries.to_vec(), ..GistSplit::default() };
    let args = [Some(PLACEHOLDER), Some(PLACEHOLDER)];
    let split = support(library, class, "picksplit", &args, data).unwrap().1;
    let mut all = [&split.left[..], &split.right[..]].concat();
    all.sort_unstable();
    assert_eq!(all, (0..entries.len()).collect::<Vec<_>>());
    split
}

/// How far a key is from a value by an operator that gives an order.
pub fn distance(
    library: &mut Library,
    class: Class<'_>,
    (number, query): (i16, &Datum),
    key: &Datum,
    leaf: bool,
) -> SqlResult<f64> {
    let args = [
        Some(PLACEHOLDER),
        Some(query.clone()),
        Some(number.into()),
        Some(Oid::INVALID.into()),
        Some(PLACEHOLDER),
    ];
    let data = GistConsistent { key: key.clone(), leaf, recheck: true };
    let (value, data) = support(library, class, "distance", &args, data)?;
    assert!(!data.recheck);
    value.unwrap().as_f64()
}

/// Checks that a split leaves each key in a page, and that the key of the page is that of its own.
pub fn check_split(library: &mut Library, class: Class<'_>, rows: &[Datum]) {
    let l = library;
    let keys: Vec<Datum> = rows.iter().rev().map(|r| stored(l, class, r, true)).collect();
    for entries in [&keys[..], &keys[..2], &vec![keys[1].clone(); 9]] {
        let split = split(l, class, entries);
        for (side, key) in [(&split.left, split.left_key), (&split.right, split.right_key)] {
            let members: Vec<Datum> = side.iter().map(|i| entries[*i].clone()).collect();
            assert_eq!(union(l, class, &members), stored(l, class, &key.unwrap(), false));
        }
    }
}

/// How much worse a page is with a new key.
pub fn penalty(library: &mut Library, class: Class<'_>, page: &Datum, new: &Datum) -> f32 {
    let data = GistPenalty { original: page.clone(), new: new.clone(), penalty: -1.0 };
    let args = [Some(PLACEHOLDER), Some(PLACEHOLDER), Some(PLACEHOLDER)];
    support(library, class, "penalty", &args, data).unwrap().1.penalty
}

/// Whether two keys are the same one.
pub fn same(library: &mut Library, class: Class<'_>, a: &Datum, b: &Datum) -> bool {
    let args = [Some(a.clone()), Some(b.clone()), Some(PLACEHOLDER)];
    support(library, class, "same", &args, GistSame::default()).unwrap().1.same
}
