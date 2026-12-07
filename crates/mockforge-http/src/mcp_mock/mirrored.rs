//! The parameters a tool's definition mirrors into HTTP headers on revision
//! 2026-07-28, and what the mock checks of the headers a call carries for
//! them.
//!
//! What the protocol allows of a definition is
//! [`mockforge_contracts::mcp_contract::mirrored`], which `mcp-contract check`
//! reads too. This is what the mock checks of the headers a call carries.
//!
//! A tool's `inputSchema` marks a property with `x-mcp-header`, whose value
//! names the header, `Mcp-Param-{name}`, that a client sends the property's
//! value in. The protocol bounds the annotation: the name is an HTTP token,
//! unique without regard to case in the schema, and it sits on a property of
//! a primitive type that the root reaches through `properties` alone. A
//! client rejects a definition that breaks a bound, that tool alone. Of a
//! definition that keeps them, a server checks that each header a call
//! carries says what the call's argument says, a value that cannot travel as
//! it is being sent encoded, and refuses the call when one does not.

use axum::http::{HeaderMap, HeaderName};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use mockforge_contracts::mcp_contract::mirrored::{allowed, Kind};
use serde_json::Value;
use std::str::FromStr;

/// How a value that cannot travel in a header as it is is sent: this, the
/// value in base64, then [`ENCODED_SUFFIX`].
const ENCODED_PREFIX: &str = "=?base64?";
const ENCODED_SUFFIX: &str = "?=";

/// The most of a value a message quotes.
const QUOTED: usize = 60;

/// Whether the `Mcp-Name` header of a request, as sent, says `name`: as it
/// is, or in the encoded form, decoded.
pub fn names(sent: &str, name: &str) -> bool {
    decoded(sent).is_ok_and(|(text, _)| text == name)
}

/// Why the headers a call carries do not mirror its arguments as the
/// definition says, or `None` when they do. A definition the protocol does
/// not allow mirrors nothing, so nothing is checked of it: a client that kept
/// to the protocol never offered the tool.
pub fn mismatch(schema: &Value, headers: &HeaderMap, arguments: Option<&Value>) -> Option<String> {
    for mirrored in allowed(schema) {
        let value = at(arguments, &mirrored.path).filter(|value| !value.is_null());
        let header = HeaderName::from_str(&format!("mcp-param-{}", mirrored.name)).ok();
        let sent = header.as_ref().and_then(|header| headers.get(header));
        let said = format!("Mcp-Param-{}", mirrored.name);
        let where_from = mirrored.path.join(".");
        match (value, sent) {
            (None, None) => {}
            (None, Some(_)) => {
                return Some(format!(
                    "{said} header is present, where the body gives no value for `{where_from}`"
                ));
            }
            (Some(_), None) => return Some(format!("{said} header is missing")),
            (Some(value), Some(sent)) => {
                let Ok(sent) = sent.to_str() else {
                    return Some(format!("{said} header value is not text a header may carry"));
                };
                let (sent, encoded) = match decoded(sent) {
                    Ok(found) => found,
                    Err(reason) => return Some(format!("{said} header value {reason}")),
                };
                let Some(expected) = written(value) else {
                    return Some(format!(
                        "{said} header is given, where the body's `{where_from}` is not one a header can carry"
                    ));
                };
                if !encoded && needs_encoding(&expected) {
                    return Some(format!(
                        "{said} header value is not encoded, and the body's value cannot travel as it is"
                    ));
                }
                let same = match mirrored.kind {
                    Kind::Whole => sent
                        .parse::<f64>()
                        .ok()
                        .zip(expected.parse::<f64>().ok())
                        .is_some_and(|(sent, expected)| sent == expected),
                    _ => sent == expected,
                };
                if !same {
                    return Some(format!(
                        "{said} header value '{}' does not match body value '{}'",
                        quoted(&sent),
                        quoted(&expected)
                    ));
                }
            }
        }
    }
    None
}

/// The value at `path` in the arguments, an object walked key by key.
fn at<'a>(arguments: Option<&'a Value>, path: &[String]) -> Option<&'a Value> {
    let mut at = arguments;
    for key in path {
        at = at.and_then(|at| at.get(key));
    }
    at
}

/// How the argument is written in a header, or `None` for one that cannot be.
fn written(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

/// What the header says, and whether it said it in the encoded form.
fn decoded(sent: &str) -> Result<(String, bool), String> {
    let Some(encoded) = sent
        .strip_prefix(ENCODED_PREFIX)
        .and_then(|rest| rest.strip_suffix(ENCODED_SUFFIX))
    else {
        return Ok((sent.to_string(), false));
    };
    STANDARD
        .decode(encoded)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|text| (text, true))
        .ok_or_else(|| "is marked as encoded and is not".to_string())
}

/// Whether the protocol sends `text` encoded: when it is not what a header
/// carries as it is, or when it has the form of an encoded value.
fn needs_encoding(text: &str) -> bool {
    (text.starts_with(ENCODED_PREFIX) && text.ends_with(ENCODED_SUFFIX))
        || text.starts_with(char::is_whitespace)
        || text.ends_with(char::is_whitespace)
        || !text
            .chars()
            .all(|character| character == '\t' || (' '..='~').contains(&character))
}

/// `text` as a message quotes it: at most [`QUOTED`] characters, and none
/// that print as nothing.
fn quoted(text: &str) -> String {
    let mut shown: String = text
        .chars()
        .take(QUOTED)
        .map(|character| {
            if character.is_control() {
                '?'
            } else {
                character
            }
        })
        .collect();
    if text.chars().count() > QUOTED {
        shown.push('…');
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn headers(pairs: &[(&'static str, String)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(*name, value.parse().unwrap());
        }
        headers
    }

    fn schema(properties: Value) -> Value {
        json!({ "type": "object", "properties": properties })
    }

    fn encoded(text: &str) -> String {
        format!("{ENCODED_PREFIX}{}{ENCODED_SUFFIX}", STANDARD.encode(text))
    }

    fn one_region() -> Value {
        schema(json!({ "region": { "type": "string", "x-mcp-header": "Region" } }))
    }

    fn query() -> Value {
        json!({
            "type": "object",
            "properties": {
                "region": { "type": "string", "x-mcp-header": "Region" },
                "limit": { "type": "integer", "x-mcp-header": "Limit" },
                "dry_run": { "type": "boolean", "x-mcp-header": "dry-run" },
                "query": { "type": "string" },
                "window": {
                    "type": "object",
                    "properties": {
                        "name": { "type": ["string", "null"], "x-mcp-header": "Window" }
                    }
                }
            }
        })
    }

    #[test]
    fn a_call_whose_headers_say_what_its_arguments_say_mirrors() {
        let arguments =
            json!({ "region": "us-west1", "limit": 50, "dry_run": true, "query": "SELECT 1" });
        let proper = headers(&[
            ("mcp-param-region", "us-west1".to_string()),
            ("mcp-param-LIMIT", "50".to_string()),
            ("mcp-param-dry-run", "true".to_string()),
        ]);
        assert_eq!(mismatch(&query(), &proper, Some(&arguments)), None);
        // A whole number is compared as a number, and the header's name
        // without regard to case.
        let fifty = headers(&[
            ("Mcp-Param-Region", "us-west1".to_string()),
            ("mcp-param-limit", "50.0".to_string()),
            ("mcp-param-dry-run", "true".to_string()),
        ]);
        assert_eq!(mismatch(&query(), &fifty, Some(&arguments)), None);
        // What is not given needs no header, and a null is not given.
        let none = headers(&[]);
        assert_eq!(mismatch(&query(), &none, Some(&json!({ "window": { "name": null } }))), None);
        assert_eq!(mismatch(&query(), &none, Some(&json!({ "query": "SELECT 1" }))), None);
        assert_eq!(mismatch(&query(), &none, None), None);
    }

    #[test]
    fn a_call_whose_headers_do_not_say_what_its_arguments_say_is_refused_with_the_reason() {
        let refused = |arguments: Value, sent: &[(&'static str, String)], why: &str| {
            let headers = headers(sent);
            assert_eq!(mismatch(&query(), &headers, Some(&arguments)).as_deref(), Some(why));
        };
        refused(json!({ "region": "us-west1" }), &[], "Mcp-Param-Region header is missing");
        refused(
            json!({ "region": "us-west1" }),
            &[("mcp-param-region", "eu-west1".to_string())],
            "Mcp-Param-Region header value 'eu-west1' does not match body value 'us-west1'",
        );
        refused(
            json!({ "limit": 50 }),
            &[("mcp-param-limit", "51".to_string())],
            "Mcp-Param-Limit header value '51' does not match body value '50'",
        );
        refused(
            json!({ "dry_run": false }),
            &[("mcp-param-dry-run", "true".to_string())],
            "Mcp-Param-dry-run header value 'true' does not match body value 'false'",
        );
        refused(
            json!({ "region": null }),
            &[("mcp-param-region", "us-west1".to_string())],
            "Mcp-Param-Region header is present, where the body gives no value for `region`",
        );
        refused(
            json!({ "window": { "name": "week" } }),
            &[],
            "Mcp-Param-Window header is missing",
        );
        refused(
            json!({ "region": { "of": "us-west1" } }),
            &[("mcp-param-region", "us-west1".to_string())],
            "Mcp-Param-Region header is given, where the body's `region` is not one a header can carry",
        );
    }

    #[test]
    fn a_value_that_cannot_travel_as_it_is_travels_encoded() {
        let region = |text: &str| json!({ "region": text });
        let sent = |header: String| headers(&[("mcp-param-region", header)]);
        let greeting = "Hello, 世界";
        assert_eq!(
            mismatch(&one_region(), &sent(encoded(greeting)), Some(&region(greeting))),
            None
        );
        assert_eq!(
            mismatch(&one_region(), &sent(encoded(" padded ")), Some(&region(" padded "))),
            None
        );
        assert_eq!(
            mismatch(&one_region(), &sent(encoded("line1\nline2")), Some(&region("line1\nline2"))),
            None
        );
        // A tab and a space inside travel as they are.
        assert_eq!(
            mismatch(&one_region(), &sent("a\tb c".to_string()), Some(&region("a\tb c"))),
            None
        );
        // A value that has the form of an encoded one travels encoded, and as
        // it is it is taken for an encoded value that is not one.
        let literal = "=?base64?literal?=";
        assert_eq!(mismatch(&one_region(), &sent(encoded(literal)), Some(&region(literal))), None);
        assert_eq!(
            mismatch(&one_region(), &sent(literal.to_string()), Some(&region(literal))).as_deref(),
            Some("Mcp-Param-Region header value is marked as encoded and is not")
        );
        // A value with a space at an end cannot travel as it is.
        let not_encoded =
            "Mcp-Param-Region header value is not encoded, and the body's value cannot travel as it is";
        assert_eq!(
            mismatch(&one_region(), &sent(" padded ".to_string()), Some(&region(" padded ")))
                .as_deref(),
            Some(not_encoded)
        );
        assert_eq!(
            mismatch(
                &one_region(),
                &sent("=?base64?not base64!?=".to_string()),
                Some(&region("x"))
            )
            .as_deref(),
            Some("Mcp-Param-Region header value is marked as encoded and is not")
        );
        // A quote is cut, and a value longer than the cut says so.
        let long = "x".repeat(QUOTED + 1);
        let expected = format!(
            "Mcp-Param-Region header value 'y' does not match body value '{}…'",
            "x".repeat(QUOTED)
        );
        assert_eq!(
            mismatch(&one_region(), &sent("y".to_string()), Some(&region(&long))).as_deref(),
            Some(expected.as_str())
        );
    }

    #[test]
    fn a_definition_the_protocol_does_not_allow_mirrors_nothing() {
        let invalid = schema(json!({
            "region": { "type": "string", "x-mcp-header": "Customer\r\nX-Forwarded-For: 127.0.0.1" }
        }));
        assert!(mockforge_contracts::mcp_contract::mirrored::problem(&invalid).is_some());
        // Nothing is checked of it: a client that kept to the protocol never
        // offered the tool, so a call that came was not one to check.
        let region = json!({ "region": "C-42" });
        assert_eq!(mismatch(&invalid, &headers(&[]), Some(&region)), None);
        assert_eq!(mismatch(&one_region(), &headers(&[]), Some(&json!({ "other": "x" }))), None);
    }

    #[test]
    fn an_encoded_name_is_decoded_before_it_is_compared() {
        assert!(names("get_order", "get_order"));
        assert!(!names("get_orders", "get_order"));
        assert!(!names(&encoded("get_order"), "get_orders"));
        assert!(names(&encoded("bestellen (NL)"), "bestellen (NL)"));
        assert!(!names(&encoded("bestellen (DE)"), "bestellen (NL)"));
        assert!(!names("=?base64?not base64!?=", "get_order"));
    }
}
