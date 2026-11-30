//! The little XML the store's API speaks: the text of an element by its name, the entries of a
//! listing, and text escaped for a body. The store writes flat documents whose elements of
//! interest hold text alone, so a scan by tag name reads them.

use crate::client::Reply;

/// `s` with the five characters XML reserves escaped.
pub(crate) fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// `s` with its entities read; `None` for an entity this API never writes.
fn unescape(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let end = rest[at..].find(';')? + at;
        out.push(match &rest[at + 1..end] {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => return None,
        });
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// The raw text of each element named `name` in `xml`, in order.
fn texts<'a>(xml: &'a str, name: &str) -> impl Iterator<Item = &'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let mut rest = xml;
    std::iter::from_fn(move || {
        let start = rest.find(&open)? + open.len();
        let len = rest[start..].find(&close)?;
        let text = &rest[start..start + len];
        rest = &rest[start + len + close.len()..];
        Some(text)
    })
}

/// The text of the first element named `name`, unescaped.
pub(crate) fn first(xml: &str, name: &str) -> Option<String> {
    texts(xml, name).next().and_then(unescape)
}

/// The listing of a `ListObjectsV2` reply.
pub(crate) fn listing(xml: &str) -> Option<Reply> {
    if !xml.contains("<ListBucketResult") {
        return None;
    }
    let mut objects = Vec::new();
    for entry in texts(xml, "Contents") {
        let key = first(entry, "Key")?;
        let size = first(entry, "Size")?.trim().parse().ok()?;
        objects.push((key, size));
    }
    let truncated = first(xml, "IsTruncated").is_some_and(|t| t == "true");
    let next = if truncated { Some(first(xml, "NextContinuationToken")?) } else { None };
    Some(Reply::Listing { objects, next })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn text_escaped_comes_back_unescaped() {
        let s = "a&b<c>\"d\"'e'";
        assert_eq!(unescape(&escape(s)).as_deref(), Some(s));
        assert_eq!(unescape("x&nbsp;y"), None, "an entity the API never writes");
        assert_eq!(unescape("x&amp"), None, "an entity without its end");
    }

    #[test]
    fn a_truncated_listing_without_its_token_or_an_entry_without_its_size_does_not_read() {
        let no_token = "<ListBucketResult><IsTruncated>true</IsTruncated></ListBucketResult>";
        assert_eq!(listing(no_token), None);
        let no_size = "<ListBucketResult><Contents><Key>k</Key></Contents></ListBucketResult>";
        assert_eq!(listing(no_size), None);
        assert_eq!(listing("<Error/>"), None);
        let empty = "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>";
        assert_eq!(listing(empty), Some(Reply::Listing { objects: Vec::new(), next: None }));
    }
}
