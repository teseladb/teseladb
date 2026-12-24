use crate::testing::{fails, kit, script};

#[test]
fn extensions_come_and_go_as_in_the_reference() {
    script::check(&mut kit(), include_str!("../testing/data/extension.out"));
}

#[test]
fn an_extension_the_server_does_not_have_is_an_error() {
    let mut kit = kit();
    let told = fails(&mut kit.session, "create extension nope");
    let (message, hint) = told.split_once('\n').expect("a hint");
    assert_eq!(message, "extension \"nope\" is not available");
    let names = hint.strip_prefix("HINT: The extensions of this server are: ").expect("the list");
    let names: Vec<_> = names.trim_end_matches('.').split(", ").collect();
    assert!(names.is_sorted());
    assert_eq!(names.len(), kit.session.functions().extensions().len());
}
