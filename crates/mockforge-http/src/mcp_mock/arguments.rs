//! Checking a call's arguments against the tool's declared `inputSchema`,
//! as a server of the protocol is asked to: the schema a tool declares is the
//! promise of what it takes, and a server that answers a call whose arguments
//! break the promise lets a client get away with what a real one would
//! refuse.
//!
//! What is checked is what the schema can say plainly, and nothing more: the
//! `type` of a value, the `enum` it is one of, the `required` names of an
//! object, the `properties` it declares and whether it allows others
//! (`additionalProperties: false`), and the `items` of an array with their
//! `minItems` and `maxItems`. A keyword the mock does not read is not
//! checked: a `pattern`, a `format`, a `minimum`. The check goes
//! [`DEPTH`] levels into the arguments and no further, and accepts what lies
//! beyond, so that a schema cannot make it work without end.

use serde_json::Value;

/// How deep into the arguments the check goes: a value nested this many
/// levels under the arguments is not looked at.
const DEPTH: usize = 16;

/// Why the `arguments` of a call do not satisfy the tool's declared
/// `inputSchema`, in so many words, with the place named; `None` when they
/// do, or when the schema says nothing the mock checks. `arguments` left out
/// of the call are an empty object.
pub fn problem(schema: &Value, arguments: Option<&Value>) -> Option<String> {
    let empty = Value::Object(Default::default());
    let given = match arguments {
        None | Some(Value::Null) => &empty,
        Some(given) => given,
    };
    check(schema, given, "the arguments", 0)
}

/// Whether a value is of a type as a schema writes it: `integer` takes a
/// number with nothing after the point.
fn is_of_type(value: &Value, named: &str) -> bool {
    match named {
        "integer" => value
            .as_number()
            .is_some_and(|number| number.as_i64().is_some() || number.as_u64().is_some()),
        "number" => value.is_number(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "null" => value.is_null(),
        _ => true,
    }
}

/// A value as a line says what it is, and what it holds when it is short.
fn described(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => format!("the flag `{flag}`"),
        Value::Number(_) => "a number".to_string(),
        Value::String(text) => format!("the text `{text}`"),
        Value::Array(_) => "a list".to_string(),
        Value::Object(_) => "an object".to_string(),
    }
}

/// The check itself, at `where_from`, `depth` levels under the arguments.
fn check(schema: &Value, value: &Value, where_from: &str, depth: usize) -> Option<String> {
    let object = schema.as_object()?;
    if depth > DEPTH {
        return None;
    }
    if let Some(named) = object.get("type") {
        let named: Vec<&str> = match named {
            Value::String(one) => vec![one.as_str()],
            Value::Array(many) => many.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        if !named.is_empty() && !named.iter().any(|named| is_of_type(value, named)) {
            return Some(format!(
                "{where_from} is {}, where its schema says {}",
                described(value),
                named.join(" or ")
            ));
        }
    }
    if let Some(allowed) = object.get("enum").and_then(Value::as_array) {
        if !allowed.is_empty() && !allowed.contains(value) {
            return Some(format!(
                "{where_from} is {}, which is not among the {} its schema allows",
                described(value),
                allowed.len()
            ));
        }
    }
    match value {
        Value::Object(fields) => {
            if let Some(required) = object.get("required").and_then(Value::as_array) {
                for name in required.iter().filter_map(Value::as_str) {
                    if fields.get(name).is_none_or(Value::is_null) {
                        return Some(format!(
                            "{where_from} have no `{name}`, which its schema requires"
                        ));
                    }
                }
            }
            let declared = object.get("properties").and_then(Value::as_object);
            let allows_others = object.get("additionalProperties") != Some(&Value::Bool(false));
            for (name, given) in fields {
                let at = format!("{where_from}.{name}");
                match declared.and_then(|declared| declared.get(name)) {
                    Some(schema) => {
                        if let Some(problem) = check(schema, given, &at, depth + 1) {
                            return Some(problem);
                        }
                    }
                    None if !allows_others => {
                        return Some(format!(
                            "{where_from} have `{name}`, which its schema does not declare"
                        ));
                    }
                    None => {}
                }
            }
        }
        Value::Array(items) => {
            if let Some(count) = object.get("minItems").and_then(Value::as_u64) {
                if (items.len() as u64) < count {
                    return Some(format!(
                        "{where_from} hold {} item(s), where its schema asks for at least {count}",
                        items.len()
                    ));
                }
            }
            if let Some(count) = object.get("maxItems").and_then(Value::as_u64) {
                if items.len() as u64 > count {
                    return Some(format!(
                        "{where_from} hold {} item(s), where its schema allows at most {count}",
                        items.len()
                    ));
                }
            }
            if let Some(item) = object.get("items").filter(|items| items.is_object()) {
                for (index, item_given) in items.iter().enumerate() {
                    if let Some(problem) =
                        check(item, item_given, &format!("{where_from}[{index}]"), depth + 1)
                    {
                        return Some(problem);
                    }
                }
            }
        }
        _ => {}
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn problem_of(schema: Value, arguments: Value) -> Option<String> {
        problem(&schema, Some(&arguments))
    }

    #[test]
    fn a_value_of_another_type_than_its_schema_says_is_named_with_its_place() {
        let schema = json!({
            "type": "object",
            "required": ["order_id"],
            "properties": { "order_id": { "type": "integer" }, "note": { "type": ["string", "null"] } }
        });
        assert_eq!(problem_of(schema.clone(), json!({ "order_id": 4711 })), None);
        assert_eq!(problem_of(schema.clone(), json!({ "order_id": 4711, "note": null })), None);
        assert_eq!(
            problem_of(schema.clone(), json!({ "order_id": "4711" })),
            Some(
                "the arguments.order_id is the text `4711`, where its schema says integer"
                    .to_string()
            )
        );
        assert_eq!(
            problem_of(schema.clone(), json!({ "order_id": 4711, "note": 7 })),
            Some(
                "the arguments.note is a number, where its schema says string or null".to_string()
            )
        );
        // A number with a fraction is no integer.
        assert_eq!(
            problem_of(schema.clone(), json!({ "order_id": 47.5 })),
            Some("the arguments.order_id is a number, where its schema says integer".to_string())
        );
        // A required name left out, or given as null.
        assert_eq!(
            problem_of(schema.clone(), json!({})),
            Some("the arguments have no `order_id`, which its schema requires".to_string())
        );
        assert_eq!(
            problem_of(schema.clone(), json!({ "order_id": null })).map(|_| "null"),
            Some("null")
        );
        assert_eq!(problem(&schema, None).map(|_| "left out"), Some("left out"));
    }

    #[test]
    fn what_a_schema_allows_and_declares_is_checked_and_nothing_more() {
        let schema = json!({
            "type": "object",
            "properties": {
                "status": { "enum": ["open", "shipped"] },
                "tags": { "type": "array", "items": { "type": "string" }, "minItems": 1, "maxItems": 2 },
                "customer": {
                    "type": "object",
                    "properties": { "name": { "type": "string" }, "address": { "type": "object", "additionalProperties": false, "properties": { "city": { "type": "string" } } } },
                    "additionalProperties": false
                },
                "when": { "type": "string", "format": "date-time", "pattern": "^\\d{4}" }
            }
        });
        assert_eq!(
            problem_of(schema.clone(), json!({ "status": "packed" })).map(|p| p.starts_with(
                "the arguments.status is the text `packed`, which is not among the 2"
            )),
            Some(true)
        );
        assert_eq!(
            problem_of(schema.clone(), json!({ "tags": [] })),
            Some(
                "the arguments.tags hold 0 item(s), where its schema asks for at least 1"
                    .to_string()
            )
        );
        assert_eq!(
            problem_of(schema.clone(), json!({ "tags": ["a", "b", "c"] })),
            Some(
                "the arguments.tags hold 3 item(s), where its schema allows at most 2".to_string()
            )
        );
        assert_eq!(
            problem_of(schema.clone(), json!({ "tags": ["a", 1] })),
            Some("the arguments.tags[1] is a number, where its schema says string".to_string())
        );
        assert_eq!(
            problem_of(schema.clone(), json!({ "customer": { "name": "Ada", "vip": true } })),
            Some(
                "the arguments.customer have `vip`, which its schema does not declare".to_string()
            )
        );
        assert_eq!(
            problem_of(schema.clone(), json!({ "customer": { "address": { "zip": "12345" } } })),
            Some(
                "the arguments.customer.address have `zip`, which its schema does not declare"
                    .to_string()
            )
        );
        assert_eq!(
            problem_of(
                schema.clone(),
                json!({ "customer": { "name": "Ada", "address": { "city": "London" } } })
            ),
            None
        );
        // Keywords the mock does not read are not checked.
        assert_eq!(problem_of(schema.clone(), json!({ "when": "yesterday" })), None);
        // The object allows what it does not declare, since it does not say otherwise.
        assert_eq!(problem_of(schema.clone(), json!({ "anything": "goes" })), None);
        // A schema that is no object says nothing.
        assert_eq!(problem_of(json!(true), json!({ "order_id": "4711" })), None);
        assert_eq!(problem_of(json!({}), json!("anything")), None);
    }

    #[test]
    fn the_check_goes_so_deep_and_no_further() {
        // A list of lists of lists, `layers` deep, with a number of the wrong
        // type at the bottom: each level the same schema.
        let nested = |layers: usize| {
            let mut schema = json!({ "type": "string" });
            let mut value = json!(7);
            for _ in 0..layers {
                schema = json!({ "type": "array", "items": schema });
                value = json!([value]);
            }
            (schema, value)
        };
        // The number sits DEPTH levels under the arguments: the check
        // reaches it and names the place.
        let (schema, value) = nested(DEPTH);
        let found = problem_of(schema, value).expect("within the depth the wrong type is found");
        assert!(
            found.starts_with("the arguments") && found.ends_with("where its schema says string"),
            "{found}"
        );
        // One level deeper, the check stops and accepts.
        let (schema, value) = nested(DEPTH + 1);
        assert_eq!(problem_of(schema, value), None, "beyond the depth the check accepts");
    }
}
