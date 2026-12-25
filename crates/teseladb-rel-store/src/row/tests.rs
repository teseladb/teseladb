use teseladb_rel_core::{Attribute, TupleDesc};
use teseladb_rel_testkit::Kit;

use super::*;

const HEAD: Head = Head { xid: 700, number: 42 };

fn column(storage: Storage, length: i16) -> Column {
    Column::of(ElementLayout { length, align: 1, storage })
}

/// Text that does not get smaller.
fn noise(length: usize) -> Vec<u8> {
    let mut seed = 9u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 24) as u8
    };
    (0..length).map(|_| next()).collect()
}

fn encode(kit: &mut Kit, format: &RowFormat, row: &Row) -> Encoded {
    let mut number = 10;
    let mut next = |_: &mut Session| {
        number += 1;
        Ok(number)
    };
    format.encode(&mut kit.session, HEAD, row, &mut next).unwrap()
}

fn decode(kit: &mut Kit, format: &RowFormat, row: &Encoded) -> SqlResult<(Head, Row)> {
    let mut fetch = |_: &mut Session, e: External| {
        let found = row.external.iter().find(|(n, _)| *n == e.number);
        Ok(found.map(|(_, b)| b.clone()).unwrap_or_default())
    };
    format.decode(&mut kit.session, &row.bytes, &|_| true, &mut fetch)
}

#[test]
fn every_kind_of_value_comes_back() {
    let mut kit = Kit::new(&[]);
    let columns = [
        (Storage::Bool, 1, Datum::from(true)),
        (Storage::Char, 1, b'x'.into()),
        (Storage::Int2, 2, (-3i16).into()),
        (Storage::Int4, 4, (-70_000).into()),
        (Storage::Int8, 8, i64::MIN.into()),
        (Storage::Oid, 4, Oid(u32::MAX).into()),
        (Storage::Float4, 4, 1.5f32.into()),
        (Storage::Float8, 8, (-0.0f64).into()),
        (Storage::Name, 64, "relname".into()),
        (Storage::Bytes, 16, Datum::bytes([7; 16])),
        (Storage::Bytes, -1, "text".into()),
        (Storage::Bytes, -2, "cstring".into()),
    ];
    let format = RowFormat::new(columns.iter().map(|(s, n, _)| column(*s, *n)).collect());
    let row = Row(columns.iter().map(|(_, _, v)| Some(v.clone())).collect());
    let bytes = encode(&mut kit, &format, &row);
    assert_eq!(decode(&mut kit, &format, &bytes).unwrap(), (HEAD, row.clone()));
    let nulls = Row(vec![None; columns.len()]);
    let bytes = encode(&mut kit, &format, &nulls);
    assert_eq!(decode(&mut kit, &format, &bytes).unwrap().1, nulls);
    // A value of the wrong length does not go in.
    let wrong = row.with(10, Some(Datum::bytes([7; 3])));
    let mut number = |_: &mut Session| Ok(1);
    assert!(format.encode(&mut kit.session, HEAD, &wrong, &mut number).is_err());
}

#[test]
fn a_row_older_than_its_columns_has_what_they_say() {
    let mut kit = Kit::new(&[]);
    let mut columns = vec![column(Storage::Int4, 4), column(Storage::Int4, 4)];
    let row = Row(vec![Some(1.into()), Some(2.into())]);
    let bytes = encode(&mut kit, &RowFormat::new(columns.clone()), &row);
    columns[0].dropped = true;
    columns.push(column(Storage::Int4, 4));
    columns.push(Column { missing: Some(9.into()), ..column(Storage::Int4, 4) });
    let format = RowFormat::new(columns);
    let (_, read) = decode(&mut kit, &format, &bytes).unwrap();
    assert_eq!(read, Row(vec![None, Some(2.into()), None, Some(9.into())]));
    // Once written with a null, the column has the null.
    let bytes = encode(&mut kit, &format, &Row(vec![Some(1.into())]));
    assert_eq!(decode(&mut kit, &format, &bytes).unwrap().1, Row(vec![None; 4]));
}

#[test]
fn a_column_of_the_key_and_one_not_asked_for_come_as_nulls() {
    let mut kit = Kit::new(&[]);
    let mut columns = vec![column(Storage::Int4, 4), column(Storage::Bytes, -1)];
    columns[0].kind = Kind::InKey;
    let format = RowFormat::new(columns);
    let row = encode(&mut kit, &format, &Row(vec![Some(1.into()), Some("a".into())]));
    assert_eq!(decode(&mut kit, &format, &row).unwrap().1.0, [None, Some("a".into())]);
    let mut fetch = |_: &mut Session, _: External| Ok(Vec::new());
    let read = format.decode(&mut kit.session, &row.bytes, &|_| false, &mut fetch).unwrap();
    assert_eq!(read.1.0, [None, None]);
}

#[test]
fn large_columns_are_compressed_and_moved_away() {
    let mut kit = Kit::new(&[]);
    let mut columns = vec![column(Storage::Bytes, -1); 5];
    columns[1].method = Method::Pglz;
    columns[2].strategy = b'e';
    columns[3].strategy = b'p';
    columns[4].strategy = b'm';
    let format = RowFormat::new(columns);
    let text = |n: usize| Some(Datum::text("abcdefgh".repeat(n)));
    // Small enough: as it is.
    let row = Row(vec![text(20), None, None, None, None]);
    let bytes = encode(&mut kit, &format, &row);
    assert_eq!(format.method(&bytes.bytes, 0).unwrap(), None);

    let noise = Some(Datum::from(noise(200_000)));
    let row = Row(vec![text(1000), text(1001), text(10_000), text(9000), text(2000)]);
    let bytes = encode(&mut kit, &format, &row);
    let methods: Vec<_> = (0..5).map(|i| format.method(&bytes.bytes, i).unwrap()).collect();
    let (lz4, pglz) = (Some(Method::Lz4), Some(Method::Pglz));
    assert_eq!(methods, [lz4, pglz, None, None, lz4]);
    assert_eq!(bytes.external.len(), 1);
    assert_eq!(decode(&mut kit, &format, &bytes).unwrap().1, row);

    let row = Row(vec![noise.clone(), noise.clone(), noise.clone(), noise, None]);
    let bytes = encode(&mut kit, &format, &row);
    let apart: Vec<u64> =
        format.externals(&bytes.bytes).unwrap().iter().map(|e| e.number).collect();
    assert_eq!(apart, [11, 12, 13]);
    assert_eq!(decode(&mut kit, &format, &bytes).unwrap().1, row);
    // A value apart that is not whole is not given.
    let cut = Encoded { external: Vec::new(), ..bytes };
    assert_eq!(decode(&mut kit, &format, &cut).unwrap_err().code, states::DATA_CORRUPTED);
}

#[test]
fn the_format_comes_from_the_catalogs() {
    let mut kit = Kit::new(&[]);
    let desc = TupleDesc::new(vec![
        Attribute::new("a", pg_type::INT4OID, -1, Oid::INVALID),
        Attribute::new("b", pg_type::TEXTOID, -1, Oid::INVALID),
    ]);
    let class = kit.session.relation(Oid(1259)).unwrap();
    let rel = Relation { desc: desc.into(), oid: Oid(70_000), ..(*class).clone() };
    let format = RowFormat::of(&mut kit.session, &rel, &[1]).unwrap();
    assert_eq!(format.kinds(), [Kind::InKey, Kind::Var]);
    assert_eq!((format.columns[1].strategy, format.columns[1].method), (b'x', Method::Pglz));
    assert_eq!(Method::of(0, Some("pglz")).name(), "pglz");
    assert_eq!(Method::of(b'l', Some("pglz")).name(), "lz4");
}

#[test]
fn the_old_compression_gives_back_its_input() {
    let mut inputs: Vec<Vec<u8>> = [32, 127, 255, 511, 1023, 5000, 100_000]
        .iter()
        .map(|n| (0..*n).map(|i| b"the same words "[(i * i / 7) % 15]).collect())
        .collect();
    inputs.push(vec![b'a'; 1_000_000]);
    inputs.push([noise(900), noise(900), "zyx".repeat(4000).into_bytes()].concat());
    for input in inputs {
        let Some(bytes) = pglz::compress(&input) else { continue };
        assert!(bytes.len() < input.len() * 3 / 4);
        assert_eq!(pglz::decompress(&bytes, input.len()).as_ref(), Some(&input));
        assert!(pglz::decompress(&bytes, input.len() + 1).is_none());
        assert!(pglz::decompress(&bytes[..bytes.len() - 1], input.len()).is_none());
    }
    assert!(pglz::compress(&[0; 31]).is_none() && pglz::compress(&noise(4000)).is_none());
    // A copy from before the beginning.
    assert!(pglz::decompress(&[1, 0, 1], 3).is_none());
}

/// The sizes, with the header of eight bytes, and the bytes of the first one, come from the reference.
#[test]
fn the_old_compression_gives_the_bytes_of_the_reference() {
    let text = |n: u64, f: fn(u64) -> u64| (0..n).map(|i| b'a' + f(i) as u8).collect::<Vec<u8>>();
    let squares = |i: u64| i * i / 7 % 15;
    let cubes = |i: u64| i * i * i / 11 % 5;
    for (n, size) in [(2100, 147), (3000, 156), (5000, 178), (9000, 225), (30_000, 466)] {
        assert_eq!(pglz::compress(&text(n, squares)).unwrap().len() + 8, size, "{n}");
    }
    for (n, size) in [(2100, 95), (5000, 130), (20_000, 301)] {
        assert_eq!(pglz::compress(&text(n, cubes)).unwrap().len() + 8, size, "{n}");
    }
    let bytes = pglz::compress(&text(2100, cubes)).unwrap();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let literals = "006161616361626562006262616263656562006362616463626462006261636561636564006463646362\
                    65646300646161636565646480646164656365650f37ff";
    let copies = "7f0f37ff0f37ff0f37ff0f37ff0f37ff0f37ff0f3774";
    assert_eq!(hex, format!("{literals}{copies}"));
}
