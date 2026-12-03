use teseladb_bson::{Document, RawValue, Value, types};

use super::*;

fn built_with(pieces: Pieces, docs: &[Document]) -> Option<Vec<u8>> {
    let mut b = ColumnsBuilder::with_pieces(pieces);
    let bytes: Vec<Vec<u8>> = docs.iter().map(|d| d.to_bytes().unwrap()).collect();
    for d in &bytes {
        b.add(RawDoc::from_bytes(d).unwrap());
    }
    b.finish()
}

fn built(docs: &[Document]) -> Option<Vec<u8>> {
    built_with(Pieces::NONE, docs)
}

fn values(view: &ColumnsView<'_>, name: &str) -> Option<Vec<Option<Value>>> {
    view.cells(name).map(|c| c.map(|v| v.map(Value::from)).collect())
}

fn view_pieces(payload: &[u8]) -> Pieces {
    ColumnsView::parse(payload).unwrap().pieces()
}

#[test]
fn a_block_gives_back_each_documents_values_in_order() {
    let docs: Vec<Document> = (0..11)
        .map(|i| {
            let mut d = Document::new().with("n", i);
            if i % 3 == 0 {
                d.push("f", f64::from(i) / 4.0);
            }
            if i == 4 {
                d.push("s", "x".repeat(MAX_CELL));
            }
            if i == 5 {
                d.push("o", Document::new().with("t", 1));
            }
            d
        })
        .collect();
    let payload = built(&docs).unwrap();
    let view = ColumnsView::parse(&payload).unwrap();
    assert_eq!(view.docs(), 11);
    let n: Vec<Option<Value>> = (0..11).map(|i| Some(Value::Int32(i))).collect();
    assert_eq!(values(&view, "n"), Some(n));
    let f: Vec<Option<Value>> =
        (0..11).map(|i| (i % 3 == 0).then(|| Value::Double(f64::from(i) / 4.0))).collect();
    assert_eq!(values(&view, "f"), Some(f));
    assert_eq!(values(&view, "s"), None, "a value too long");
    assert_eq!(values(&view, "o"), None, "a document");
    assert_eq!(values(&view, "absent"), Some(vec![None; 11]), "every name counted");
    assert!(view.has_all(&["n", "f", "absent"]));
    assert!(!view.has_all(&["n", "o"]));
    assert_eq!(view.cells("n").unwrap().len(), 11);
    assert_eq!(view.pieces(), Pieces::NONE);
}

/// A block checked when it was read from the disk opens again for each scan without its values being validated or
/// walked a second time (025 campaign, cycle 1: both took 65 % of a scan's CPU), and gives the same values. Its
/// frame is still checked: bytes cut short are refused.
#[test]
fn a_block_checked_at_its_read_opens_again_with_the_same_values_and_only_its_frame_checked() {
    let docs: Vec<Document> = (0..40_i64)
        .map(|n| {
            let d = Document::new().with("n", n).with("amount", n as f64 * 1.5);
            let d = d.with("country", if n % 3 == 0 { "ES" } else { "FR" });
            if n % 5 == 0 { d } else { d.with("note", format!("row {n}")) }
        })
        .collect();
    let payload = built(&docs).expect("a block");
    let checked = ColumnsView::parse(&payload).expect("a block that reads");
    let again = ColumnsView::checked(&payload).expect("the same block");
    assert_eq!(again.docs(), checked.docs());
    for name in ["n", "amount", "country", "note", "absent"] {
        assert_eq!(values(&again, name), values(&checked, name), "column {name}");
        assert_eq!(again.bounds(name), checked.bounds(name), "bounds of {name}");
    }
    assert!(again.has_all(&["n".to_owned(), "amount".to_owned()]));
    for cut in [0, 1, payload.len() / 2, payload.len() - 1] {
        assert!(ColumnsView::checked(&payload[..cut]).is_err(), "cut at {cut}");
    }
    // What `parse` refuses in a value, it alone looks at: the same damage opens again unseen, which is why only a
    // block that passed `parse` goes through `checked`.
    let n_values =
        payload.windows(2).position(|w| w == [0x12, 0x00]).expect("an int64 value of column n");
    let mut damaged = payload.clone();
    damaged[n_values] = 0x7E;
    assert!(ColumnsView::parse(&damaged).is_err());
    assert!(ColumnsView::checked(&damaged).is_ok());
}

/// A plain column whose values are all of one type of fixed width gives them at a fixed stride, without reading each
/// element (025 campaign, cycle 2: the cells' iterator and the element reader took half of a scan's CPU). A column of
/// several types, of texts or of another width gives none, and its cells are read one by one as before.
#[test]
fn a_column_of_one_fixed_width_type_gives_its_values_at_a_stride() {
    let docs: Vec<Document> = (0..23_i64)
        .map(|n| {
            let d = Document::new().with("n", n).with("when", Value::DateTime(1_000 + n));
            let d = if n % 4 == 0 { d } else { d.with("amount", n as f64 * 0.5) };
            let d = d.with("small", Value::Int32(n as i32)).with("name", format!("u{n}"));
            d.with("mixed", if n % 2 == 0 { Value::Int64(n) } else { Value::Double(n as f64) })
        })
        .collect();
    let payload = built(&docs).expect("a block");
    let view = ColumnsView::checked(&payload).expect("a block that reads");
    for (name, kind, width) in [
        ("n", types::INT64, 8),
        ("when", types::DATE_TIME, 8),
        ("amount", types::DOUBLE, 8),
        ("small", types::INT32, 4),
    ] {
        let fixed = view.fixed(name).unwrap_or_else(|| panic!("{name} is of one fixed width"));
        assert_eq!((fixed.kind(), fixed.docs()), (kind, 23), "{name}");
        // The same values, in the same rows, as the cells give.
        let mut values = fixed.values();
        let by_stride: Vec<Option<Vec<u8>>> =
            (0..23).map(|row| fixed.holds(row).then(|| values.next().unwrap().to_vec())).collect();
        assert!(values.next().is_none(), "{name} has no value left");
        let by_cell: Vec<Option<Vec<u8>>> = view
            .cells(name)
            .unwrap()
            .map(|cell| {
                cell.map(|v| match v {
                    RawValue::Int64(x) | RawValue::DateTime(x) => x.to_le_bytes().to_vec(),
                    RawValue::Double(x) => x.to_le_bytes().to_vec(),
                    RawValue::Int32(x) => x.to_le_bytes().to_vec(),
                    other => panic!("{other:?}"),
                })
            })
            .collect();
        assert_eq!(by_stride, by_cell, "{name}");
        assert!(by_stride.iter().flatten().all(|v| v.len() == width), "{name}");
    }
    assert_eq!(
        view.fixed("amount").unwrap().values().count(),
        17,
        "a quarter of the rows hold no amount"
    );
    for name in ["mixed", "name", "absent"] {
        assert!(view.fixed(name).is_none(), "{name} is not of one fixed width");
    }
}

/// A plain column whose values are all texts gives them by their lengths, as bytes, without reading each element
/// (025 campaign, pass c2-fixed: reading each text as an element and checking its UTF-8 row by row took 40 % of a
/// scan's CPU). A column with a value that is not a text gives none, and its cells are read one by one as before.
#[test]
fn a_column_of_texts_gives_them_by_their_lengths() {
    let names = ["ES", "", "ñandú", "日本", "a text somewhat longer than the others, with spaces"];
    let docs: Vec<Document> = (0..29_usize)
        .map(|n| {
            let d = Document::new().with("n", n as i64).with("country", names[n % names.len()]);
            let d = if n % 3 == 0 { d } else { d.with("device", format!("device-{n}")) };
            d.with("mixed", if n % 2 == 0 { Value::from("text") } else { Value::Int64(n as i64) })
        })
        .collect();
    let payload = built(&docs).expect("a block");
    let view = ColumnsView::checked(&payload).expect("a block that reads");
    for name in ["country", "device"] {
        let texts = view.texts(name).unwrap_or_else(|| panic!("{name} is a column of texts"));
        assert_eq!(texts.docs(), 29, "{name}");
        let mut values = texts.values();
        let by_length: Vec<Option<Vec<u8>>> =
            (0..29).map(|row| texts.holds(row).then(|| values.next().unwrap().to_vec())).collect();
        assert!(values.next().is_none(), "{name} has no value left");
        let by_cell: Vec<Option<Vec<u8>>> = view
            .cells(name)
            .unwrap()
            .map(|cell| {
                cell.map(|v| match v {
                    RawValue::String(text) => text.as_bytes().to_vec(),
                    other => panic!("{other:?}"),
                })
            })
            .collect();
        assert_eq!(by_length, by_cell, "{name}");
    }
    assert_eq!(
        view.texts("device").unwrap().values().count(),
        19,
        "a third of the rows hold no device"
    );
    for name in ["mixed", "n", "absent"] {
        assert!(view.texts(name).is_none(), "{name} is not a column of texts");
    }
}

/// A scan asks of every block whether it gives the columns it wants before it takes them. Opening the block to
/// answer was half of what a block costs (025 campaign, pass c3-texts): `serves` answers from the names and the kind
/// of each column, and says what the block opened says.
#[test]
fn a_block_says_whether_it_serves_the_names_asked_without_being_opened() {
    let long =
        "a text longer than a cell holds, which only a dictionary keeps in its block ".repeat(2);
    let plain = |n: i64| {
        let d = Document::new().with("n", n).with("country", if n % 2 == 0 { "ES" } else { "FR" });
        let d = d.with("note", long.as_str()).with("inner", Document::new().with("x", n));
        if n % 3 == 0 { d } else { d.with("amount", n as f64) }
    };
    // More names than a block counts: it does not know what its documents lack.
    let wide = |n: i64| {
        (0..70).fold(Document::new().with("n", n), |d, f| d.with(format!("f{f:02}"), n + f))
    };
    let shapes: [(&str, Vec<Document>); 2] = [
        ("a few fields", (0..37).map(plain).collect()),
        ("more names than a block counts", (0..9).map(wide).collect()),
    ];
    let nested = path_key(&["inner", "x"]);
    let wants: Vec<Vec<&str>> = vec![
        vec![],
        vec!["n"],
        vec!["n", "country", "amount"],
        vec!["amount", "amount"],
        vec!["note"],
        vec!["inner"],
        vec!["absent"],
        vec!["n", "absent"],
        vec!["f00", "f69"],
        vec![nested.as_str()],
        vec!["n", nested.as_str()],
    ];
    for (what, docs) in &shapes {
        for pieces in [Pieces::NONE, Pieces::ALL] {
            let payload = built_with(pieces, docs).expect("a block");
            let opened = ColumnsView::parse(&payload).expect("a block that reads");
            for want in &wants {
                let served = opened.has_all(want).then(|| opened.docs());
                assert_eq!(
                    ColumnsView::serves(&payload, want),
                    served,
                    "{what}, {pieces:?}, {want:?}"
                );
            }
            // A scan never asks it of bytes that are not a block; if it did, the answer is one, not a panic.
            for cut in 0..payload.len() {
                let _ = ColumnsView::serves(&payload[..cut], &["n", "country", "absent"]);
            }
        }
    }
}

#[test]
fn a_block_with_names_past_those_it_counts_knows_nothing_of_the_others() {
    let mut d = Document::new();
    for i in 0..=MAX_NAMES {
        d.push(format!("f{i:02}"), 1);
    }
    let payload = built(&[d]).unwrap();
    let view = ColumnsView::parse(&payload).unwrap();
    assert!(view.cells("f00").is_some());
    assert!(view.cells(&format!("f{MAX_NAMES:02}")).is_none());
    assert!(view.cells("absent").is_none());
}

#[test]
fn repeated_names_spoiled_blocks_and_empty_blocks_have_no_columns() {
    let mut twice = Document::new().with("a", 1);
    twice.push("a", 2);
    assert!(built(&[Document::new().with("a", 0), twice]).is_none());
    assert!(built(&[]).is_none());
    let mut b = ColumnsBuilder::default();
    let one = Document::new().with("a", 1).to_bytes().unwrap();
    b.add(RawDoc::from_bytes(&one).unwrap());
    assert!(!b.is_spoiled());
    b.spoil();
    assert!(b.is_spoiled());
    b.add(RawDoc::from_bytes(&one).unwrap());
    assert!(b.finish().is_none());
}

#[test]
fn damaged_column_blocks_do_not_read() {
    let docs = [Document::new().with("a", 1).with("b", "x"), Document::new().with("a", 2)];
    let good = built(&docs).unwrap();
    assert!(ColumnsView::parse(&good).is_ok());
    for cut in 0..good.len() {
        assert!(ColumnsView::parse(&good[..cut]).is_err(), "cut at {cut}");
    }
    assert!(ColumnsView::parse(&[good.clone(), vec![0]].concat()).is_err());
    let mut flags = good.clone();
    flags[1] = 0x80;
    assert!(ColumnsView::parse(&flags).is_err());
    let mut kind = good.clone();
    // `a`'s column tag, after docs, flags, the count, and the name's length and byte.
    kind[5] = 7;
    assert!(ColumnsView::parse(&kind).is_err());
    let mut bits = good.clone();
    // A bit past the last document of `a`'s present bits.
    bits[6] |= 0x80;
    assert!(ColumnsView::parse(&bits).is_err());
    let mut fewer = good.clone();
    // `b`'s present bits say both documents hold it, its values hold one.
    let at = good.len() - (4 + 2 + 6 + 1) - 1;
    assert_eq!(fewer[at], 1);
    fewer[at] = 3;
    assert!(ColumnsView::parse(&fewer).is_err());
    let mut none = Vec::new();
    put_varint(&mut none, 0);
    none.extend([0, 0]);
    assert!(ColumnsView::parse(&none).is_err(), "no documents");
    let mut many = Vec::new();
    put_varint(&mut many, 1);
    many.push(0);
    put_varint(&mut many, (MAX_NAMES + 1) as u64);
    assert!(ColumnsView::parse(&many).is_err());
    let mut twice = Vec::new();
    put_varint(&mut twice, 1);
    twice.push(0);
    put_varint(&mut twice, 2);
    twice.extend([1, b'a', WITHOUT, 1, b'a', WITHOUT]);
    assert!(ColumnsView::parse(&twice).is_err(), "a name twice");
    let mut separator = Vec::new();
    put_varint(&mut separator, 1);
    separator.push(0);
    put_varint(&mut separator, 1);
    separator.extend([3, b'a', 0, b'b', WITHOUT]);
    assert!(ColumnsView::parse(&separator).is_err(), "a top-level name with the separator");
    let mut long = vec![0xff; 10];
    long.push(1);
    assert!(ColumnsView::parse(&long).is_err(), "a varint past 64 bits");
}

#[test]
fn values_with_names_or_nested_values_do_not_read() {
    let doc = |d: Document| d.to_bytes().unwrap();
    for values in
        [doc(Document::new().with("x", 1)), doc(Document::new().with("", Document::new()))]
    {
        let mut b = Vec::new();
        put_varint(&mut b, 1);
        b.push(ALL_NAMES);
        put_varint(&mut b, 1);
        b.extend([1, b'a', WITH, 1]);
        b.extend(&values);
        assert!(ColumnsView::parse(&b).is_err());
    }
}

/// Documents whose `o` is most often a subdocument with `a`, and `b.c` in most, at times a
/// number or missing.
fn nested_docs() -> Vec<Document> {
    (0..12)
        .map(|i| {
            let d = Document::new().with("n", i);
            match i % 6 {
                0 => d,
                1 if i < 6 => d.with("o", 7),
                _ => {
                    let mut o = Document::new().with("a", i * 10);
                    if i % 6 != 2 {
                        o.push("b", Document::new().with("c", "deep"));
                    }
                    d.with("o", o)
                }
            }
        })
        .collect()
}

fn at_path(d: &Document, path: &[&str]) -> Option<Value> {
    let bytes = d.to_bytes().unwrap();
    let mut doc = RawDoc::from_bytes(&bytes).unwrap();
    let (last, steps) = path.split_last().unwrap();
    for s in steps {
        match doc.get(s)? {
            RawValue::Document(inner) => doc = inner,
            _ => return None,
        }
    }
    doc.get(last).map(Value::from)
}

fn nested() -> Pieces {
    Pieces { nested: true, ..Pieces::NONE }
}

#[test]
fn nested_paths_most_documents_hold_give_what_each_path_names_in_each_document() {
    let docs = nested_docs();
    let payload = built_with(nested(), &docs).unwrap();
    assert_eq!(view_pieces(&payload), nested());
    let view = ColumnsView::parse(&payload).unwrap();
    for path in [&["o", "a"][..], &["o", "b", "c"], &["q", "r"], &["n", "x"], &["o", "a", "z"]] {
        let expected: Vec<Option<Value>> = docs.iter().map(|d| at_path(d, path)).collect();
        assert_eq!(values(&view, &path_key(path)), Some(expected), "{path:?}");
    }
    assert_eq!(values(&view, "o"), None, "a field of subdocuments has no column of its own");
    // A path few documents hold, or under a subdocument the block keeps no column for, is
    // unknown.
    assert_eq!(values(&view, &path_key(&["o", "zz"])), None);
    // The top-level fields keep their places, the paths take none of them: but for the flag of
    // the paths, the block is the one written without the piece followed by the paths.
    let old = built(&docs).unwrap();
    let fields = payload.len() - extension_len(&payload);
    assert_eq!(old.len(), fields);
    assert_eq!((old[0], old[1] | NESTED), (payload[0], payload[1]));
    assert_eq!(old[2..], payload[2..fields]);
}

/// The bytes of the extension of a block with paths: what follows the top-level fields.
fn extension_len(payload: &[u8]) -> usize {
    let view = ColumnsView::parse(payload).unwrap();
    let mut without = payload.to_vec();
    without[1] &= !NESTED;
    let fields_only = (1..=payload.len())
        .find(|&cut| ColumnsView::parse(&without[..cut]).is_ok())
        .expect("the fields alone read");
    assert!(view.pieces().nested);
    payload.len() - fields_only
}

#[test]
fn a_block_without_the_piece_knows_paths_only_under_missing_fields_and_fields_of_scalars() {
    let docs = nested_docs();
    let view_bytes = built(&docs).unwrap();
    let view = ColumnsView::parse(&view_bytes).unwrap();
    assert_eq!(values(&view, &path_key(&["o", "a"])), None);
    let missing = Some(vec![None; docs.len()]);
    assert_eq!(values(&view, &path_key(&["n", "x"])), missing);
    assert_eq!(values(&view, &path_key(&["q", "r"])), missing);
}

#[test]
fn a_path_through_an_array_or_too_deep_has_no_column() {
    let mut docs: Vec<Document> =
        (0..4).map(|i| Document::new().with("o", Document::new().with("a", i))).collect();
    docs.push(Document::new().with("o", Value::Array(vec![Value::from(1)])));
    let payload = built_with(nested(), &docs).unwrap();
    let view = ColumnsView::parse(&payload).unwrap();
    assert_eq!(values(&view, &path_key(&["o", "a"])), None);
    assert_eq!(view.pieces(), Pieces::NONE, "no path kept: written as before");
    let mut deep = Document::new().with("e", 1);
    for step in ["d", "c", "b", "a"] {
        deep = Document::new().with(step, deep);
    }
    let payload = built_with(nested(), &[deep]).unwrap();
    let view = ColumnsView::parse(&payload).unwrap();
    assert_eq!(values(&view, &path_key(&["a", "b", "c", "d", "e"])), None);
    // A subdocument with a name twice leaves that path without a column.
    let mut twice = Document::new().with("x", 1);
    twice.push("x", 2);
    let payload = built_with(nested(), &[Document::new().with("o", twice)]).unwrap();
    let view = ColumnsView::parse(&payload).unwrap();
    assert_eq!(values(&view, &path_key(&["o", "x"])), None);
}

#[test]
fn a_block_keeps_at_most_its_cap_of_paths_the_most_held_first() {
    let docs: Vec<Document> = (0..4)
        .map(|i| {
            let mut o = Document::new();
            for p in 0..MAX_PATHS + 8 {
                // Path `pNN` is in every document, but the last eight only in three of four.
                if p < MAX_PATHS || i != 0 {
                    o.push(format!("p{p:02}"), p as i32);
                }
            }
            Document::new().with("o", o)
        })
        .collect();
    let payload = built_with(nested(), &docs).unwrap();
    let view = ColumnsView::parse(&payload).unwrap();
    for p in 0..MAX_PATHS {
        assert!(view.cells(&path_key(&["o", &format!("p{p:02}")])).is_some(), "p{p:02}");
    }
    assert!(view.cells(&path_key(&["o", &format!("p{MAX_PATHS:02}")])).is_none());
}

#[test]
fn damaged_paths_do_not_read() {
    let good = built_with(nested(), &nested_docs()).unwrap();
    for cut in 0..good.len() {
        assert!(ColumnsView::parse(&good[..cut]).is_err(), "cut at {cut}");
    }
    let ext = good.len() - extension_len(&good);
    let mut zero = good.clone();
    zero[ext] = 0;
    assert!(ColumnsView::parse(&zero).is_err(), "no path after the flag");
    let mut one_step = good.clone();
    one_step[ext + 1] = 1;
    assert!(ColumnsView::parse(&one_step).is_err(), "a path of one step");
}

fn dictionary() -> Pieces {
    Pieces { dictionary: true, ..Pieces::NONE }
}

#[test]
fn long_strings_keep_their_column_with_a_dictionary() {
    let long = |i: i32| format!("{}{}", "s".repeat(100), i % 3);
    let docs: Vec<Document> = (0..20)
        .map(|i| {
            let d = Document::new().with("n", i);
            match i % 5 {
                0 => d,
                1 => d.with("s", "short"),
                _ => d.with("s", long(i)),
            }
        })
        .collect();
    let payload = built_with(dictionary(), &docs).unwrap();
    assert_eq!(view_pieces(&payload), dictionary());
    let view = ColumnsView::parse(&payload).unwrap();
    let expected: Vec<Option<Value>> = docs.iter().map(|d| at_path(d, &["s"])).collect();
    assert_eq!(values(&view, "s"), Some(expected));
    // Four distinct strings, each once, and a byte of code for each value present.
    assert!(payload.len() < 4 * 102 + 16 + 120, "{} bytes", payload.len());
    let old = built(&docs).unwrap();
    assert_eq!(values(&ColumnsView::parse(&old).unwrap(), "s"), None, "without the piece");
}

#[test]
fn a_dictionary_keeps_only_strings_within_its_bounds() {
    let long = "x".repeat(MAX_CELL + 10);
    // A field with a long string and a number, too many distinct strings, too many bytes.
    let mixed = [Document::new().with("s", long.clone()), Document::new().with("s", 1)];
    let many: Vec<Document> =
        (0..=MAX_DICT_ENTRIES).map(|i| Document::new().with("s", format!("{long}{i}"))).collect();
    let huge: Vec<Document> =
        (0..3).map(|i| Document::new().with("s", format!("{i}{}", "h".repeat(30_000)))).collect();
    for docs in [&mixed[..], &many, &huge] {
        let p = built_with(dictionary(), docs).unwrap();
        assert_eq!(values(&ColumnsView::parse(&p).unwrap(), "s"), None);
        assert_eq!(view_pieces(&p), Pieces::NONE);
    }
    // More than 256 entries take codes of two bytes.
    let wider: Vec<Document> =
        (0..300).map(|i| Document::new().with("s", format!("{long}{i}"))).collect();
    let p = built_with(dictionary(), &wider).unwrap();
    let expected: Vec<Option<Value>> = wider.iter().map(|d| at_path(d, &["s"])).collect();
    assert_eq!(values(&ColumnsView::parse(&p).unwrap(), "s"), Some(expected));
}

#[test]
fn damaged_dictionaries_do_not_read() {
    let docs: Vec<Document> =
        (0..3).map(|i| Document::new().with("s", format!("{}{i}", "v".repeat(80)))).collect();
    let good = built_with(Pieces::ALL, &docs).unwrap();
    assert!(ColumnsView::parse(&good).is_ok());
    for cut in 0..good.len() {
        assert!(ColumnsView::parse(&good[..cut]).is_err(), "cut at {cut}");
    }
    let mut past = good.clone();
    *past.last_mut().unwrap() = 3;
    assert!(ColumnsView::parse(&past).is_err(), "a code past the entries");
    let mut width = good.clone();
    let w = good.len() - 4;
    assert_eq!(width[w], 1);
    width[w] = 3;
    assert!(ColumnsView::parse(&width).is_err(), "a width of three bytes");
}

#[test]
fn a_wide_block_names_more_fields_than_a_narrow_one() {
    let mut d = Document::new();
    for i in 0..300 {
        d.push(format!("f{i:03}"), i);
    }
    let wide = Pieces { wide: true, ..Pieces::NONE };
    let payload = built_with(wide, &[d.clone(), d]).unwrap();
    assert_eq!(view_pieces(&payload), wide);
    let view = ColumnsView::parse(&payload).unwrap();
    assert_eq!(values(&view, "f299"), Some(vec![Some(Value::Int32(299)); 2]));
    assert_eq!(values(&view, "absent"), Some(vec![None; 2]), "every name counted");
    let mut wider = Document::new();
    for i in 0..=MAX_NAMES_WIDE {
        wider.push(format!("g{i:04}"), 1);
    }
    let payload = built_with(wide, &[wider]).unwrap();
    let view = ColumnsView::parse(&payload).unwrap();
    assert!(view.cells(&format!("g{MAX_NAMES_WIDE:04}")).is_none());
    assert!(view.cells("absent").is_none());
    // A block with a name twice does not read, wide or not.
    let mut twice = Vec::new();
    put_varint(&mut twice, 1);
    twice.push(WIDE);
    put_varint(&mut twice, (MAX_NAMES + 1) as u64);
    for i in 0..=MAX_NAMES {
        let name = if i == MAX_NAMES { "n0".to_owned() } else { format!("n{i}") };
        put_varint(&mut twice, name.len() as u64);
        twice.extend(name.as_bytes());
        twice.push(WITHOUT);
    }
    assert!(ColumnsView::parse(&twice).is_err());
}

#[test]
fn a_writer_with_the_pieces_off_never_takes_the_path_of_the_pieces() {
    // MQLR row 5: flush and compaction with the pieces off check no piece per field.
    // Strings within MAX_CELL: a longer one would take a dictionary with the pieces on, and the
    // bytes of the two paths would differ by design.
    let docs: Vec<Document> =
        (0..40).map(|i| Document::new().with("a", i).with("s", "x".repeat(20))).collect();
    let before = added_with_pieces();
    let plain = built(&docs).unwrap();
    let with_bounds = built_with(bounds_piece(), &docs).unwrap();
    assert_eq!(added_with_pieces(), before, "the pieces off and the bounds only: the plain path");
    assert!(with_bounds.len() > plain.len(), "the bounds are still written");
    // Any piece that changes how a document goes in takes the other path, with the same bytes
    // for documents that use none of them.
    assert_eq!(built_with(Pieces::ALL, &docs).unwrap(), plain);
    assert_eq!(added_with_pieces(), before + 40);
}

#[test]
fn blocks_that_use_no_piece_are_written_as_before_the_pieces() {
    let docs = [
        Document::new().with("a", 1).with("s", "x".repeat(80)).with("o", Document::new()),
        Document::new().with("a", 2).with("s", 5).with("o", Value::Array(vec![])),
    ];
    // Every piece on, none used by these documents: the same bytes.
    assert_eq!(built_with(Pieces::ALL, &docs).unwrap(), built(&docs).unwrap());
    assert_eq!(Pieces::from_bits(Pieces::ALL.bits()), Some(Pieces::ALL));
    assert_eq!(Pieces::from_bits(1), None);
    assert!(Pieces::NONE.is_none() && !Pieces::ALL.is_none());
    assert_eq!(Pieces::NONE.union(nested()).union(dictionary()).bits(), NESTED | DICT);
    assert_eq!(path_key(&["a"]), "a");
    assert_eq!(path_key(&["a", "b"]), "a\0b");
}

fn bounds_piece() -> Pieces {
    Pieces { bounds: true, ..Pieces::NONE }
}

/// The oracle: the bounds of the values of `name` read cell by cell.
fn bounds_of_cells(view: &ColumnsView<'_>, name: &str) -> Bounds {
    let mut b = Bounds::default();
    for v in view.cells(name).unwrap().flatten() {
        b.add(&v);
    }
    b
}

#[test]
fn a_block_keeps_the_bounds_of_each_field_by_type_when_told_to() {
    let docs: Vec<Document> = (0..20)
        .map(|i| {
            let mut d = Document::new().with("n", i - 7);
            d.push(
                "x",
                match i % 5 {
                    0 => Value::Int64(i64::from(i) * 1_000),
                    1 => Value::Double(f64::from(i) / -3.0),
                    2 => Value::DateTime(1_700_000_000_000 + i64::from(i)),
                    3 => Value::String(format!("s{i:02}")),
                    _ => Value::Null,
                },
            );
            if i % 4 == 0 {
                d.push("b", i % 8 == 0);
            }
            if i == 3 {
                d.push("o", Value::ObjectId([3; 12]));
                d.push("f", f64::NAN);
            }
            d
        })
        .collect();
    let payload = built_with(bounds_piece(), &docs).unwrap();
    let view = ColumnsView::parse(&payload).unwrap();
    assert!(view.pieces().bounds);
    for name in ["n", "x", "b", "o", "f"] {
        assert_eq!(view.bounds(name), Some(bounds_of_cells(&view, name)), "{name}");
    }
    let n = view.bounds("n").unwrap();
    assert_eq!(n.ints, Some((-7, 12)));
    assert!(n.doubles.is_none() && !n.others && !n.nan);
    let x = view.bounds("x").unwrap();
    assert_eq!(x.ints, Some((0, 15_000)));
    assert_eq!(x.doubles, Some((-16.0 / 3.0, -1.0 / 3.0)));
    assert_eq!(x.dates, Some((1_700_000_000_002, 1_700_000_000_017)));
    assert_eq!(x.strings, Some(("s03".to_owned(), "s18".to_owned())));
    assert_eq!(view.bounds("b").unwrap().booleans, Some((false, true)));
    assert!(view.bounds("o").unwrap().others);
    assert!(view.bounds("f").unwrap().nan);
    // A field the block knows is missing everywhere has no value; one without a column, none.
    assert_eq!(view.bounds("absent"), Some(Bounds::default()));
    // Without the piece: no bounds, and the bytes of before.
    let plain = built(&docs).unwrap();
    assert_eq!(ColumnsView::parse(&plain).unwrap().bounds("n"), None);
    assert!(!view_pieces(&plain).bounds);
    assert_eq!(Pieces::from_bits(bounds_piece().bits()), Some(bounds_piece()));
    const { assert!(!Pieces::ALL.bounds, "not one of FR-058's pieces") };
}

#[test]
fn a_field_without_a_column_has_no_bounds_and_bad_bounds_refuse_the_block() {
    let docs = [
        Document::new().with("a", 1).with("o", Document::new().with("t", 1)),
        Document::new().with("a", 2).with("o", 3),
    ];
    let payload = built_with(bounds_piece(), &docs).unwrap();
    let view = ColumnsView::parse(&payload).unwrap();
    assert_eq!(view.bounds("o"), None, "a document: no column");
    assert_eq!(view.bounds("a").unwrap().ints, Some((1, 2)));
    // The ints' least value written after their greatest: refused.
    let mut bad = payload.clone();
    // The block ends `1 · kinds · min · max` for `a`, then `0` for `o`.
    let at = bad.len() - 1 - 16 - 1;
    assert_eq!(bad[at], 1, "the kinds of `a`: ints");
    bad[at + 1..at + 9].copy_from_slice(&5i64.to_le_bytes());
    assert!(ColumnsView::parse(&bad).is_err());
    // Cut short: refused.
    assert!(ColumnsView::parse(&payload[..payload.len() - 1]).is_err());
}

#[test]
fn a_block_keeps_its_least_and_greatest_nan_and_the_sign_of_its_zeros() {
    let negative_nan = f64::from_bits(0xfff8_0000_0000_0001);
    let positive_nan = f64::from_bits(0x7ff8_0000_0000_0002);
    let low_positive_nan = f64::from_bits(0x7ff8_0000_0000_0000);
    let values = [1.5, -0.0, positive_nan, negative_nan, 0.0, low_positive_nan, -2.0];
    let docs: Vec<Document> = values
        .iter()
        .enumerate()
        .map(|(i, v)| Document::new().with("f", *v).with("z", if i % 2 == 0 { -0.0 } else { 3.0 }))
        .collect();
    let payload = built_with(bounds_piece(), &docs).unwrap();
    let view = ColumnsView::parse(&payload).unwrap();
    let f = view.bounds("f").unwrap();
    assert_eq!(f, bounds_of_cells(&view, "f"));
    assert!(f.nan && f.nans_known());
    assert_eq!(f.nans, Some((negative_nan.to_bits(), positive_nan.to_bits())));
    assert_eq!(f.doubles, Some((-2.0, 1.5)));
    // The zeros keep their sign in the order of the bounds: -0.0 is the least of `z`.
    let z = view.bounds("z").unwrap();
    let (lo, hi) = z.doubles.unwrap();
    assert_eq!((lo.to_bits(), hi.to_bits()), ((-0.0_f64).to_bits(), 3.0_f64.to_bits()));
    assert!(!z.nan && z.nans.is_none());

    // Bounds that mark a NaN without its bits (an earlier writer) say there is one, not which;
    // merged with known ones they stay unknown.
    let mut earlier = Bounds { nan: true, ..Bounds::default() };
    assert!(!earlier.nans_known());
    earlier.merge(&f);
    assert!(earlier.nan && !earlier.nans_known());
    let mut known = Bounds::default();
    known.merge(&f);
    assert_eq!(known.nans, f.nans);
    known.merge(&Bounds { nan: true, ..Bounds::default() });
    assert!(!known.nans_known());

    // NaNs written that are not NaNs, or out of order: refused.
    let mut bad = payload.clone();
    // The section ends `2 · kinds · doubles · nans` for `f`, then `1 · kinds · doubles` for `z`.
    let z_at = payload.len() - 18;
    let tag = z_at - 34;
    assert_eq!((payload[tag], payload[tag + 1], payload[z_at]), (2, 2 | 4, 1));
    let nans_at = {
        let mut at = tag + 1;
        let read = Bounds::get(&payload, &mut at, true).unwrap();
        assert_eq!(read, f);
        at - 16
    };
    bad[nans_at..nans_at + 8].copy_from_slice(&1.0_f64.to_bits().to_le_bytes());
    assert!(ColumnsView::parse(&bad).is_err());
    let mut swapped = payload.clone();
    swapped[nans_at..nans_at + 8].copy_from_slice(&positive_nan.to_bits().to_le_bytes());
    swapped[nans_at + 8..nans_at + 16].copy_from_slice(&negative_nan.to_bits().to_le_bytes());
    assert!(ColumnsView::parse(&swapped).is_err());
}

/// The cells of a block, whichever way the column keeps its values (MQL review, row 3: which way
/// is fixed when the column is asked for, not at each cell): a plain column, a dictionary, a field
/// missing from every document, a nested path and a path under a missing field, all with every
/// piece on, give each document's value as the documents hold it.
#[test]
fn the_cells_of_each_kind_of_column_are_each_documents_values() {
    let docs: Vec<Document> = (0..13)
        .map(|i| {
            let mut d = Document::new().with("n", i).with("s", format!("{}{i:02}", "y".repeat(80)));
            if i % 2 == 0 {
                d.push("o", Document::new().with("a", i * 3));
            }
            d
        })
        .collect();
    let payload = built_with(Pieces::ALL, &docs).unwrap();
    let view = ColumnsView::parse(&payload).unwrap();
    assert!(view.pieces().dictionary && view.pieces().nested, "{:?}", view.pieces());
    let held = |name: &str| -> Vec<Option<Value>> {
        let steps: Vec<&str> = name.split('.').collect();
        docs.iter().map(|d| at_path(d, &steps)).collect()
    };
    assert_eq!(values(&view, "n"), Some(held("n")), "a plain column");
    assert_eq!(values(&view, "s"), Some(held("s")), "a dictionary");
    assert_eq!(values(&view, "absent"), Some(vec![None; docs.len()]), "missing everywhere");
    assert_eq!(values(&view, &path_key(&["o", "a"])), Some(held("o.a")), "a nested path");
    assert_eq!(
        values(&view, &path_key(&["absent", "a"])),
        Some(vec![None; docs.len()]),
        "a path under a missing field"
    );
    // Each kind read twice gives the same cells: the iterators hold their own place.
    assert_eq!(values(&view, "s"), values(&view, "s"));
}
