use super::*;

fn n(text: &str) -> Numeric {
    parse(text, -1).unwrap()
}

#[test]
fn texts_take_bases_exponents_and_underscores() {
    for (text, value) in [
        ("0x_FFFF_FFFF_FFFF_FFFF_FFFF", "1208925819614629174706175"),
        ("-0b1001_0101_1001", "-2393"),
        ("  .000_000_000_123e-1_1  ", "0.00000000000000000000123"),
        ("12_000_000_000", "12000000000"),
        ("1e-3", "0.001"),
        ("-iNf", "-Infinity"),
        ("0.0", "0.0"),
        ("-0.00", "0.00"),
    ] {
        assert_eq!(n(text).to_text(), value, "{text}");
        assert_eq!(Numeric::from_bytes(&n(text).to_bytes()).unwrap(), n(text), "{text}");
    }
    for bad in
        ["", " ", "1__2", "_1", "1_", "1e", ".", "0x", "5.0.0", "1 2", "+NaN", "0b12", "1._5"]
    {
        assert_eq!(parse(bad, -1).unwrap_err().code, states::INVALID_TEXT_REPRESENTATION, "{bad}");
    }
    assert_eq!(parse("1e2000000000", -1).unwrap_err().code, states::NUMERIC_VALUE_OUT_OF_RANGE);
}

#[test]
fn a_column_rounds_to_its_scale_and_says_what_it_can_hold() {
    let typmod = make_typmod(3, 2).unwrap();
    assert_eq!(parse("9.994", typmod).unwrap().to_text(), "9.99");
    let error = parse("9.995", typmod).unwrap_err();
    assert_eq!(
        error.fields.detail.as_deref(),
        Some("A field with precision 3, scale 2 must round to an absolute value less than 10^1.")
    );
    assert_eq!(typmod_parts(make_typmod(3, -6).unwrap()), Some((3, -6)));
    assert!(make_typmod(1001, 0).is_err() && make_typmod(1, 1001).is_err());
}

#[test]
fn quotients_multiply_back() {
    let mut seed = 7u64;
    let mut next = move |below: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % below
    };
    for _ in 0..3000 {
        let mut number = |most: u64| {
            let digits: String =
                (0..=next(most)).map(|_| char::from(b'0' + next(10) as u8)).collect();
            n(&format!("{digits}e-{}", next(30)))
        };
        let (a, b) = (number(90), number(50));
        if b.is_zero() {
            continue;
        }
        let quotient = div_var(&a, &b, 40, false).unwrap();
        let rest = sub_var(&a, &mul_var(&b, &quotient, b.dscale + 40));
        let unit = mul_var(&b, &n("1e-40"), b.dscale + 40);
        assert!(
            !rest.negative && compare(&rest, &unit).is_lt(),
            "{} / {}",
            a.to_text(),
            b.to_text()
        );
        let root = sqrt_var(&a, 30).unwrap();
        let gap = sub_var(&a, &mul_var(&root, &root, 60));
        let most = mul_var(&add_var(&root, &Numeric::one()), &n("2e-30"), 60);
        assert!(compare(&gap.abs(), &most).is_le());
    }
}
