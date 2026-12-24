//! The functions of dates and times that keep a state, read the clock or give rows, which the vectors do not call. What
//! they have to answer comes from the reference.

use std::rc::Rc;

use teseladb_rel_core::fmgr::{AggState, FnInfo, FnState};
use teseladb_rel_core::ids::pg_type::*;
use teseladb_rel_core::row::Attribute;
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlResult, TupleDesc, record};
use teseladb_rel_testkit::Kit;
use teseladb_rel_types::datetime::Interval;
use teseladb_rel_types::{date, interval, time, timestamp, vector};

/// 2026-12-24 12:00:00 in UTC.
const NOW: i64 = 851_428_800_000_000;

fn table() -> FnTable {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    table
}

fn kit() -> Kit {
    let mut kit = Kit::with_table(table());
    kit.session.guc.set("timezone", "America/New_York");
    kit.session.guc.set("datestyle", "ISO, MDY");
    kit.clock.set(NOW);
    kit
}

type Value = Option<Datum>;

fn call(s: &mut Session, name: &str, args: &[Value], state: &mut FnState) -> SqlResult<Value> {
    let info = FnInfo {
        oid: Oid(1),
        name: Rc::from(name),
        source: Rc::from(name),
        language: Oid(12),
        strict: false,
        returns_set: false,
        arg_types: vec![],
        result_type: Oid::INVALID,
        variadic: false,
        function: table().get(name),
    };
    s.invoke(&mut FnCall { args, collation: Oid::INVALID, info: &info, state })
}

fn once(s: &mut Session, name: &str, args: &[Value]) -> SqlResult<Value> {
    call(s, name, args, &mut FnState::default())
}

fn error<T: std::fmt::Debug>(result: SqlResult<T>) -> String {
    let error = result.unwrap_err();
    format!("{} {}", error.code.as_str(), error.message)
}

fn local(s: &mut Session, text: &str) -> Value {
    Some(timestamp::parse(s, text, -1, false).unwrap().into())
}

fn zoned(s: &mut Session, text: &str) -> Value {
    Some(timestamp::parse(s, text, -1, true).unwrap().into())
}

fn span(s: &mut Session, text: &str) -> Value {
    Some(interval::parse(s, text, -1).unwrap().into())
}

/// The first values of a function that gives several, and the error that stops them.
fn rows(s: &mut Session, name: &str, args: &[Value], state: &mut FnState) -> (Vec<Datum>, String) {
    let mut rows = vec![];
    loop {
        match call(s, name, args, state) {
            Ok(_) if state.set.done => return (rows, String::new()),
            Ok(row) => rows.push(row.unwrap()),
            Err(e) => return (rows, e.message.to_string()),
        }
    }
}

fn series(from: &str, to: &str, step: &str, zone: Option<&str>) -> String {
    let mut kit = kit();
    let s = &mut kit.session;
    let has_zone = zone.is_some();
    let read = if has_zone { zoned } else { local };
    let mut args = vec![read(s, from), read(s, to), span(s, step)];
    let name = match zone {
        None => "generate_series_timestamp",
        Some("") => "generate_series_timestamptz",
        Some(zone) => {
            args.push(Some(zone.into()));
            "generate_series_timestamptz_at_zone"
        }
    };
    let (values, error) = rows(s, name, &args, &mut FnState::default());
    let value = |v: &Datum| timestamp::to_text(s, v.as_i64().unwrap(), has_zone).unwrap();
    let mut texts: Vec<String> = values.iter().map(value).collect();
    texts.extend(Some(error).filter(|e| !e.is_empty()));
    texts.join(", ")
}

#[test]
fn a_series_goes_by_the_calendar_of_its_zone() {
    assert_eq!(
        series("2020-01-31", "2020-05-01", "1 mon", None),
        "2020-01-31 00:00:00, 2020-02-29 00:00:00, 2020-03-29 00:00:00, 2020-04-29 00:00:00"
    );
    assert_eq!(
        series("2020-01-01", "2019-12-30", "-1 day", None),
        "2020-01-01 00:00:00, 2019-12-31 00:00:00, 2019-12-30 00:00:00"
    );
    assert_eq!(series("2020-01-01", "2019-12-30", "1 day", None), "");
    assert_eq!(
        series("2022-10-29 12:00", "2022-11-08 0:00", "3 days", Some("")),
        "2022-10-29 12:00:00-04, 2022-11-01 12:00:00-04, 2022-11-04 12:00:00-04, 2022-11-07 12:00:00-05"
    );
    assert_eq!(
        series("2022-10-28 00:00+02", "2022-11-01 0:00+01", "1 day", Some("Europe/Madrid")),
        "2022-10-27 18:00:00-04, 2022-10-28 18:00:00-04, 2022-10-29 18:00:00-04, 2022-10-30 19:00:00-04, \
         2022-10-31 19:00:00-04"
    );
}

#[test]
fn a_series_says_what_is_wrong_with_it() {
    let from = |step, zone| series("2020-01-01", "infinity", step, zone);
    assert_eq!(from("0", None), "step size cannot equal zero");
    assert_eq!(from("infinity", None), "step size cannot be infinite");
    assert_eq!(from("1 day", Some("nowhere")), "time zone \"nowhere\" not recognized");
    // The value after the last one fails when it is computed, with the one before it.
    assert_eq!(
        series("294276-12-30", "infinity", "1 day", None),
        "294276-12-30 00:00:00, timestamp out of range"
    );
}

fn aggregate() -> FnState {
    let agg = AggState { internal: None, input_types: vec![], direct_args: 0, window: false };
    FnState { agg: Some(agg), ..FnState::default() }
}

fn accumulate(s: &mut Session, state: &mut FnState, name: &str, value: &str) -> SqlResult<Value> {
    let value = if value.is_empty() { None } else { span(s, value) };
    call(s, name, &[None, value], state)
}

/// The average and the sum of a state.
fn totals(s: &mut Session, state: &mut FnState) -> SqlResult<String> {
    let mut texts = vec![];
    for name in ["interval_avg", "interval_sum"] {
        let value = call(s, name, &[None], state)?;
        let text = value.map(|v| once(s, "interval_out", &[Some(v)])).transpose()?.flatten();
        texts.push(text.map_or("NULL".into(), |t| t.as_str().unwrap().to_owned()));
    }
    Ok(texts.join("|"))
}

fn total(values: &[&str]) -> SqlResult<String> {
    let (mut kit, mut state) = (kit(), aggregate());
    for value in values {
        accumulate(&mut kit.session, &mut state, "interval_avg_accum", value)?;
    }
    totals(&mut kit.session, &mut state)
}

#[test]
fn intervals_have_a_sum_and_an_average() {
    let values = ["1 day", "", "2 mons 3 days 04:05:06", "-7 hours"];
    assert_eq!(total(&values).unwrap(), "21 days 07:01:42|2 mons 4 days -02:54:54");
    assert_eq!(total(&["1 day", "infinity"]).unwrap(), "infinity|infinity");
    assert_eq!(total(&["1 day", "-infinity"]).unwrap(), "-infinity|-infinity");
    assert_eq!(total(&[""]).unwrap(), "NULL|NULL");
    assert_eq!(error(total(&["-infinity", "infinity"])), "22008 interval out of range");
    assert_eq!(error(total(&["2147483647 days", "1 day"])), "22008 interval out of range");
}

#[test]
fn a_window_takes_out_the_intervals_that_leave_it() {
    let (mut kit, mut state) = (kit(), aggregate());
    let s = &mut kit.session;
    let mut told = vec![];
    let values = ["1 day", "infinity", "3 days", "5 hours"];
    for (n, value) in values.into_iter().enumerate() {
        if n > 1 {
            accumulate(s, &mut state, "interval_avg_accum_inv", values[n - 2]).unwrap();
        }
        accumulate(s, &mut state, "interval_avg_accum", value).unwrap();
        told.push(totals(s, &mut state).unwrap());
    }
    let expected =
        ["1 day|1 day", "infinity|infinity", "infinity|infinity", "1 day 14:30:00|3 days 05:00:00"];
    assert_eq!(told, expected);
}

#[test]
fn the_state_of_a_sum_goes_to_another_process() {
    let (mut kit, mut one, mut two) = (kit(), aggregate(), aggregate());
    let s = &mut kit.session;
    accumulate(s, &mut one, "interval_avg_accum", "1 day").unwrap();
    accumulate(s, &mut two, "interval_avg_accum", "3 days 01:00").unwrap();
    let bytes = call(s, "interval_avg_serialize", &[None], &mut two).unwrap();
    let mut read = aggregate();
    call(s, "interval_avg_deserialize", &[bytes, None], &mut read).unwrap();
    one.extra = read.agg.unwrap().internal;
    call(s, "interval_avg_combine", &[None, None], &mut one).unwrap();
    assert_eq!(totals(s, &mut one).unwrap(), "2 days 00:30:00|4 days 01:00:00");
}

/// The rows of one of the views of the zones, as texts.
fn view(name: &str, is_named: bool) -> Vec<String> {
    let mut kit = kit();
    let s = &mut kit.session;
    let mut types = vec![TEXTOID; if is_named { 2 } else { 1 }];
    types.extend([INTERVALOID, BOOLOID]);
    let column = |t: &Oid| Attribute::new("c", *t, -1, Oid::INVALID);
    let desc = record::bless(s, &TupleDesc::new(types.iter().map(column).collect()));
    let mut state = FnState::default();
    state.set.desc = Some(desc);
    let (values, error) = rows(s, name, &[], &mut state);
    assert_eq!(error, "");
    let mut texts = vec![];
    for value in values {
        let row = record::deform(s, &value).unwrap().1;
        let shown = row.0.into_iter().flatten().zip(&types).map(|(value, of)| match *of {
            INTERVALOID => {
                let text = once(s, "interval_out", &[Some(value)]).unwrap().unwrap();
                text.as_str().unwrap().to_owned()
            }
            BOOLOID => value.as_bool().unwrap().to_string(),
            _ => value.as_str().unwrap().to_owned(),
        });
        texts.push(shown.collect::<Vec<_>>().join("|"));
    }
    texts
}

#[test]
fn the_zones_and_their_abbreviations_are_listed() {
    let zones = view("pg_timezone_names", true);
    let expected = [
        "America/New_York|EST|-05:00:00|false",
        "Asia/Kolkata|IST|05:30:00|false",
        "Europe/Madrid|CET|01:00:00|false",
        "UTC|UTC|00:00:00|false",
    ];
    for zone in expected {
        assert!(zones.iter().any(|z| z == zone), "{zone}");
    }
    let mut own = view("pg_timezone_abbrevs_zone", false);
    own.sort();
    let expected = [
        "EDT|-04:00:00|true",
        "EPT|-04:00:00|true",
        "EST|-05:00:00|false",
        "EWT|-04:00:00|true",
        "LMT|-04:56:02|false",
    ];
    assert_eq!(own, expected);
    let set = view("pg_timezone_abbrevs_abbrevs", false);
    let expected = [
        "ACST|09:30:00|false",
        "CEST|02:00:00|true",
        "EDT|-04:00:00|true",
        "IST|02:00:00|false",
        "MSK|03:00:00|false",
        "ZULU|00:00:00|false",
    ];
    for abbreviation in expected {
        assert!(set.iter().any(|a| a == abbreviation), "{abbreviation}");
    }
    // The view adds EPT, EWT and LMT of the zone to the ones of the set.
    assert_eq!(set.len(), 195);
}

#[test]
fn a_uuid_can_have_the_instant_of_another_day() {
    let mut kit = kit();
    let s = &mut kit.session;
    let mut of = |shift: &str| {
        let shift = span(s, shift);
        let value = once(s, "uuidv7_interval", &[shift])?;
        let at = once(s, "uuid_extract_timestamp", &[value])?.unwrap();
        timestamp::to_text(s, at.as_i64()?, true)
    };
    assert_eq!(of("-1 day").unwrap(), "2026-12-23 07:00:00-05");
    assert_eq!(error(of("infinity")), "22008 interval out of range for UUID version 7");
    assert_eq!(error(of("-100 years")), "22008 timestamp out of range for UUID version 7");
    assert_eq!(error(of("100000 years")), "22008 timestamp out of range for UUID version 7");
}

fn typmod(name: &str, values: &[&str]) -> (SqlResult<i32>, Vec<String>) {
    let mut kit = kit();
    let array = vector::array(CSTRINGOID, values.to_vec()).unwrap();
    let result = once(&mut kit.session, name, &[Some(array)]);
    let notices = kit.notices.borrow().iter().map(|n| n.message.to_string()).collect();
    (result.map(|v| v.unwrap().as_i32().unwrap()), notices)
}

#[test]
fn a_type_has_six_decimals_at_most() {
    let (value, notices) = typmod("timestamptypmodin", &["7"]);
    assert_eq!(value.unwrap(), 6);
    assert_eq!(notices, ["TIMESTAMP(7) precision reduced to maximum allowed, 6"]);
    let (value, notices) = typmod("timetztypmodin", &["8"]);
    assert_eq!(value.unwrap(), 6);
    assert_eq!(notices, ["TIME(8) WITH TIME ZONE precision reduced to maximum allowed, 6"]);
    let (value, notices) = typmod("intervaltypmodin", &["32767", "9"]);
    assert_eq!(value.unwrap(), 0x7fff << 16 | 6);
    assert_eq!(notices, ["INTERVAL(9) precision reduced to maximum allowed, 6"]);

    assert_eq!(typmod("timetztypmodin", &["3"]).0.unwrap(), 3);
    assert_eq!(typmod("intervaltypmodin", &["32767"]).0.unwrap(), -1);
    assert_eq!(typmod("intervaltypmodin", &["4", "3"]).0.unwrap(), 262_147);
    assert_eq!(typmod("intervaltypmodin", &["4"]).0.unwrap(), 327_679);

    let bad = |name, values: &[&str]| error(typmod(name, values).0);
    assert_eq!(bad("timestamptypmodin", &["1", "2"]), "22023 invalid type modifier");
    assert_eq!(bad("timetypmodin", &["-3"]), "22023 TIME(-3) precision must not be negative");
    assert_eq!(bad("intervaltypmodin", &["5"]), "22023 invalid INTERVAL type modifier");
    assert_eq!(
        bad("intervaltypmodin", &["4", "-3"]),
        "22023 INTERVAL(-3) precision must not be negative"
    );
}

#[test]
fn the_clock_is_read_in_the_zone_of_the_session() {
    let mut kit = kit();
    let s = &mut kit.session;
    let today = date::current(s).unwrap();
    assert_eq!(date::to_text(s, today).unwrap(), "2026-12-24");
    let now = time::current(s, -1).unwrap();
    assert_eq!(time::to_text(s, now.time, Some(now.west)).unwrap(), "07:00:00-05");
    for (has_zone, expected) in [(true, "2026-12-24 07:00:00-05"), (false, "2026-12-24 07:00:00")] {
        let now = timestamp::current(s, 0, has_zone).unwrap();
        assert_eq!(timestamp::to_text(s, now, has_zone).unwrap(), expected);
    }
    let text = once(s, "timeofday", &[]).unwrap().unwrap();
    assert_eq!(text.as_str().unwrap(), "Thu Dec 24 07:00:00.000000 2026 EST");
    for name in ["now", "statement_timestamp", "clock_timestamp"] {
        assert_eq!(once(s, name, &[]).unwrap(), Some(NOW.into()));
    }
}

#[test]
fn what_does_not_fit_in_the_other_type_is_its_extreme() {
    let mut kit = kit();
    let s = &mut kit.session;
    let last = date::parse(s, "5874897-12-31").unwrap();
    assert_eq!(date::to_timestamp(last), Err(i64::MAX));
    assert_eq!(date::to_timestamp_zoned(s, last).unwrap(), Err(i64::MAX));
    assert_eq!(date::to_timestamp(i32::MIN), Ok(i64::MIN));
    let end = timestamp::parse(s, "294276-12-31 23:59:59", -1, false).unwrap();
    assert_eq!(timestamp::to_zoned(s, end).unwrap(), Err(i64::MAX));
    let start = timestamp::parse(s, "4714-11-24 00:00:00+00 BC", -1, true).unwrap();
    assert_eq!(timestamp::to_local(s, start).unwrap(), Err(i64::MIN));
    assert_eq!(date::from_timestamp(i64::MAX), Ok(i32::MAX));
    assert_eq!(date::from_timestamp(0), Ok(0));
    assert_eq!(date::from_timestamp_zoned(s, 0).unwrap(), Ok(-1));
    assert_eq!(Interval::LATE.negated().unwrap(), Interval::EARLY);
}

/// A text and a format, with the type, the modifier, the seconds west of UTC and the text of what they give.
const PARSED: [(&str, &str, Oid, i32, i32, &str); 11] = [
    ("10-03-2017", "dd-mm-yyyy", DATEOID, -1, 0, "2017-03-10"),
    ("10-03", "dd-mm", DATEOID, -1, 0, "0001-03-10 BC"),
    ("10-03-2017 12:34", "dd-mm-yyyy HH24:MI", TIMESTAMPOID, -1, 0, "2017-03-10 12:34:00"),
    (
        "10-03-2017 12:34 +05:20",
        "dd-mm-yyyy HH24:MI TZH:TZM",
        TIMESTAMPTZOID,
        -1,
        -19_200,
        "2017-03-10 02:14:00-05",
    ),
    (
        "10-03-2017 12:34 -05",
        "dd-mm-yyyy HH24:MI TZH",
        TIMESTAMPTZOID,
        -1,
        18_000,
        "2017-03-10 12:34:00-05",
    ),
    ("12:34:56", "HH24:MI:SS", TIMEOID, -1, 0, "12:34:56"),
    ("12:34:56 +05:20", "HH24:MI:SS TZH:TZM", TIMETZOID, -1, -19_200, "12:34:56+05:20"),
    ("12:34:56.789", "HH24:MI:SS.FF2", TIMEOID, 2, 0, "12:34:56.79"),
    ("12:34:56.789 -05:30", "HH24:MI:SS.FF2 TZH:TZM", TIMETZOID, 2, 19_800, "12:34:56.79-05:30"),
    (
        "2017-03-10 12:34:56.789",
        "yyyy-mm-dd HH24:MI:SS.FF1",
        TIMESTAMPOID,
        1,
        0,
        "2017-03-10 12:34:56.8",
    ),
    (
        "10-03-2017T12:34:56",
        "dd-mm-yyyy\"T\"HH24:MI:SS",
        TIMESTAMPOID,
        -1,
        0,
        "2017-03-10 12:34:56",
    ),
];

const NOT_PARSED: [(&str, &str, &str); 12] = [
    (
        "10-03-2017 12:34",
        "dd-mm-yyyy",
        "22007 trailing characters remain in input string after datetime format",
    ),
    (
        "10-03-2017 12:34",
        "dd-mm-yyyy HH24:MI TZH",
        "22007 input string is too short for datetime format",
    ),
    ("12:34", "HH24:MI TZH", "22007 input string is too short for datetime format"),
    ("2017-03-10", "yyyy-mm-dd HH24", "22007 input string is too short for datetime format"),
    ("10-03-2017t12:34:56", "dd-mm-yyyy\"T\"HH24:MI:SS", "22007 unmatched format character \"T\""),
    ("10/03/2017", "dd-mm-yyyy", "22007 unmatched format separator \"-\""),
    ("aaaa", "HH24", "22007 invalid value \"aa\" for \"HH24\""),
    ("12:34", "aaa", "22007 invalid datetime format separator: \"a\""),
    ("2017 +05", "yyyy TZH", "22007 datetime format is zoned but not timed"),
    ("+05", "TZH", "22007 datetime format is not dated and not timed"),
    ("99-03-2017", "dd-mm-yyyy", "22008 date/time field value out of range: \"99-03-2017\""),
    ("x", "\"x\"", "22007 datetime format is not dated and not timed"),
];

#[test]
fn a_format_says_the_type_of_a_text() {
    let mut kit = kit();
    let s = &mut kit.session;
    let args =
        |text: &str, format: &str| [Some(text.into()), Some(format.into()), Some(true.into())];
    for (text, format, type_oid, type_mod, west, shown) in PARSED {
        let mut state = FnState::default();
        let value = call(s, "parse_datetime", &args(text, format), &mut state).unwrap();
        let about = state.extra.unwrap().downcast::<(Oid, i32, i32)>().unwrap();
        assert_eq!(*about, (type_oid, type_mod, west), "{text}");
        let output = s.type_info(type_oid).unwrap().io[1];
        let value = s.call(output, Oid::INVALID, &[value]).unwrap().unwrap();
        assert_eq!(value.as_str().unwrap(), shown);
    }
    for (text, format, message) in NOT_PARSED {
        assert_eq!(error(once(s, "parse_datetime", &args(text, format))), message, "{text}");
    }
}

#[test]
fn an_error_of_a_text_with_a_format_can_be_soft_but_not_one_of_the_format() {
    let mut kit = kit();
    let s = &mut kit.session;
    let mut run = |text: &str, format: &str| {
        let mut state = FnState { soft_error: Some(None), ..FnState::default() };
        let args = [Some(text.into()), Some(format.into()), Some(true.into())];
        (call(s, "parse_datetime", &args, &mut state), state)
    };
    let (value, state) = run("10/03/2017", "dd-mm-yyyy");
    assert_eq!(value.unwrap(), None);
    let message = "22007 unmatched format separator \"-\"";
    assert_eq!(error::<Value>(Err(state.soft_error.unwrap().unwrap())), message);
    assert!(run("12:34", "aaa").0.is_err());
}

#[test]
fn a_format_has_a_zone_if_one_of_its_fields_is_of_it() {
    let mut kit = kit();
    let formats =
        [("yyyy TZH", true), ("HH24 OF", true), ("TZ", true), ("yyyy \"TZ\"", false), ("", false)];
    for (format, has_zone) in formats {
        let answer = once(&mut kit.session, "datetime_format_has_tz", &[Some(format.into())]);
        assert_eq!(answer.unwrap(), Some(has_zone.into()), "{format}");
    }
}

#[test]
fn digits_that_go_together_are_a_date_an_hour_or_a_year() {
    let mut kit = kit();
    let s = &mut kit.session;
    let year = zoned(s, "Sat Mar 12 23:58:48 100000 UTC");
    let written = once(s, "timestamptz_out", &[year]).unwrap();
    assert_eq!(written, Some("100000-03-12 19:58:48-04".into()));
    let mut wrong = |text: &str| error(timestamp::parse(s, text, -1, false));
    // The year loses its high bits, and then it is the whole date that does not fit.
    assert_eq!(wrong("47047047061209"), "22008 timestamp out of range: \"47047047061209\"");
    assert_eq!(
        wrong("20)38.204 143018.78"),
        "22007 invalid input syntax for type timestamp: \"20)38.204 143018.78\""
    );
}
