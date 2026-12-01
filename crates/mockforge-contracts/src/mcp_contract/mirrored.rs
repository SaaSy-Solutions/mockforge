//! The parameters a tool's definition mirrors into HTTP headers on revision
//! 2026-07-28: what the protocol allows of a definition. The mock checks a
//! call's headers against it in `mockforge-http`, and `mcp-contract check`
//! points a reviewer at a definition that breaks it.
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

use serde_json::Value;
use std::collections::BTreeMap;

/// The key a definition marks a mirrored property with.
const ANNOTATION: &str = "x-mcp-header";

/// A parameter a definition mirrors into a header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mirrored {
    /// The name the definition gives the header, without `Mcp-Param-`.
    pub name: String,
    /// The way to the parameter from the root of the arguments: the chain of
    /// `properties` keys.
    pub path: Vec<String>,
    /// What the parameter holds, which decides how its value is compared.
    pub kind: Kind,
}

/// What a mirrored parameter holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A boolean, sent as `true` or `false`.
    Flag,
    /// An integer, sent in decimal.
    Whole,
    /// A string, sent as it is, or encoded when it cannot be.
    Text,
}

/// Why a client must reject a definition for its `x-mcp-header` annotations,
/// or `None` when it may accept it.
pub fn problem(schema: &Value) -> Option<String> {
    walk(schema).1
}

/// The annotations of a definition a client may accept, by the name each
/// gives its header. Empty when it has none, and when it has one the protocol
/// does not allow, which [`problem`] names.
pub fn allowed(schema: &Value) -> Vec<Mirrored> {
    let (found, problem) = walk(schema);
    if problem.is_some() {
        return Vec::new();
    }
    found
}

/// A definition's annotations and, in their place, the first reason the
/// protocol does not allow one.
fn walk(schema: &Value) -> (Vec<Mirrored>, Option<String>) {
    let mut state = Walk::default();
    if let Some(keys) = schema.as_object() {
        for (key, value) in keys {
            match key.as_str() {
                "properties" => continue,
                ANNOTATION => state.refuse(format!(
                    "is on the root of the schema, not on a property the root reaches through `properties` alone"
                )),
                _ => state.beyond(value, key, &[]),
            }
        }
    }
    state.properties(schema, &[]);
    state
        .found
        .sort_by(|one, other| one.name.to_ascii_lowercase().cmp(&other.name.to_ascii_lowercase()));
    (state.found, state.problem)
}

#[derive(Default)]
struct Walk {
    found: Vec<Mirrored>,
    /// Each name so far, as a header reads it, and the property that gave it.
    named: BTreeMap<String, String>,
    problem: Option<String>,
}

impl Walk {
    /// The properties of an object schema, at the end of `path`.
    fn properties(&mut self, schema: &Value, path: &[String]) {
        let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
            return;
        };
        for (name, property) in properties {
            self.property(name, property, path);
        }
    }

    /// One property of an object schema: its annotation, if any, what it
    /// holds in properties, and everything else in it, where the root does
    /// not reach.
    fn property(&mut self, name: &str, schema: &Value, path: &[String]) {
        let mut reached: Vec<String> = path.to_vec();
        reached.push(name.to_string());
        if let Some(annotation) = schema.get(ANNOTATION) {
            self.annotation(annotation, schema, &reached);
        }
        // A `$ref` decides what the property is, so nothing below it is
        // reached through `properties` alone.
        let through = schema.get("$ref").is_none();
        if through {
            self.properties(schema, &reached);
        }
        let kept: &[&str] = if through {
            &["properties", ANNOTATION]
        } else {
            &[ANNOTATION]
        };
        self.beyond(schema, name, kept);
    }

    /// Whether the annotation on the property at `path` is one the protocol
    /// allows, and what it mirrors when it is.
    fn annotation(&mut self, annotation: &Value, schema: &Value, path: &[String]) {
        let on = format!("`{}`", path.join("."));
        let Some(given) = annotation.as_str() else {
            self.refuse(format!("is not a text, on {on}"));
            return;
        };
        if given.is_empty() {
            self.refuse(format!("names no header, on {on}"));
        } else if !is_token(given) {
            self.refuse(format!(
                "names a header with a character a header's name may not have, on {on}"
            ));
        } else if let Some(kind) = kind_of(schema) {
            match self.named.get(&given.to_ascii_lowercase()) {
                Some(first) => self.refuse(format!(
                    "on {on}, names the header `{given}`, which the property `{first}` names too, so the names do \
                     not differ without regard to case"
                )),
                None => {
                    self.named.insert(given.to_ascii_lowercase(), path.join("."));
                    self.found.push(Mirrored {
                        name: given.to_string(),
                        path: path.to_vec(),
                        kind,
                    });
                }
            }
        } else {
            self.refuse(format!(
                "is on a parameter of a type the protocol does not mirror, which are integer, string and boolean, \
                 on {on}"
            ));
        }
    }

    /// Looks through what is found `at` in the schema for an annotation where
    /// the root does not reach through `properties` alone. What is named in
    /// `kept` is reached another way.
    fn beyond(&mut self, value: &Value, at: &str, kept: &[&str]) {
        match value {
            Value::Object(keys) => {
                for (key, inner) in keys {
                    if kept.contains(&key.as_str()) {
                        continue;
                    }
                    if key == ANNOTATION {
                        self.refuse(format!(
                            "is on `{at}.{ANNOTATION}`, which the root does not reach through `properties` alone"
                        ));
                    } else {
                        self.beyond(inner, &format!("{at}.{key}"), &[]);
                    }
                }
            }
            Value::Array(items) => {
                for (index, inner) in items.iter().enumerate() {
                    self.beyond(inner, &format!("{at}[{index}]"), &[]);
                }
            }
            _ => {}
        }
    }

    fn refuse(&mut self, why: String) {
        self.problem
            .get_or_insert_with(|| format!("its `{ANNOTATION}` annotation {why}"));
    }
}

/// What a property with an annotation holds, when the protocol mirrors it.
fn kind_of(schema: &Value) -> Option<Kind> {
    let kinds: Vec<&str> = match schema.get("type")? {
        Value::String(one) => vec![one.as_str()],
        Value::Array(many) => many.iter().filter_map(Value::as_str).collect(),
        _ => return None,
    };
    let mut kinds = kinds.into_iter().filter(|kind| *kind != "null");
    let kind = match kinds.next()? {
        "string" => Kind::Text,
        "integer" => Kind::Whole,
        "boolean" => Kind::Flag,
        _ => return None,
    };
    kinds.next().is_none().then_some(kind)
}

/// The characters a header's name is made of, beyond letters and digits
/// (RFC 9110, section 5.1).
const SYMBOLS: &[u8] = b"!#$%&'*+-.^_`|~";

fn is_token(name: &str) -> bool {
    name.bytes().all(|byte| byte.is_ascii_alphanumeric() || SYMBOLS.contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema(properties: Value) -> Value {
        json!({ "type": "object", "properties": properties })
    }

    fn mirrored(name: &str, path: &[&str], kind: Kind) -> Mirrored {
        Mirrored {
            name: name.to_string(),
            path: path.iter().map(|step| step.to_string()).collect(),
            kind,
        }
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
    fn a_definition_the_protocol_allows_mirrors_what_it_annotates() {
        assert_eq!(problem(&query()), None);
        assert_eq!(
            allowed(&query()),
            vec![
                mirrored("dry-run", &["dry_run"], Kind::Flag),
                mirrored("Limit", &["limit"], Kind::Whole),
                mirrored("Region", &["region"], Kind::Text),
                mirrored("Window", &["window", "name"], Kind::Text),
            ]
        );
        let plain = schema(json!({ "query": { "type": "string" } }));
        assert_eq!(problem(&plain), None);
        assert!(allowed(&plain).is_empty());
    }

    #[test]
    fn a_definition_that_breaks_a_bound_is_refused_with_the_bound_it_broke() {
        let refused = |properties: Value, why: &str| {
            let definition = schema(properties);
            assert!(
                problem(&definition).is_some_and(
                    |problem| problem.contains(&format!("its `{ANNOTATION}` annotation {why}"))
                ),
                "{definition}"
            );
            assert!(allowed(&definition).is_empty(), "{definition}");
        };
        refused(
            json!({ "region": { "type": "string", "x-mcp-header": "" } }),
            "names no header, on `region`",
        );
        refused(
            json!({ "region": { "type": "string", "x-mcp-header": "Tenant Id" } }),
            "names a header with a character a header's name may not have, on `region`",
        );
        refused(
            json!({ "region": { "type": "string", "x-mcp-header": "Customer\r\nX-Admin: true" } }),
            "names a header with a character a header's name may not have, on `region`",
        );
        refused(
            json!({ "region": { "type": "string", "x-mcp-header": 7 } }),
            "is not a text, on `region`",
        );
        refused(
            json!({ "ratio": { "type": "number", "x-mcp-header": "Ratio" } }),
            "is on a parameter of a type the protocol does not mirror, which are integer, string and boolean, on \
             `ratio`",
        );
        refused(
            json!({ "tags": { "type": "array", "items": { "type": "string" }, "x-mcp-header": "Tags" } }),
            "is on a parameter of a type the protocol does not mirror",
        );
        refused(
            json!({ "filter": { "oneOf": [ { "type": "string" } ], "x-mcp-header": "Filter" } }),
            "is on a parameter of a type the protocol does not mirror",
        );
        // The same name twice, without regard to case. Whichever property the
        // walk meets second is the one said to repeat the first.
        let twice = schema(json!({
            "region": { "type": "string", "x-mcp-header": "Region" },
            "area": { "type": "string", "x-mcp-header": "REGION" }
        }));
        let said = problem(&twice).unwrap_or_default();
        assert!(
            said.ends_with("names too, so the names do not differ without regard to case"),
            "{said}"
        );
        for part in [
            "names the header `",
            "names too, so the names do not differ without regard to case",
        ] {
            assert!(said.contains(part), "{said}: no {part}");
        }
        let first_and_again = [
            ("the property `area` names too", "on `region`,"),
            ("the property `region` names too", "on `area`,"),
        ];
        assert!(
            first_and_again
                .iter()
                .any(|(first, again)| said.contains(first) && said.contains(again)),
            "{said}"
        );
        assert!(allowed(&twice).is_empty());
    }

    #[test]
    fn an_annotation_the_root_does_not_reach_through_properties_refuses_the_definition() {
        let unreachable = |definition: Value, on: &str| {
            let expected = format!(
                "its `{ANNOTATION}` annotation is on `{on}`, which the root does not reach through `properties` alone"
            );
            assert_eq!(problem(&definition).as_deref(), Some(expected.as_str()), "{definition}");
            assert!(allowed(&definition).is_empty());
        };
        unreachable(
            json!({ "type": "object", "items": { "type": "string", "x-mcp-header": "Item" } }),
            "items.x-mcp-header",
        );
        unreachable(
            schema(
                json!({ "tags": { "type": "array", "items": { "type": "string", "x-mcp-header": "Tag" } } }),
            ),
            "tags.items.x-mcp-header",
        );
        unreachable(
            schema(
                json!({ "filter": { "oneOf": [ { "type": "string", "x-mcp-header": "Filter" } ] } }),
            ),
            "filter.oneOf[0].x-mcp-header",
        );
        unreachable(
            schema(json!({ "filter": { "if": { "type": "string", "x-mcp-header": "Filter" } } })),
            "filter.if.x-mcp-header",
        );
        unreachable(
            schema(
                json!({ "tags": { "type": "array", "items": [{ "type": "string", "x-mcp-header": "Tag" }] } }),
            ),
            "tags.items[0].x-mcp-header",
        );
        // A reference decides what the property is, so what it names below is
        // not reached either.
        unreachable(
            schema(json!({ "window": { "$ref": "#/$defs/window", "properties": {
                "name": { "type": "string", "x-mcp-header": "Window" } } } })),
            "window.properties.name.x-mcp-header",
        );
        let at_root = json!({ "type": "object", "x-mcp-header": "Root", "properties": {} });
        let expected = format!(
            "its `{ANNOTATION}` annotation is on the root of the schema, not on a property the root reaches through \
             `properties` alone"
        );
        assert_eq!(problem(&at_root).as_deref(), Some(expected.as_str()));
    }
}
