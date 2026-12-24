//! Translated from `makeObjectName` of commands/indexcmds.c of the reference (see NOTICE).

/// The longest name, in bytes.
pub(crate) const NAME_MAX: usize = 63;

/// A text cut to so many bytes, without splitting a character.
pub(crate) fn clip(text: &str, bytes: usize) -> &str {
    let mut end = bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The name of an object the server names: `first_second_label`, with the longest of the first two cut until it fits. The
/// label is never cut.
pub fn make_object_name(first: &str, second: Option<&str>, label: Option<&str>) -> String {
    let overhead = usize::from(second.is_some()) + label.map_or(0, |l| l.len() + 1);
    let available = NAME_MAX.saturating_sub(overhead);
    let (mut a, mut b) = (first.len(), second.map_or(0, str::len));
    while a + b > available {
        if a > b {
            a -= 1;
        } else {
            b -= 1;
        }
    }
    let mut name = clip(first, a).to_owned();
    for part in [second.map(|n| clip(n, b)), label].into_iter().flatten() {
        name.push('_');
        name.push_str(part);
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_part_is_cut_and_the_label_stays() {
        assert_eq!(make_object_name("t", Some("a"), Some("check")), "t_a_check");
        assert_eq!(make_object_name("t", None, Some("pkey")), "t_pkey");
        assert_eq!(make_object_name("", Some("t"), None), "_t");
        let long = "x".repeat(70);
        let name = make_object_name(&long, Some("ab"), Some("not_null"));
        assert_eq!(name, format!("{}_ab_not_null", "x".repeat(51)));
        let name = make_object_name(&"ñ".repeat(40), None, Some("key"));
        assert_eq!(name, format!("{}_key", "ñ".repeat(29)));
    }
}
