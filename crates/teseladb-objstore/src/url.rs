//! `--archive-url` (025 FR-063, `contracts/archive.md`): `s3://<bucket>/<prefix>?region=<r>`
//! with an optional `endpoint=<url>` and `style=virtual|path`, or `file:///<path>`.
//!
//! Without an endpoint the bucket is reached by its virtual host on the store's regional
//! endpoint; with one, by its path, as the stores that speak the same API expect, unless `style`
//! says otherwise. An endpoint without TLS is refused unless the node runs with `--insecure`.

use std::fmt;

use teseladb_http::client::{Scheme, Url};

/// Why an archive URL is refused: an error of configuration, never retried.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UrlError(pub String);

impl fmt::Display for UrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "--archive-url: {}", self.0)
    }
}

impl std::error::Error for UrlError {}

fn bad<T>(why: impl Into<String>) -> Result<T, UrlError> {
    Err(UrlError(why.into()))
}

/// Where the cold tier keeps its objects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArchiveUrl {
    /// A bucket of an object store.
    S3(S3Location),
    /// A folder of the node's file system.
    File {
        /// Its absolute path.
        root: String,
    },
}

/// A bucket, the prefix of the cold tier's objects in it, and how to reach it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct S3Location {
    /// The bucket.
    pub bucket: String,
    /// The prefix of every object's name: empty, or ending in `/`.
    pub prefix: String,
    /// The region the requests are signed for.
    pub region: String,
    /// The endpoint.
    pub endpoint: Url,
    /// Whether the bucket goes in the path rather than in the host.
    pub path_style: bool,
}

impl S3Location {
    /// The `Host` of every request.
    #[must_use]
    pub fn host(&self) -> String {
        let authority = self.endpoint.authority();
        if self.path_style { authority } else { format!("{}.{authority}", self.bucket) }
    }

    /// Whether the endpoint is reached over TLS.
    #[must_use]
    pub fn tls(&self) -> bool {
        self.endpoint.scheme == Scheme::Https
    }

    /// The path of the bucket's root: `/` on a virtual host, `/<bucket>` by path.
    #[must_use]
    pub fn root(&self) -> String {
        if self.path_style { format!("/{}", self.bucket) } else { "/".to_owned() }
    }
}

/// Reads `text`; `insecure` admits an endpoint without TLS (`--insecure`).
///
/// # Errors
///
/// [`UrlError`] for a scheme other than `s3` and `file`, an `s3` URL without a bucket or a
/// region, an unknown parameter, an endpoint that is not `http(s)` or without TLS unless
/// `insecure`, and a `file` URL that is not an absolute path or goes up with `..`.
pub fn parse_archive_url(text: &str, insecure: bool) -> Result<ArchiveUrl, UrlError> {
    if let Some(path) = text.strip_prefix("file://") {
        if !path.starts_with('/') || path.split('/').any(|s| s == "..") {
            return bad("a file URL is file:///<absolute path>");
        }
        return Ok(ArchiveUrl::File { root: path.trim_end_matches('/').to_owned() });
    }
    let Some(rest) = text.strip_prefix("s3://") else {
        return bad("the URL is s3://<bucket>/<prefix>?region=<r> or file:///<path>");
    };
    let (location, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (bucket, prefix) = location.split_once('/').unwrap_or((location, ""));
    if !valid_bucket(bucket) {
        return bad(format!("bucket {bucket:?}"));
    }
    let (mut region, mut endpoint, mut style) = (None, None, None);
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let slot = match name {
            "region" => &mut region,
            "endpoint" => &mut endpoint,
            "style" => &mut style,
            other => return bad(format!("unknown parameter {other:?}")),
        };
        if slot.replace(value).is_some() || value.is_empty() {
            return bad(format!("parameter {name:?} once and with a value"));
        }
    }
    let Some(region) = region else { return bad("the region (?region=<r>)") };
    let path_style = match style {
        None => endpoint.is_some(),
        Some("path") => true,
        Some("virtual") => false,
        Some(other) => return bad(format!("style {other:?}: virtual or path")),
    };
    let endpoint = match endpoint {
        Some(e) => Url::parse(e).map_err(|_| UrlError(format!("endpoint {e:?}")))?,
        None => Url::parse(&format!("https://s3.{region}.amazonaws.com"))
            .map_err(|_| UrlError(format!("region {region:?}")))?,
    };
    if endpoint.path_and_query != "/" {
        return bad("the endpoint has no path");
    }
    if endpoint.scheme == Scheme::Http && !insecure {
        return bad("an endpoint without TLS needs --insecure");
    }
    let mut prefix = prefix.to_owned();
    if !prefix.is_empty() && !prefix.ends_with('/') {
        prefix.push('/');
    }
    Ok(ArchiveUrl::S3(S3Location {
        bucket: bucket.to_owned(),
        prefix,
        region: region.to_owned(),
        endpoint,
        path_style,
    }))
}

/// A bucket name of 3 to 63 lowercase letters, digits, dots and hyphens.
fn valid_bucket(b: &str) -> bool {
    (3..=63).contains(&b.len())
        && b.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'.' || c == b'-')
}
