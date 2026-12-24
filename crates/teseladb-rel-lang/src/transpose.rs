//! Translated from src/backend/catalog/pg_proc.c of the reference (see NOTICE): an error inside the body of a function
//! says its place in the statement that creates it.

use teseladb_rel_core::{Session, SqlError};
use teseladb_rel_nodes::hooks::StatementContext;

/// Moves the place of an error from the body of a function to the statement of the client, or leaves it in the body when
/// the body is not found there once. An error without a place comes back as it was.
pub fn transpose(s: &mut Session, mut error: SqlError, body: &str) -> Result<SqlError, SqlError> {
    let Some(position) = error.fields.position.or(error.fields.internal_position) else {
        return Err(error);
    };
    let text = s.slot::<StatementContext>().text.clone();
    let place = text.and_then(|text| in_statement(body, &text, position));
    let fields = &mut error.fields;
    fields.position = place;
    if place.is_some() {
        (fields.internal_position, fields.internal_query) = (None, None);
    } else {
        fields.internal_position = Some(position);
        fields.internal_query = Some(body.to_owned());
    }
    Ok(error)
}

/// The place of a character of the body in the statement, if the body is there only once.
fn in_statement(body: &str, text: &str, position: u32) -> Option<u32> {
    let mut found = None;
    for (at, quote) in text.char_indices().filter(|(_, c)| matches!(c, '$' | '\'')) {
        let rest = &text[at + 1..];
        let inside = if quote == '$' {
            rest.strip_prefix(body).filter(|r| r.starts_with('$')).map(|_| position)
        } else {
            in_literal(body, rest, position)
        };
        if let Some(inside) = inside {
            if found.is_some() {
                return None;
            }
            found = u32::try_from(text[..=at].chars().count()).ok().map(|n| n + inside);
        }
    }
    found
}

/// The place in a literal between quotes, where a quote or a backslash takes two characters.
fn in_literal(body: &str, literal: &str, position: u32) -> Option<u32> {
    let mut chars = literal.chars();
    let (mut left, mut place) = (i64::from(position), position);
    for c in body.chars() {
        left -= 1;
        let mut next = chars.next()?;
        if next == '\\' || next == '\'' {
            let quote = next == '\'';
            next = chars.next()?;
            if quote && next != '\'' {
                return None;
            }
            place += u32::from(left > 0);
        }
        if next != c {
            return None;
        }
    }
    (chars.next() == Some('\'') && chars.next() != Some('\'')).then_some(place)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_is_moved_to_the_statement() {
        // `b` is the third character of the body and the twelfth of the statement.
        assert_eq!(in_statement("a b", "create f $$a b$$", 3), Some(14));
        assert_eq!(in_statement("a 'b", "do 'a ''b'", 4), Some(9));
        assert_eq!(in_statement("a b", "$$a b$$ $$a b$$", 3), None);
        assert_eq!(in_statement("a b", "do $$a c$$", 3), None);
    }

    #[test]
    fn without_the_statement_the_place_is_in_the_body() {
        let mut kit = teseladb_rel_testkit::Kit::new(&[]);
        let e = SqlError::internal("x").at("a b", 2);
        let e = transpose(&mut kit.session, e, "a b").unwrap();
        assert_eq!((e.fields.position, e.fields.internal_position), (None, Some(3)));
        assert_eq!(e.fields.internal_query.as_deref(), Some("a b"));
        assert!(transpose(&mut kit.session, SqlError::internal("x"), "a").is_err());
    }
}
