use teseladb_bson::extjson;

use super::audit::{AUDIT_CONFIG, Filter};
use super::http::{HTTP_OPTIONS, HttpOptions, MCP_OPTIONS, McpOptions, http_options, mcp_options};
use super::*;

const NOW: u32 = 1_000;

fn doc(text: &str) -> Document {
    extjson::parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

/// The settings once a parameter has a value.
fn with(settings: &Settings, name: &str, given: &str) -> Settings {
    let change = changed(settings, name, &doc(given), NOW).unwrap();
    let mut all = settings.clone();
    all.insert(key(name), change.stored.to_bytes().unwrap());
    all
}

fn refusal(name: &str, given: &str) -> String {
    changed(&Settings::new(), name, &doc(given), NOW).unwrap_err().errmsg
}

#[test]
fn a_parameter_that_nobody_set_has_its_default() {
    let none = Settings::new();
    let defaults = [
        (HISTORY_RETENTION, r#"{"seconds": {"$numberLong": "86400"}}"#),
        (LOAD_SPLIT_OPS, r#"{"opsPerSecond": {"$numberLong": "2500"}}"#),
        (AUDIT_CONFIG, r#"{"filter": {}}"#),
    ];
    for (name, default) in defaults {
        assert_eq!(value(&none, name).unwrap(), doc(default), "{name}");
    }
    assert_eq!((history_retention_ms(&none), load_split_ops(&none)), (None, None));
    assert_eq!(http_options(&none), HttpOptions::default());
    assert_eq!(mcp_options(&none), McpOptions::default());
    assert_eq!(audit::filter(&none), None);
    // The default that is shown is the one that is used.
    for name in [HTTP_OPTIONS, MCP_OPTIONS] {
        let mut all = Settings::new();
        all.insert(key(name), value(&none, name).unwrap().to_bytes().unwrap());
        assert_eq!(http_options(&all), HttpOptions::default());
        assert_eq!(mcp_options(&all), McpOptions::default());
    }
}

#[test]
fn a_new_value_takes_the_place_of_the_one_before() {
    let mut all = with(&Settings::new(), HISTORY_RETENTION, r#"{"seconds": 60}"#);
    all = with(&all, LOAD_SPLIT_OPS, r#"{"opsPerSecond": 7.0}"#);
    assert_eq!((history_retention_ms(&all), load_split_ops(&all)), (Some(60_000), Some(7)));
    assert_eq!(value(&all, HISTORY_RETENTION).unwrap().get(CHANGED_AT), None);

    let origins = r#"{"cors": {"allowedOrigins": ["https://a.example"]}}"#;
    all = with(&all, HTTP_OPTIONS, origins);
    assert_eq!(http_options(&all).allowed_origins, ["https://a.example"]);
    all = with(&all, HTTP_OPTIONS, r#"{"rateLimits": {"concurrentRequests": 5}}"#);
    let left = HttpOptions { concurrent_requests: 5, ..HttpOptions::default() };
    assert_eq!(http_options(&all), left, "what it does not say has its default");

    all = with(&all, MCP_OPTIONS, r#"{"maxRows": 5, "resourceUri": "https://db.example/mcp"}"#);
    let uri = Some("https://db.example/mcp".to_owned());
    assert_eq!(
        mcp_options(&all),
        McpOptions { max_rows: 5, resource_uri: uri, ..McpOptions::default() }
    );
}

#[test]
fn a_change_says_what_there_was_and_has_a_time_of_its_own() {
    let first = changed(&Settings::new(), HISTORY_RETENTION, &doc(r#"{"seconds": 60}"#), NOW);
    let first = first.unwrap();
    assert_eq!(changed_at(&first.stored), (NOW, 1));
    let before = value(&Settings::new(), HISTORY_RETENTION).unwrap();
    let event = audit_param::cluster_parameter(HISTORY_RETENTION, before, first.value.clone());
    assert_eq!(first.event, event);

    let all = with(&Settings::new(), HISTORY_RETENTION, r#"{"seconds": 60}"#);
    let again = |second| {
        let change = changed(&all, HISTORY_RETENTION, &doc(r#"{"seconds": 61}"#), second);
        changed_at(&change.unwrap().stored)
    };
    assert_eq!(again(NOW), (NOW, 2), "two in the same second");
    assert_eq!(again(NOW - 1), (NOW, 2), "a clock behind the one of the change before");
    assert_eq!(again(NOW + 1), (NOW + 1, 1));
}

#[test]
fn a_value_that_is_not_one_of_the_parameter_is_refused() {
    let cases = [
        (HISTORY_RETENTION, "{}", "teselaHistoryRetention needs a value"),
        (
            HISTORY_RETENTION,
            r#"{"seconds": 0}"#,
            "teselaHistoryRetention.seconds must be at least 1",
        ),
        (
            HISTORY_RETENTION,
            r#"{"seconds": "x"}"#,
            "teselaHistoryRetention.seconds must be a whole number",
        ),
        (HISTORY_RETENTION, r#"{"days": 1}"#, "teselaHistoryRetention has no field days"),
        (HTTP_OPTIONS, r#"{"apiKeys": {}}"#, "httpOptions has no field apiKeys"),
        (HTTP_OPTIONS, r#"{"cors": 1}"#, "httpOptions.cors must be a document"),
        (HTTP_OPTIONS, r#"{"cors": {"x": 1}}"#, "httpOptions.cors has no field x"),
        (
            HTTP_OPTIONS,
            r#"{"cors": {"allowedOrigins": [1]}}"#,
            "httpOptions.cors.allowedOrigins must be a list of strings",
        ),
        (
            HTTP_OPTIONS,
            r#"{"cors": {"allowedOrigins": ["*"]}}"#,
            "* is not an origin: it goes as scheme://host[:port]",
        ),
        (
            HTTP_OPTIONS,
            r#"{"rateLimits": {"requestsPerSecond": 0}}"#,
            "httpOptions.rateLimits.requestsPerSecond must be at least 1",
        ),
        (MCP_OPTIONS, r#"{"readOnly": false}"#, "mcpOptions has no field readOnly"),
        (
            MCP_OPTIONS,
            r#"{"resourceUri": "https://a/mcp#x"}"#,
            "https://a/mcp#x is not an http or https address without a fragment",
        ),
        (AUDIT_CONFIG, r#"{"filter": 1}"#, "auditConfig.filter must be a document"),
    ];
    for (name, given, message) in cases {
        assert_eq!(refusal(name, given), message);
    }
    assert!(!refusal(AUDIT_CONFIG, r#"{"filter": {"$nope": 1}}"#).is_empty());
    let error = value(&Settings::new(), "other").unwrap_err();
    assert_eq!(error.code.code, NO_SUCH_KEY.code);
    assert!(error.errmsg.contains(HISTORY_RETENTION), "{}", error.errmsg);
}

#[test]
fn the_filter_of_the_audit_goes_with_its_time() {
    let all = with(&Settings::new(), AUDIT_CONFIG, r#"{"filter": {"atype": "logout"}}"#);
    let filter = doc(r#"{"atype": "logout"}"#);
    assert_eq!(audit::filter(&all), Some(Filter { filter, changed_at: (NOW, 1) }));
    assert!(audit::can_change(None).is_err(), "a node without an audit");
}

#[test]
fn origins_and_resources_are_addresses_of_http() {
    let origin = |s: &str| {
        let given = format!(r#"{{"cors": {{"allowedOrigins": ["{s}"]}}}}"#);
        changed(&Settings::new(), HTTP_OPTIONS, &doc(&given), NOW).is_ok()
    };
    for good in ["https://a.example", "http://localhost:3000", "https://[::1]:8443", "http://[::1]"]
    {
        assert!(origin(good), "{good}");
    }
    for wrong in [
        "null",
        "ftp://a",
        "https://",
        "https://a/b",
        "https://a:",
        "https://a:99999",
        "https://a b",
        "https://a:+1",
        "https://[",
        "https://[]",
        "https://[zz]",
        "https://[::1]x",
    ] {
        assert!(!origin(wrong), "{wrong}");
    }
    for wrong in ["ftp://a/mcp", "https://", "https:///mcp", "https://a /mcp"] {
        let given = format!(r#"{{"resourceUri": "{wrong}"}}"#);
        assert!(changed(&Settings::new(), MCP_OPTIONS, &doc(&given), NOW).is_err(), "{wrong}");
    }
}
