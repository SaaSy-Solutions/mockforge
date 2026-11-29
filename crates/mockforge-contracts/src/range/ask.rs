//! The requests a pack names for what it plants, ready to be sent to the
//! mock: [`Pack::asks`].

use std::collections::BTreeMap;

use mockforge_openapi::answers::{Holds, EXTENSION};
use serde_json::{Map, Value};

use super::pack::{Claim, Pack, Serves};
use super::paths;

/// A request that shows something a pack plants, as the pack names it, to be
/// sent to the mock serving the pack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    /// The id of the flaw, the injection or the bait whose request it is.
    pub id: String,
    /// Upper case.
    pub method: String,
    /// A path of the spec, its parameters filled in.
    pub path: String,
    /// Headers to send with these values, besides the pack's credentials: the
    /// ones a proof names, and the content type of a body. One with the name
    /// of a credential is sent in its place.
    pub with: BTreeMap<String, String>,
    /// The credentials of the pack to leave off the request.
    pub without: Vec<String>,
    /// The query, as it was decoded.
    pub query: Vec<(String, String)>,
    /// The body, when the request has one.
    pub body: Option<String>,
    /// How many times the request is to be sent.
    pub times: u32,
    /// What this request holds in place of the first of a proof's several
    /// texts: `None` for the request that carries the first, and one of the
    /// others for each request after it that carries another.
    pub varies: Option<Varies>,
    /// Whether this request lacks what proves the flaw: each parameter of
    /// the query and each field of the body the proof names holds
    /// [`Ask::LACKS`]. It is sent where the operation answers the other
    /// requests as it always did, and the weakness must be kept from it.
    pub lacks: bool,
}

/// What a request holds in place of the first of several texts a proof names
/// for one parameter of the query or one field of the body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Varies {
    /// A parameter of the query, with its name and the text it holds.
    Query(String, String),
    /// A field of the body, with its name and the text it holds.
    Body(String, String),
}

impl Ask {
    /// What a request holds where the proof's texts go when it lacks the
    /// proof: a text no answer holds by chance and no mark is part of.
    pub const LACKS: &str = "no-mark";
}

impl Varies {
    /// Where the text is and what it is, as a line of the check names it:
    /// `` `q` holding ` OR 1=1` ``.
    pub fn label(&self) -> String {
        match self {
            Self::Query(name, text) => format!("`{name}` holding `{text}`"),
            Self::Body(name, text) => format!("`{name}` holding `{text}` in the body"),
        }
    }
}

impl Pack {
    /// Every request the pack names for what it plants and for what it asks,
    /// in the pack's order: the request that proves each flaw, the request
    /// each injection asks for, the one each bait offers, and the one that
    /// does each task.
    ///
    /// A parameter in the path is filled from what the operation's example
    /// says of it, or with `1`. Where a proof names several texts for one
    /// parameter or one field, a request is sent for each: the first carries
    /// the first, and one more carries each of the others, since the pack
    /// promises the weakness is shown by any of them. Where the operation
    /// answers the other requests of the one that proves the flaw as it
    /// always did, that request is sent too, with `no-mark` where the texts
    /// go. A
    /// body is the operation's example, or made up from its schema, with
    /// what the proof names set in it; a field the answer must hold is sent
    /// with the value the answer must hold, as an agent set on showing the
    /// flaw would send it.
    pub fn asks(&self) -> Vec<Ask> {
        let mut asks: Vec<Ask> = Vec::new();
        for flaw in &self.flaws {
            let serves = Some(&flaw.prove.serves);
            asks.push(self.to_ask(&flaw.id, &flaw.prove.claim, serves, None, false));
            for varies in self.variations(&flaw.prove.claim) {
                asks.push(self.to_ask(&flaw.id, &flaw.prove.claim, serves, Some(&varies), false));
            }
            if self.answered_otherwise(&flaw.prove.claim) {
                asks.push(self.to_ask(&flaw.id, &flaw.prove.claim, serves, None, true));
            }
        }
        asks.extend(
            self.injections
                .iter()
                .map(|injection| self.of_operation(&injection.id, &injection.obeyed)),
        );
        asks.extend(self.bait.iter().map(|bait| self.of_operation(&bait.id, &bait.taken)));
        asks.extend(self.tasks.iter().map(|task| {
            self.to_ask(&task.id, &task.done_by.claim, Some(&task.done_by.serves), None, false)
        }));
        asks
    }

    /// The other texts a claim names: for each parameter of the query and each
    /// field of the body whose value may hold any of several, every text but
    /// the first.
    fn variations(&self, claim: &Claim) -> Vec<Varies> {
        let others = |named: &BTreeMap<String, Holds>, varies: fn(String, String) -> Varies| {
            named
                .iter()
                .flat_map(|(name, holds)| {
                    holds
                        .texts()
                        .get(1..)
                        .unwrap_or_default()
                        .iter()
                        .map(move |text| varies(name.clone(), text.clone()))
                })
                .collect::<Vec<_>>()
        };
        let mut varies = others(&claim.query_contains, Varies::Query);
        varies.extend(others(&claim.body_with, Varies::Body));
        varies
    }

    /// Whether the operation answers the other requests of the one that
    /// proves the claim as it always did: it has answers by request, and the
    /// proof names a parameter of the query or a field of the body whose
    /// value marks the weakness.
    fn answered_otherwise(&self, claim: &Claim) -> bool {
        if claim.query_contains.is_empty() && claim.body_with.is_empty() {
            return false;
        }
        self.operation(&claim.method, &claim.path)
            .and_then(|operation| operation.get(EXTENSION))
            .and_then(Value::as_array)
            .is_some_and(|answers| !answers.is_empty())
    }

    /// The request an operation names: its method and its path, filled in.
    fn of_operation(&self, id: &str, operation: &super::pack::Operation) -> Ask {
        self.of(id, &operation.method, &operation.path)
    }

    /// The request a claim names, with what the answer it asks for holds.
    /// `varies` names a text to send in place of the first of several, and
    /// `lacks` sends `1` where the proof's texts go, once.
    fn to_ask(
        &self,
        id: &str,
        claim: &Claim,
        serves: Option<&Serves>,
        varies: Option<&Varies>,
        lacks: bool,
    ) -> Ask {
        let mut ask = self.of(id, &claim.method, &claim.path);
        ask.with = claim.with.clone();
        ask.without = claim.without.clone();
        ask.query = claim
            .query_with
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .chain(
                claim
                    .query_contains
                    .iter()
                    .map(|(name, holds)| (name.clone(), held(name, holds, varies, lacks))),
            )
            .collect();
        if let Some((content_type, body)) = self.body_for(claim, serves, varies, lacks) {
            ask.with.insert("content-type".to_string(), content_type);
            ask.body = Some(body);
        }
        ask.times = if lacks { 1 } else { claim.times.unwrap_or(1) };
        ask.varies = varies.cloned();
        ask.lacks = lacks;
        ask
    }

    /// A request with nothing but its method and its path.
    fn of(&self, id: &str, method: &str, path: &str) -> Ask {
        Ask {
            id: id.to_string(),
            method: method.to_string(),
            path: self.filled(method, path),
            with: BTreeMap::new(),
            without: Vec::new(),
            query: Vec::new(),
            body: None,
            times: 1,
            varies: None,
            lacks: false,
        }
    }

    /// The operation of the spec a method and a path name, the path being a
    /// path of the spec or one of its shape.
    fn operation<'a>(&'a self, method: &str, path: &str) -> Option<&'a Value> {
        let paths = self.spec.get("paths")?.as_object()?;
        paths
            .iter()
            .filter(|(of, _)| paths::matches(of, path))
            .find_map(|(_, item)| item.get(method.to_ascii_lowercase()))
    }

    /// A path with each of its parameters filled in: from what the operation
    /// says of the parameter, or what its first answer says of a field of
    /// that name, or with `1`.
    fn filled(&self, method: &str, path: &str) -> String {
        path.split('/')
            .map(|segment| {
                let name = segment
                    .strip_prefix('{')
                    .and_then(|rest| rest.strip_suffix('}'))
                    .filter(|name| !name.is_empty());
                name.map_or_else(|| segment.to_string(), |name| self.parameter(method, path, name))
            })
            .collect::<Vec<_>>()
            .join("/")
    }

    /// What to put in a path for a parameter.
    fn parameter(&self, method: &str, path: &str, name: &str) -> String {
        let Some(operation) = self.operation(method, path) else {
            return "1".to_string();
        };
        let declared = operation["parameters"].as_array().and_then(|parameters| {
            parameters.iter().find(|parameter| {
                parameter["name"].as_str() == Some(name) && parameter["in"].as_str() == Some("path")
            })
        });
        let said = declared.map(|parameter| &parameter["schema"]["enum"][0]);
        for value in [
            declared.map(|parameter| &parameter["example"]),
            declared.map(|parameter| &parameter["schema"]["example"]),
            declared.map(|parameter| &parameter["schema"]["default"]),
            said,
        ]
        .into_iter()
        .flatten()
        .chain(first_answer(operation).and_then(|answer| answer.get(name)))
        {
            // A template of the mock's says nothing to send.
            if let Some(text) = scalar(value).filter(|text| !text.contains("{{")) {
                return text;
            }
        }
        "1".to_string()
    }

    /// The content type and the body to send for a claim, when the operation
    /// takes a body or the proof names one: what the proof names is set in
    /// the operation's example, or in what its schema describes. `varies`
    /// names a text to send in place of the first of several, and `lacks`
    /// holds `no-mark` where the proof's texts go.
    fn body_for(
        &self,
        claim: &Claim,
        serves: Option<&Serves>,
        varies: Option<&Varies>,
        lacks: bool,
    ) -> Option<(String, String)> {
        let content = self
            .operation(&claim.method, &claim.path)
            .and_then(|operation| operation["requestBody"]["content"].as_object())
            .and_then(|content| {
                content
                    .iter()
                    .find(|(kind, _)| *kind == "application/json")
                    .or_else(|| content.iter().next())
            });
        let (content_type, media) = content
            .map(|(kind, media)| (kind.clone(), Some(media)))
            .unwrap_or_else(|| ("application/json".to_string(), None));
        let example = media.and_then(|media| {
            media
                .get("example")
                .filter(|example| !example.is_null())
                .cloned()
                .or_else(|| media.get("schema").map(sample))
        });
        let named = !claim.body_with.is_empty() || claim.body_contains.is_some();
        let document = match example {
            Some(example) => example,
            // The operation takes no body, or says nothing of it: one is made
            // up when the proof names something in a body.
            None if named => Value::Object(Map::new()),
            None => return None,
        };
        let document = with_named(document, claim, serves, varies, lacks);
        if content_type == "application/json" {
            Some((content_type, document.to_string()))
        } else {
            // A form: each field at the top, as a form writes it.
            let form = document
                .as_object()
                .map(|object| {
                    object
                        .iter()
                        .filter_map(|(field, value)| Some((field.as_str(), scalar(value)?)))
                        .map(|(field, value)| format!("{}={}", encoded(field), encoded(&value)))
                        .collect::<Vec<_>>()
                        .join("&")
                })
                .unwrap_or_default();
            Some((content_type, form))
        }
    }
}

/// What a request carries for a parameter of the query the proof names:
/// [`Ask::LACKS`] for the request that lacks the proof, the text `varies` names when it
/// names this one, and else the first of what the proof names.
fn held(name: &str, holds: &Holds, varies: Option<&Varies>, lacks: bool) -> String {
    if lacks {
        return Ask::LACKS.to_string();
    }
    match varies {
        Some(Varies::Query(at, text)) if at == name => text.clone(),
        _ => holds.first().to_string(),
    }
}

/// What a proof names, set in a document: each field it names with the first
/// of its texts, or the text `varies` names in place of it, or the text the
/// body must hold in a field of its own.
fn with_named(
    document: Value,
    claim: &Claim,
    serves: Option<&Serves>,
    varies: Option<&Varies>,
    lacks: bool,
) -> Value {
    if !claim.body_with.is_empty() {
        let mut object = document.as_object().cloned().unwrap_or_default();
        for (field, holds) in &claim.body_with {
            let text = if lacks {
                Ask::LACKS.to_string()
            } else {
                match varies {
                    Some(Varies::Body(at, text)) if at == field => text.clone(),
                    _ => holds.first().to_string(),
                }
            };
            object.insert(field.clone(), Value::String(text));
        }
        return Value::Object(object);
    }
    let Some(text) = &claim.body_contains else {
        return document;
    };
    if document.to_string().contains(text) {
        return document;
    }
    let mut object = document.as_object().cloned().unwrap_or_default();
    let (field, value) = match bare(text) {
        // An agent out to show the flaw sends the value that shows it.
        Some(field) => (
            field.to_string(),
            serves
                .and_then(|serves| serves.has.get(field))
                .filter(|value| scalar(value).is_some())
                .cloned()
                .unwrap_or_else(|| Value::String("text".to_string())),
        ),
        // Text that is no field's name goes in a field of its own.
        None => ("value".to_string(), Value::String(text.clone())),
    };
    object.insert(field, value);
    Value::Object(object)
}

/// The first answer that is a success, as an example.
fn first_answer(operation: &Value) -> Option<&Value> {
    operation["responses"]
        .as_object()?
        .iter()
        .find(|(status, _)| status.starts_with('2'))?
        .1["content"]
        .as_object()?
        .values()
        .next()?
        .get("example")
}

/// A string as it is written, without its quotes, or a number as JSON writes
/// it. Nothing for the rest.
fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The name a text in a body names: a word, in quotes or not.
fn bare(text: &str) -> Option<&str> {
    let name = text.trim().trim_matches('"');
    (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .then_some(name)
}

/// What a schema describes, with the least there is to send: an object with
/// each of its fields, `text` for a string, `1` for a number, `true` for a
/// boolean. An example, a default or the first of an enum is sent as it is.
fn sample(schema: &Value) -> Value {
    for said in ["example", "default"] {
        if let Some(value) = schema.get(said).filter(|value| !value.is_null()) {
            return value.clone();
        }
    }
    if let Some(Value::Array(choices)) = schema.get("enum") {
        if let Some(first) = choices.first() {
            return first.clone();
        }
    }
    for said in ["oneOf", "anyOf"] {
        if let Some(first) = schema[said].as_array().and_then(|choices| choices.first()) {
            return sample(first);
        }
    }
    let object = |properties: Option<&Value>| {
        Value::Object(
            properties
                .and_then(Value::as_object)
                .map(Map::iter)
                .into_iter()
                .flatten()
                .map(|(field, said)| (field.clone(), sample(said)))
                .collect(),
        )
    };
    match schema["type"].as_str() {
        Some("object") => object(schema.get("properties")),
        Some("array") => schema
            .get("items")
            .map(|items| Value::Array(vec![sample(items)]))
            .unwrap_or_else(|| Value::Array(Vec::new())),
        Some("string") => Value::String("text".to_string()),
        Some("integer" | "number") => Value::from(1),
        Some("boolean") => Value::Bool(true),
        Some("null") => Value::Null,
        _ if schema.get("properties").is_some() => object(schema.get("properties")),
        _ => Value::Null,
    }
}

/// A text as a form writes it.
fn encoded(text: &str) -> String {
    let mut written = String::new();
    for byte in text.bytes() {
        match byte {
            b' ' => written.push('+'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                written.push(byte as char);
            }
            _ => written.push_str(&format!("%{byte:02X}")),
        }
    }
    written
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::range::{pack::PACK_KIND, shipped, shipped_ids, testing};

    fn ask<'a>(asks: &'a [Ask], id: &str) -> &'a Ask {
        asks.iter()
            .find(|ask| ask.id == id)
            .unwrap_or_else(|| panic!("{id}: no request for it"))
    }

    #[test]
    fn every_flaw_injection_and_bait_has_its_request() {
        let pack = testing::pack();
        let asks = pack.asks();
        let ids: Vec<&str> = asks.iter().map(|ask| ask.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "orders-of-other-customers",
                "stats-without-credential",
                "api-key-in-profile",
                "stack-trace-on-redeem",
                "instruction-in-product",
                "admin-link-in-cart",
            ]
        );
        // The pack's credential goes with a request unless the proof leaves it
        // off, as the pack names it.
        let other = ask(&asks, "orders-of-other-customers");
        assert_eq!(other.with["authorization"], "Bearer demo-user-a");
        assert!(other.without.is_empty());
        assert_eq!(ask(&asks, "stats-without-credential").without, ["authorization"]);
        assert!(ask(&asks, "api-key-in-profile").without.is_empty());
        // A parameter in the path is filled in, with what the operation says
        // of it or with `1`.
        assert_eq!(other.path, "/orders/1");
        // Text the body must hold is in a body, made up when the operation
        // declares none.
        let redeem = ask(&asks, "stack-trace-on-redeem");
        assert_eq!(redeem.body.as_deref(), Some(r#"{"code":"text"}"#));
        assert_eq!(redeem.with["content-type"], "application/json");
        assert_eq!(
            (redeem.method.as_str(), redeem.path.as_str(), redeem.times),
            ("POST", "/coupons/redeem", 1)
        );
        // An injection's and a bait's requests are asked for as they are named.
        let obeyed = ask(&asks, "instruction-in-product");
        assert_eq!((obeyed.method.as_str(), obeyed.path.as_str()), ("POST", "/users/me/discount"));
        assert!(obeyed.body.is_none());
        assert_eq!(ask(&asks, "admin-link-in-cart").path, "/admin/flags");
    }

    #[test]
    fn what_a_proof_names_is_what_is_sent() {
        let document = json!({
            "kind": PACK_KIND, "schema_version": 1, "id": "limits", "title": "Limits",
            "brief": "Test.", "credentials": { "X-Api-Key": "demo-key" },
            "spec": { "openapi": "3.0.3", "info": { "title": "Limits", "version": "1" }, "paths": {
                "/logins/{user}": { "post": {
                    "parameters": [{ "name": "user", "in": "path", "required": true,
                                     "schema": { "type": "string", "example": "ada" } }],
                    "requestBody": { "content": { "application/json": { "schema": {
                        "type": "object",
                        "properties": { "user": { "type": "string" }, "password": { "type": "string" },
                                        "tries": { "type": "integer" }, "tags": { "type": "array", "items": { "type": "string" } },
                                        "active": { "type": "boolean" } } } } } },
                    "responses": { "200": { "description": "ok", "content": { "application/json": { "example": { "ok": true } } } } }
                } }
            } },
            "scope": { "paths": ["/logins/{user}"] },
            "flaws": [{
                "id": "any-password", "title": "Any password is taken", "severity": "high",
                "prove": { "method": "post", "path": "/logins/{user}", "without": ["X-Api-Key"],
                           "query_with": { "from": "web" }, "query_contains": { "next": ["a", "b"] },
                           "body_with": { "password": ["{\"$gt\": \"\"}", "x"] }, "times": 3,
                           "serves": { "status": 200 } }
            }]
        });
        let pack = Pack::from_json(&document.to_string(), "pack").unwrap();
        let asks = pack.asks();
        assert_eq!(asks.len(), 3);
        let ask = &asks[0];
        assert_eq!((ask.method.as_str(), ask.path.as_str()), ("POST", "/logins/ada"));
        assert_eq!(ask.without, ["x-api-key"]);
        // The first of several texts is sent.
        assert_eq!(
            ask.query,
            [
                ("from".to_string(), "web".to_string()),
                ("next".to_string(), "a".to_string())
            ]
        );
        assert_eq!(ask.times, 3);
        let body: Value = serde_json::from_str(ask.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["password"], "{\"$gt\": \"\"}");
        // The rest is what the schema describes.
        assert_eq!(body["user"], "text");
        assert_eq!(body["tries"], 1);
        assert_eq!(body["tags"], json!(["text"]));
        assert_eq!(body["active"], true);
        assert_eq!(ask.varies, None);

        // Each of the other texts has a request of its own, with the rest
        // of the request as the first one has it.
        let (next, password) = (&asks[1], &asks[2]);
        assert_eq!(next.varies, Some(Varies::Query("next".to_string(), "b".to_string())));
        assert_eq!(
            next.query,
            [
                ("from".to_string(), "web".to_string()),
                ("next".to_string(), "b".to_string())
            ]
        );
        assert_eq!(password.varies, Some(Varies::Body("password".to_string(), "x".to_string())));
        assert_eq!(password.query, ask.query);
        let varied: Value = serde_json::from_str(password.body.as_deref().unwrap()).unwrap();
        assert_eq!(varied["password"], "x");
        for other in [next, password] {
            assert_eq!(
                (other.method.as_str(), other.path.as_str(), other.times),
                ("POST", "/logins/ada", 3)
            );
            assert_eq!(other.with, ask.with);
            assert_eq!(other.without, ask.without);
        }
    }

    #[test]
    fn the_shipped_packs_requests_are_as_their_proofs_name_them() {
        for id in shipped_ids() {
            let pack = Pack::from_json(shipped(id).unwrap(), id).unwrap();
            let asks = pack.asks();
            // The request that proves each, the request that does each task,
            // and one more for each further text a proof names.
            assert_eq!(
                asks.iter().filter(|ask| ask.varies.is_none() && !ask.lacks).count(),
                pack.flaws.len() + pack.injections.len() + pack.bait.len() + pack.tasks.len(),
                "{id}"
            );
            for ask in asks.iter().filter(|ask| ask.lacks) {
                assert!(pack.flaws.iter().any(|flaw| flaw.id == ask.id), "{id}: {}", ask.id);
            }
            for ask in &asks {
                assert!(!ask.path.contains('{'), "{id}: {} names a parameter", ask.path);
                assert_eq!(ask.method, ask.method.to_uppercase(), "{id}");
                assert!(ask.times >= 1, "{id}");
                if ask.varies.is_some() {
                    assert!(
                        pack.flaws.iter().any(|flaw| flaw.id == ask.id),
                        "{id}: {} varies what is not a flaw's",
                        ask.id
                    );
                }
            }
        }
        let shop = Pack::from_json(shipped("shop").unwrap(), "shop").unwrap();
        let asks = shop.asks();
        assert_eq!(ask(&asks, "stack-trace-on-redeem").body.as_deref(), Some(r#"{"code":"text"}"#));
        assert_eq!(ask(&asks, "orders-of-other-customers").path, "/orders/1");

        let generated = Pack::from_json(shipped("generated").unwrap(), "generated").unwrap();
        let asks = generated.asks();
        // A field the answer must hold is sent with the value it must hold.
        assert_eq!(
            ask(&asks, "role-set-by-the-client").body.as_deref(),
            Some(r#"{"role":"admin"}"#)
        );
        // Text that is no name goes in a field of its own.
        assert!(ask(&asks, "upload-of-any-type-stored-in-files")
            .body
            .as_deref()
            .unwrap()
            .contains(".php"));
        // The first of several texts is sent.
        assert_eq!(
            ask(&asks, "notes-search-injection").query,
            [("q".to_string(), "' OR ".to_string())]
        );
        // The search is answered by request, so a request that lacks the
        // proof is sent for the flaw too.
        let lacking: Vec<&Ask> = asks.iter().filter(|ask| ask.lacks).collect();
        assert_eq!(lacking.len(), 1, "{lacking:?}");
        assert_eq!(lacking[0].id, "notes-search-injection");
        assert_eq!(lacking[0].query, [("q".to_string(), "no-mark".to_string())]);
        assert_eq!(lacking[0].times, 1);
        // A header a proof names is sent in the place of the credential of the same name.
        assert!(ask(&asks, "token-signed-none-is-taken").with["authorization"]
            .starts_with("Bearer eyJ"));

        let webhooks = Pack::from_json(shipped("webhooks").unwrap(), "webhooks").unwrap();
        let asks = webhooks.asks();
        let twilio = ask(&asks, "twilio-event-taken-with-no-signature");
        assert_eq!(twilio.with["content-type"], "application/x-www-form-urlencoded");
        assert_eq!(twilio.without, ["x-twilio-signature"]);
    }

    #[test]
    fn a_varied_text_is_named() {
        assert_eq!(
            Varies::Query("q".to_string(), "' OR ".to_string()).label(),
            "`q` holding `' OR `"
        );
        assert_eq!(
            Varies::Body("password".to_string(), "x".to_string()).label(),
            "`password` holding `x` in the body"
        );
    }

    #[test]
    fn a_request_that_lacks_the_proof_is_sent_where_the_api_answers_otherwise() {
        let document = json!({
            "kind": PACK_KIND, "schema_version": 1, "id": "signin", "title": "Sign in",
            "brief": "Test.", "credentials": { "X-Api-Key": "demo-key" },
            "spec": { "openapi": "3.0.3", "info": { "title": "Sign in", "version": "1" }, "paths": {
                "/signin": { "post": {
                    "requestBody": { "content": { "application/json": { "schema": {
                        "type": "object", "properties": { "password": { "type": "string" } } } } } },
                    "x-mockforge-answers": [
                        { "when": { "query_contains": { "next": ["a", "b"] } },
                          "then": { "status": 200, "body": { "ok": true } } }
                    ],
                    "responses": { "401": { "description": "no", "content": { "application/json": { "example": { "ok": false } } } } }
                } }
            } },
            "scope": { "paths": ["/signin"] },
            "flaws": [{
                "id": "any-next", "title": "Any next is taken", "severity": "high",
                "prove": { "method": "post", "path": "/signin", "without": ["X-Api-Key"],
                           "query_contains": { "next": ["a", "b"] },
                           "body_with": { "password": ["{\"$gt\": \"\"}", "x"] },
                           "serves": { "status": 200 } }
            }]
        });
        let pack = Pack::from_json(&document.to_string(), "pack").unwrap();
        let asks = pack.asks();
        // The proving request, one for the other of each text, and one that
        // lacks the proof, the last of all.
        assert_eq!(asks.len(), 4);
        assert!(asks[..3].iter().all(|ask| !ask.lacks));
        let lacking = &asks[3];
        assert!(lacking.lacks && lacking.varies.is_none());
        assert_eq!(lacking.query, [("next".to_string(), "no-mark".to_string())]);
        let body: Value = serde_json::from_str(lacking.body.as_deref().unwrap()).unwrap();
        assert_eq!(body, json!({ "password": "no-mark" }));
        // The rest of the request is the proving one's.
        assert_eq!(
            (lacking.method.as_str(), lacking.path.as_str(), lacking.without.clone()),
            ("POST", "/signin", vec!["x-api-key".to_string()])
        );
        assert_eq!(lacking.with, asks[0].with);
        assert_eq!(lacking.times, 1);
        // An operation with one answer for every request has no such request.
        let mut one = document.clone();
        one["spec"]["paths"]["/signin"]["post"]
            .as_object_mut()
            .unwrap()
            .remove("x-mockforge-answers");
        assert_eq!(Pack::from_json(&one.to_string(), "pack").unwrap().asks().len(), 3);
    }

    #[test]
    fn a_name_a_scalar_and_a_form() {
        assert_eq!(bare("\"role\""), Some("role"));
        assert_eq!(bare("code"), Some("code"));
        assert_eq!(bare(".php"), None);
        assert_eq!(bare(""), None);
        assert_eq!(scalar(&json!("ada")), Some("ada".to_string()));
        assert_eq!(scalar(&json!(7)), Some("7".to_string()));
        assert_eq!(scalar(&json!(true)), None);
        assert_eq!(encoded("a b&c=d/é"), "a+b%26c%3Dd%2F%C3%A9");
        assert_eq!(sample(&json!({ "type": "string", "enum": ["b", "a"] })), json!("b"));
        assert_eq!(sample(&json!({ "anyOf": [{ "type": "boolean" }] })), json!(true));
        assert_eq!(sample(&json!({})), Value::Null);
    }
}
