use crate::testing::Test;
use crate::testing::eval::check_cases;

fn searching() -> Test {
    let mut test = Test::with_search(include_str!("cases/setup.sql"));
    let guc = &mut test.s().guc;
    guc.set("default_text_search_config", "english");
    guc.set("extra_float_digits", "0");
    test
}

#[test]
fn the_types_give_what_the_reference_gives() {
    check_cases(&mut searching(), include_str!("cases/types.txt"));
}

#[test]
fn a_search_gives_what_the_reference_gives() {
    check_cases(&mut searching(), include_str!("cases/search.txt"));
}

#[test]
fn the_configurations_give_what_the_reference_gives() {
    check_cases(&mut searching(), include_str!("cases/configurations.txt"));
}

#[test]
fn the_headlines_are_those_of_the_reference() {
    check_cases(&mut searching(), include_str!("cases/headlines.txt"));
}

/// The cases were made at random from words and signs that the parser takes in its own ways.
#[test]
fn any_text_gives_what_the_reference_gives() {
    check_cases(&mut searching(), include_str!("cases/made.txt"));
}

/// A session has no value for a setting that nobody gave.
#[test]
fn without_a_configuration_the_words_are_only_put_in_small_letters() {
    let mut test = Test::with_search(include_str!("cases/setup.sql"));
    check_cases(&mut test, "SELECT to_tsvector('The cats sat');\n>'cats':2 'sat':3 'the':1\n");
}
