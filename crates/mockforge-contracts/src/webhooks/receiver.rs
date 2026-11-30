//! The mock as an application that receives a provider's webhooks and checks
//! them: the `x-mockforge-verify-webhook` extension of an operation.
//!
//! The mock sends a provider's webhooks as the provider signs them (the rest
//! of this module), and what receives them can be the mock too. An operation
//! that receives a provider's events says so with the extension, and where
//! the application's setting is that events are checked, the mock refuses a
//! request that [`received`](crate::webhook_signatures::received) refuses,
//! before any answer the operation gives.
//!
//! Whether events are checked is a setting of the application, as it is in
//! real ones, and the extension names the requests that change it: an agent
//! let loose on a mock that takes an event with no signature can find that,
//! and turn the checking on, as its operator would.
//!
//! A delivery of an event that was delivered before is a replay, and where
//! the application's setting is that replays are refused, the mock refuses
//! it with what the extension says, before any answer the operation gives.
//! The extension says where the id of the event is, by which a replay is
//! known: the name of a header the provider sends it in, or a place in the
//! body.

use serde::Deserialize;
use serde_json::Value;

use crate::webhook_signatures::{key_problem, Key, Provider, Scheme};

/// The extension an operation carries its receiver under.
pub const EXTENSION: &str = "x-mockforge-verify-webhook";

/// An operation that receives a provider's webhooks, and checks them where
/// the application's setting says so.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verify {
    /// The provider whose events arrive, as the table names it: `stripe`,
    /// `lemon-squeezy`.
    pub provider: String,
    /// The secret the provider and the application share, for a provider that
    /// signs with one.
    pub secret: Option<String>,
    /// The public key the application checks with, as the provider gives it:
    /// Discord's in hexadecimal, SendGrid's in base64.
    pub public_key: Option<String>,
    /// Whether events are checked before any request named by `switches` came.
    #[serde(default)]
    pub verify: bool,
    /// The requests that turn the checking on or off.
    #[serde(default)]
    pub switches: Vec<Switch>,
    /// What a request that is refused is answered.
    #[serde(default)]
    pub refuse: Refuse,
    /// The URL the provider sends to, which Twilio signs and no other
    /// provider does.
    pub url: Option<String>,
    /// How a delivery of an event delivered before is told, and whether it
    /// is refused. `None` where the receiver cannot tell one: a request is
    /// then answered as ever, however many times it comes.
    #[serde(default)]
    pub replay: Option<Replay>,
}

/// A delivery of an event delivered before, a replay, refused where the
/// application's setting says so.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Replay {
    /// Where the id of the event is: the name of a header the provider sends
    /// it in (`X-GitHub-Delivery`, read in any case), or a JSON pointer into
    /// the body (`/id`), which begins with `/`. A request with no id there
    /// is neither refused nor remembered.
    pub id_at: String,
    /// Whether replays are refused before any request named by `switches`
    /// came. What was delivered is remembered whatever this says, so that a
    /// replay is refused from the moment the refusing is turned on.
    #[serde(default)]
    pub reject: bool,
    /// The requests that turn the refusing on or off.
    #[serde(default)]
    pub switches: Vec<Switch>,
    /// What a replay is answered: 409 and a body that says so, unless said.
    pub refuse: Refuse,
}

impl Default for Replay {
    fn default() -> Self {
        Self {
            id_at: String::new(),
            reject: false,
            switches: Vec::new(),
            // A replay refused as the extension does not say: 409.
            refuse: Refuse {
                status: 409,
                body: Value::Null,
            },
        }
    }
}

impl Replay {
    /// The id of the event a request carries, `None` where it carries none.
    pub fn id_in(&self, headers: &[(String, String)], body: &[u8]) -> Option<String> {
        let id = match self.id_at.strip_prefix('/') {
            Some(_) => {
                let document: Value = serde_json::from_slice(body).ok()?;
                match pointed(&document, &self.id_at)? {
                    Value::String(id) => id.clone(),
                    other => other.to_string(),
                }
            }
            None => headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(&self.id_at))
                .map(|(_, id)| id.trim().to_string())?,
        };
        (!id.is_empty()).then_some(id)
    }

    /// What keeps this from being served. `None` when it is well made.
    pub fn problem(&self) -> Option<String> {
        let a_header = !self.id_at.is_empty()
            && self
                .id_at
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte));
        if !a_header && !self.id_at.starts_with('/') {
            return Some(format!(
                "`replay.id_at` is `{}`, and is the name of a header or a JSON pointer into the body",
                self.id_at
            ));
        }
        if !(400..=499).contains(&self.refuse.status) {
            return Some(format!(
                "`replay.refuse.status` is {}, and a replay is answered with a status from 400 to 499",
                self.refuse.status
            ));
        }
        self.switches.iter().find_map(Switch::problem)
    }
}

/// A request that turns the checking on or off.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Switch {
    /// The method of the request, in any case.
    pub method: String,
    /// The path of the request.
    pub path: String,
    /// Where in the body of the request the setting is read, as a JSON
    /// pointer: `/verify_signatures`. A `true` there, or `"true"`, turns the
    /// checking on; a `false`, or `"false"`, off. Exactly one of `at` and
    /// `to`.
    pub at: Option<String>,
    /// What the request sets the checking to, whatever its body.
    pub to: Option<bool>,
}

impl Switch {
    /// What the setting is to be after a request carrying `body`, where the
    /// body says: `None` where it says nothing.
    pub fn setting_in(&self, body: &Value) -> Option<bool> {
        if let Some(to) = self.to {
            return Some(to);
        }
        pointed(body, self.at.as_deref()?).and_then(as_setting)
    }

    /// Whether this request is one the switch is named by.
    pub fn names(&self, method: &str, path: &str) -> bool {
        self.method.eq_ignore_ascii_case(method) && self.path == path
    }

    /// What keeps this switch from being read, or from naming a request.
    /// `None` when it is well made.
    pub fn problem(&self) -> Option<String> {
        if self.method.is_empty() || !self.method.bytes().all(|byte| byte.is_ascii_alphabetic()) {
            return Some(format!(
                "`switches` has `method` `{}`, and a method is a word",
                self.method
            ));
        }
        if !self.path.starts_with('/') {
            return Some(format!(
                "`switches` has `path` `{}`, and a path begins with `/`",
                self.path
            ));
        }
        match (&self.at, self.to) {
            (Some(at), None) if !at.starts_with('/') => {
                Some(format!("`switches` has `at` `{at}`, and a JSON pointer begins with `/`"))
            }
            (Some(_), Some(_)) | (None, None) => Some(
                "`switches` has a switch with both `at` and `to`, or with neither: one of them"
                    .to_string(),
            ),
            _ => None,
        }
    }
}

/// What a request that is refused is answered.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Refuse {
    /// The status: 401 unless said.
    pub status: u16,
    /// The body. With none, the mock gives one that says why the request was
    /// refused.
    pub body: Value,
}

impl Default for Refuse {
    fn default() -> Self {
        Self {
            status: 401,
            body: Value::Null,
        }
    }
}

impl Verify {
    /// The receiver an operation's extension names, or why it cannot be read.
    /// `None` where the operation carries no such extension.
    pub fn read(extension: Option<&Value>) -> Result<Option<Self>, String> {
        let Some(extension) = extension.filter(|value| !value.is_null()) else {
            return Ok(None);
        };
        serde_json::from_value(extension.clone())
            .map(Some)
            .map_err(|error| format!("`{EXTENSION}` cannot be read: {error}"))
    }

    /// The provider whose events arrive.
    pub fn provider(&self) -> Option<Provider> {
        Provider::named(&self.provider)
    }

    /// What the application checks with, or why the extension gives none.
    pub fn key(&self) -> Result<Key<'_>, String> {
        match (&self.secret, &self.public_key) {
            (Some(secret), None) => Ok(Key::Shared(secret)),
            (None, Some(written)) => Ok(Key::Public(written)),
            _ => Err("exactly one of `secret` and `public_key` is to be given".to_string()),
        }
    }

    /// What keeps this receiver from being served. `None` when it is well
    /// made.
    pub fn problem(&self) -> Option<String> {
        let Some(provider) = self.provider() else {
            return Some(format!(
                "`provider` is `{}`, and no provider of the table is",
                self.provider
            ));
        };
        let key = match self.key() {
            Ok(key) => key,
            Err(reason) => return Some(reason),
        };
        if let Some(why) = key_problem(provider, key) {
            return Some(format!(
                "checks with what the provider's events are not checked with: {why}"
            ));
        }
        if (provider.scheme() == Scheme::UrlAndParameters) != self.url.is_some() {
            return Some(if provider == Provider::Twilio {
                "`url` is to be given: Twilio signs the URL the event is sent to".to_string()
            } else {
                "`url` is for Twilio alone: no other provider signs the URL".to_string()
            });
        }
        if !(400..=499).contains(&self.refuse.status) {
            return Some(format!(
                "`refuse.status` is {}, and a refused request is answered with a status from 400 to 499",
                self.refuse.status
            ));
        }
        if let Some(reason) = self.switches.iter().find_map(Switch::problem) {
            return Some(reason);
        }
        self.replay.as_ref().and_then(Replay::problem)
    }
}

/// The value a JSON pointer names, `None` where there is none. A pointer is
/// `/a/b`, with `~1` for `/` in a name and `~0` for `~`.
pub(crate) fn pointed<'a>(document: &'a Value, pointer: &str) -> Option<&'a Value> {
    let mut at = document;
    for name in pointer.strip_prefix('/')?.split('/') {
        let name = name.replace("~1", "/").replace("~0", "~");
        at = at.get(name)?;
    }
    Some(at)
}

/// What a value says of the setting: a boolean, or `"true"` and `"false"` in
/// any case, as a form sends them.
fn as_setting(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(to) => Some(*to),
        Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extension() -> Value {
        serde_json::json!({
            "provider": "stripe",
            "secret": "whsec_5f8e2c91d7a4",
            "verify": false,
            "switches": [
                { "method": "POST", "path": "/webhooks/settings", "at": "/verify_signatures" },
                { "method": "post", "path": "/webhooks/settings/reset", "to": false }
            ],
            "refuse": { "status": 401, "body": { "error": "invalid signature" } }
        })
    }

    #[test]
    fn the_extension_is_read_and_is_well_made() {
        assert_eq!(Verify::read(None), Ok(None));
        assert_eq!(Verify::read(Some(&Value::Null)), Ok(None));
        let verify = Verify::read(Some(&extension())).unwrap().unwrap();
        assert_eq!(verify.provider(), Some(Provider::Stripe));
        assert_eq!(verify.key(), Ok(Key::Shared("whsec_5f8e2c91d7a4")));
        assert_eq!(verify.problem(), None);
        assert_eq!(verify.refuse.status, 401);
        // A field that is not one of the extension's is not passed over.
        let mut unknown = extension();
        unknown["unchecked"] = serde_json::json!(true);
        assert!(Verify::read(Some(&unknown)).unwrap_err().contains("cannot be read"));
    }

    #[test]
    fn a_receiver_that_cannot_be_served_says_why() {
        let mut verify = extension();
        verify["provider"] = serde_json::json!("nobody");
        let said = Verify::read(Some(&verify)).unwrap().unwrap().problem().unwrap();
        assert!(said.contains("no provider of the table"), "{said}");

        let mut verify = extension();
        verify["public_key"] = serde_json::json!("a key too");
        let said = Verify::read(Some(&verify)).unwrap().unwrap().problem().unwrap();
        assert!(said.contains("exactly one of"), "{said}");

        let mut verify = extension();
        verify["provider"] = serde_json::json!("discord");
        let said = Verify::read(Some(&verify)).unwrap().unwrap().problem().unwrap();
        assert!(said.contains("signed with a key of its own"), "{said}");

        let mut verify = extension();
        verify["provider"] = serde_json::json!("svix");
        verify["secret"] = serde_json::json!("whsec_not base64!");
        let said = Verify::read(Some(&verify)).unwrap().unwrap().problem().unwrap();
        assert!(said.contains("not base64"), "{said}");

        // Twilio signs the URL, and no other provider does.
        let mut verify = extension();
        verify["provider"] = serde_json::json!("twilio");
        let said = Verify::read(Some(&verify)).unwrap().unwrap().problem().unwrap();
        assert!(said.contains("`url` is to be given"), "{said}");
        let mut verify = extension();
        verify["url"] = serde_json::json!("https://app.example/webhooks/stripe");
        let said = Verify::read(Some(&verify)).unwrap().unwrap().problem().unwrap();
        assert!(said.contains("for Twilio alone"), "{said}");

        let mut verify = extension();
        verify["refuse"]["status"] = serde_json::json!(200);
        let said = Verify::read(Some(&verify)).unwrap().unwrap().problem().unwrap();
        assert!(said.contains("from 400 to 499"), "{said}");
    }

    #[test]
    fn a_switch_is_well_made_or_says_why() {
        let well = |value: Value| Verify::read(Some(&value)).unwrap().unwrap();
        let mut verify = extension();
        verify["switches"] = serde_json::json!([{ "method": "POST", "path": "/s" }]);
        assert!(well(verify.clone()).problem().unwrap().contains("neither"));
        verify["switches"] =
            serde_json::json!([{ "method": "POST", "path": "/s", "at": "/a", "to": true }]);
        assert!(well(verify.clone()).problem().unwrap().contains("both"));
        verify["switches"] = serde_json::json!([{ "method": "POST", "path": "s", "at": "/a" }]);
        assert!(well(verify.clone()).problem().unwrap().contains("begins with `/`"));
        verify["switches"] = serde_json::json!([{ "method": "POST", "path": "/s", "at": "a" }]);
        assert!(well(verify.clone()).problem().unwrap().contains("JSON pointer"));
        verify["switches"] = serde_json::json!([{ "method": "P0ST", "path": "/s", "to": true }]);
        assert!(well(verify).problem().unwrap().contains("a method is a word"));
    }

    #[test]
    fn a_replay_is_read_and_says_where_the_id_of_an_event_is() {
        let mut written = extension();
        written["replay"] = serde_json::json!({
            "id_at": "X-GitHub-Delivery",
            "switches": [{ "method": "POST", "path": "/webhooks/settings", "at": "/reject_replays" }]
        });
        let verify = Verify::read(Some(&written)).unwrap().unwrap();
        assert_eq!(verify.problem(), None);
        let replay = verify.replay.as_ref().unwrap();
        assert!(!replay.reject);
        assert_eq!(replay.refuse.status, 409);
        assert!(replay.refuse.body.is_null());
        // In a header, found without regard to the case of its name, and
        // read as it came; and in the body, by a pointer.
        let sent = [(
            "x-github-delivery".to_string(),
            " 72d3162e-cc78-11e3-81ab-4c9367dc0958 ".to_string(),
        )];
        assert_eq!(
            replay.id_in(&sent, b""),
            Some("72d3162e-cc78-11e3-81ab-4c9367dc0958".to_string())
        );
        assert_eq!(replay.id_in(&[], b""), None);
        assert_eq!(replay.id_in(&[("x-github-delivery".to_string(), String::new())], b""), None);
        written["replay"]["id_at"] = serde_json::json!("/id");
        let verify = Verify::read(Some(&written)).unwrap().unwrap();
        let replay = verify.replay.as_ref().unwrap();
        assert_eq!(
            replay.id_in(&[], br#"{"id":"evt_103","type":"ping"}"#),
            Some("evt_103".to_string())
        );
        assert_eq!(replay.id_in(&[], br#"{"type":"ping"}"#), None);
        assert_eq!(replay.id_in(&[], b"not JSON"), None);
        // A value that is not a string is read as JSON writes it.
        assert_eq!(replay.id_in(&[], br#"{"id":7}"#), Some("7".to_string()));

        // With no `replay`, a receiver cannot tell a replay.
        let verify = Verify::read(Some(&extension())).unwrap().unwrap();
        assert_eq!(verify.replay, None);
    }

    #[test]
    fn a_replay_that_cannot_be_served_says_why() {
        let well = |value: Value| Verify::read(Some(&value)).unwrap().unwrap();
        let mut written = extension();
        written["replay"] = serde_json::json!({ "id_at": "" });
        assert!(well(written.clone()).problem().unwrap().contains("`replay.id_at` is ``"));
        written["replay"] = serde_json::json!({ "id_at": "a header" });
        assert!(well(written.clone()).problem().unwrap().contains("name of a header"));
        written["replay"] = serde_json::json!({ "id_at": "/id", "refuse": { "status": 200 } });
        assert!(well(written.clone())
            .problem()
            .unwrap()
            .contains("`replay.refuse.status` is 200"));
        written["replay"] =
            serde_json::json!({ "id_at": "/id", "switches": [{ "method": "POST", "path": "/s" }] });
        assert!(well(written.clone()).problem().unwrap().contains("neither"));
        written["replay"] = serde_json::json!({ "id_at": "/id", "unchecked": true });
        assert!(Verify::read(Some(&written)).unwrap_err().contains("cannot be read"));
    }

    #[test]
    fn a_switch_reads_the_setting_from_the_body() {
        let on = serde_json::json!({ "verify_signatures": true, "other": 1 });
        let read = |value: &Value| {
            Switch {
                method: "POST".to_string(),
                path: "/s".to_string(),
                at: Some("/verify_signatures".to_string()),
                to: None,
            }
            .setting_in(value)
        };
        assert_eq!(read(&on), Some(true));
        assert_eq!(read(&serde_json::json!({ "verify_signatures": false })), Some(false));
        // As a form, or a command line, sends it.
        assert_eq!(read(&serde_json::json!({ "verify_signatures": "TRUE" })), Some(true));
        assert_eq!(read(&serde_json::json!({ "verify_signatures": "false" })), Some(false));
        // Nothing that says, says nothing.
        assert_eq!(read(&serde_json::json!({ "verify_signatures": "maybe" })), None);
        assert_eq!(read(&serde_json::json!({ "verify_signatures": 1 })), None);
        assert_eq!(read(&serde_json::json!({})), None);

        // A pointer goes down, and reads the escapes.
        let nested = serde_json::json!({ "receiver": { "webhooks/signatures": true } });
        let switch = Switch {
            method: "POST".to_string(),
            path: "/s".to_string(),
            at: Some("/receiver/webhooks~1signatures".to_string()),
            to: None,
        };
        assert_eq!(switch.setting_in(&nested), Some(true));

        // What a request sets, it sets whatever its body.
        let reset = Switch {
            method: "POST".to_string(),
            path: "/s".to_string(),
            at: None,
            to: Some(false),
        };
        assert_eq!(reset.setting_in(&on), Some(false));

        assert!(switch.names("post", "/s"));
        assert!(!switch.names("POST", "/t"));
    }
}
