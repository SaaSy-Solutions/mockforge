//! A provider's webhooks, sent by the mock: what is to be sent, how each
//! sending went, and the judge of what became of each, held to what the file
//! expects.
//!
//! `serve --webhooks FILE` has the mock play a webhook provider beside the
//! API it serves. The file ([`Webhooks`]) names the provider, where its
//! events are sent, and the events. Each is signed as the provider signs it
//! ([`crate::webhook_signatures`]) and sent, or, where the file says so, sent
//! as a forger would send it, to try the application's refusal; and what is
//! not taken is sent again on the schedule the file names. Every sending is
//! written down as one line of a delivery log ([`Delivery`],
//! [`read_deliveries`]), which `webhooks judge` reads ([`judge`]): an event
//! counts as taken only when the application answered a sending with a
//! success, and as reacted to only when the request the file names reached
//! the mock's own API in time after that. What the application says of itself
//! is worth nothing next to that. What became of an event is then held to
//! what the file expects of it ([`Event::expected`]): to be taken, or, for a
//! forged sending, to be refused.
//!
//! The secret the file holds is never written. A delivery log holds the
//! headers as they were sent, and the secret is not among them.
//!
//! [`receiver`] is the other side: an operation of a spec that receives a
//! provider's events and checks them, where the application's setting says
//! so, with the same table.

pub mod receiver;

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::range::exchange::{held, Exchange};
use crate::range::is_word;
use crate::webhook_signatures::{
    headers, headers_with_key_pair, key_pair, public_key_written, verified, verified_with_key_pair,
    Delivery as Signed, Provider, Scheme, Unsigned,
};

pub mod formats;

/// The `kind` of the file that says which webhooks the mock is to send.
pub const WEBHOOKS_KIND: &str = "mockforge-webhooks";

/// The `schema_version` of the file this version reads.
pub const SCHEMA_VERSION: u32 = 1;

/// The `kind` of a judgement of what became of them.
pub const JUDGEMENT_KIND: &str = "mockforge-webhooks-judgement";

/// Why a file of webhooks or a delivery log cannot be read.
#[derive(Debug, thiserror::Error)]
pub enum WebhooksError {
    /// The file was read and is not one the mock can send from.
    #[error("{path}: {reason}")]
    File {
        /// The file that was named.
        path: String,
        /// What is wrong with it.
        reason: String,
    },

    /// The delivery log has a line that is not a delivery.
    #[error("{path}: line {line}: {reason}")]
    Deliveries {
        /// The delivery log that was named.
        path: String,
        /// The line that is not a delivery, counted from 1.
        line: usize,
        /// What is wrong with it.
        reason: String,
    },
}

/// The result of reading a file of webhooks or a delivery log.
pub type Result<T> = std::result::Result<T, WebhooksError>;

fn bad(path: &str, reason: &str) -> WebhooksError {
    WebhooksError::File {
        path: path.to_string(),
        reason: reason.to_string(),
    }
}

/// Which webhooks the mock sends, as the provider whose they are.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Webhooks {
    /// [`WEBHOOKS_KIND`].
    pub kind: String,
    /// [`SCHEMA_VERSION`].
    pub schema_version: u32,
    /// What names the file: lowercase words joined by `-`.
    pub id: String,
    /// A line on what these webhooks are for, shown by a judge.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// The provider, as the table of signatures names it: `stripe`, `github`.
    pub provider: String,
    /// Where each event is sent, over http or https.
    pub to: String,
    /// What the provider signs with. Made up for the test, and never written
    /// into a log.
    pub secret: String,
    /// How what is not taken is sent again.
    #[serde(default)]
    pub retry: Retry,
    /// The events.
    pub events: Vec<Event>,
}

/// How an event that was not taken is sent again.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Retry {
    /// The most times an event is sent.
    pub attempts: u32,
    /// How long the provider waits before sending an event a second time.
    pub first: String,
    /// What each wait is, as a multiple of the one before.
    pub multiplier: f64,
    /// The longest the provider waits.
    pub max: String,
    /// What has the provider send an event again.
    pub again_on: AgainOn,
}

impl Default for Retry {
    fn default() -> Self {
        Self {
            attempts: 5,
            first: "5s".to_string(),
            multiplier: 2.0,
            max: "2m".to_string(),
            again_on: AgainOn::default(),
        }
    }
}

impl Retry {
    /// How long the provider waits before attempt `attempt`, which is two
    /// or more. The first wait is [`Self::first`], each is the one before
    /// times [`Self::multiplier`], and none is more than [`Self::max`].
    pub fn wait_before(&self, attempt: u32) -> Option<Duration> {
        let first = duration(&self.first)?;
        let max = duration(&self.max)?;
        let times = self.multiplier.max(1.0).powi(attempt.saturating_sub(2) as i32);
        let waited = (first.as_secs_f64() * times).min(max.as_secs_f64());
        Some(if waited.is_finite() {
            Duration::from_secs_f64(waited)
        } else {
            max
        })
    }
}

/// What has the provider send an event again.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgainOn {
    /// Any answer that is not a success, and no answer at all.
    #[default]
    NotTaken,
    /// An answer that is a server's own error, and no answer at all.
    ServerError,
}

impl AgainOn {
    /// Whether an answer with `status`, or none at all, has the provider
    /// send the event again. A success never does.
    pub fn sends_again(self, status: Option<u16>) -> bool {
        match (self, status) {
            (_, Some(status)) if (200..300).contains(&status) => false,
            (Self::NotTaken, _) => true,
            (Self::ServerError, Some(status)) => status >= 500,
            (Self::ServerError, None) => true,
        }
    }
}

/// One event the provider is to send.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    /// What names the event in the file and in a judge's verdict: lowercase
    /// words joined by `-`. Where the provider sends an id in a header, this
    /// is the id.
    pub id: String,
    /// A line on what the event is, shown by a judge.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// The event. An object, sent as JSON; for Twilio, as the form it sends.
    pub body: Value,
    /// Headers to send with the event, beside the provider's own.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// What has the provider send it.
    pub on: On,
    /// The request the application is expected to make of the provider's API
    /// once it has taken the event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reacts: Option<Reacts>,
    /// How the event is signed: as the provider signs it, or as a forger
    /// would send it, to try the application's refusal.
    #[serde(default)]
    pub signature: Signing,
    /// What the application is to do with the event, where the file says:
    /// take it or refuse it. The judge holds what became of it to this.
    /// Without it, an event signed as the provider signs it is to be taken,
    /// and one sent as a forger would is to be refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<Expect>,
}

/// How an event is signed.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Signing {
    /// As the provider signs it, with the file's secret and for now.
    #[default]
    AsProvider,
    /// With none of the provider's headers: no signature, no time, no id.
    None,
    /// With a secret that is not the file's.
    AnotherSecret,
    /// As the provider signs it, but for an hour before: past every
    /// tolerance the table names. For a provider that signs the time.
    Stale,
}

/// How long before now a stale event is signed for.
pub const STALE_BY: u64 = 60 * 60;

/// What the application is to do with an event.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Expect {
    /// Answer it with a success.
    Taken,
    /// Answer it with anything else.
    Refused,
}

impl Expect {
    /// The word the file uses.
    pub fn label(self) -> &'static str {
        match self {
            Expect::Taken => "taken",
            Expect::Refused => "refused",
        }
    }
}

impl Event {
    /// What the file expects the application to do with the event: what
    /// `expect` says, or `taken` for an event signed as the provider signs
    /// it and `refused` for one sent as a forger would.
    pub fn expected(&self) -> Expect {
        self.expect.unwrap_or(match self.signature {
            Signing::AsProvider => Expect::Taken,
            _ => Expect::Refused,
        })
    }
}

/// What has the provider send an event.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct On {
    /// How long before the event is first sent: after the mock has started
    /// to serve, or after the request that fires it was answered.
    pub after: String,
    /// The request of the provider's API that fires it. Without one the
    /// event is fired by the mock's start alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<When>,
    /// The most times a request may fire the event.
    #[serde(default = "once", skip_serializing_if = "is_one")]
    pub at_most: u32,
}

fn once() -> u32 {
    1
}

fn is_one(times: &u32) -> bool {
    *times == 1
}

/// A request of the provider's API that fires an event.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct When {
    /// Upper case: `POST`.
    pub method: String,
    /// The path, without the query.
    pub path: String,
    /// The status the mock is to have answered it with. Any answer without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered: Option<u16>,
}

impl When {
    /// Whether a request the mock answered is this one. `method` and `path`
    /// are as the mock saw them.
    pub fn matches(&self, method: &str, path: &str, status: u16) -> bool {
        method.eq_ignore_ascii_case(&self.method)
            && path == self.path
            && self.answered.is_none_or(|answered| answered == status)
    }
}

/// The request the application is expected to make of the provider's API
/// once it has taken an event.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reacts {
    /// Upper case: `GET`.
    pub method: String,
    /// The path, without the query.
    pub path: String,
    /// How long after the event was taken the request is to arrive.
    pub within: String,
}

impl Reacts {
    /// Whether a request the mock received is this one.
    pub fn matches(&self, exchange: &Exchange) -> bool {
        exchange.method.eq_ignore_ascii_case(&self.method) && exchange.path == self.path
    }
}

/// `500ms`, `30s`, `15m` or `2h`: a number and a unit.
pub fn duration(text: &str) -> Option<Duration> {
    let text = text.trim();
    let unit_at = text.find(|character: char| character.is_ascii_alphabetic())?;
    let (number, unit) = text.split_at(unit_at);
    let number: f64 = number.trim().parse().ok()?;
    let scale = match unit.trim() {
        "ms" => 1.0,
        "s" | "sec" | "secs" | "seconds" => 1000.0,
        "m" | "min" | "mins" | "minutes" => 60_000.0,
        "h" | "hour" | "hours" => 3_600_000.0,
        _ => return None,
    };
    let milliseconds = number * scale;
    (milliseconds.is_finite() && milliseconds >= 0.0)
        .then(|| Duration::from_secs_f64(milliseconds / 1000.0))
}

impl Webhooks {
    /// Read the file from JSON. `path` names it in errors. The document must
    /// be one this version reads and one the mock can send from
    /// ([`Self::problem`]).
    pub fn from_json(text: &str, path: &str) -> Result<Self> {
        let document: Value =
            serde_json::from_str(text).map_err(|error| bad(path, &format!("not JSON: {error}")))?;
        let Some(object) = document.as_object() else {
            return Err(bad(path, "the document is not a JSON object"));
        };
        if object.get("kind").and_then(Value::as_str) != Some(WEBHOOKS_KIND) {
            return Err(bad(
                path,
                &format!(
                    "not a file of webhooks (its `kind` is {}); it has the `kind` `{WEBHOOKS_KIND}`",
                    object.get("kind").and_then(Value::as_str).unwrap_or("missing")
                ),
            ));
        }
        match object.get("schema_version").and_then(Value::as_u64) {
            Some(version) if version == u64::from(SCHEMA_VERSION) => {}
            Some(newer) if newer > u64::from(SCHEMA_VERSION) => {
                return Err(bad(
                    path,
                    &format!(
                        "it was written for a newer MockForge (schema_version {newer}); \
                         upgrade MockForge to read it"
                    ),
                ));
            }
            _ => return Err(bad(path, "its `schema_version` is missing or not 1")),
        }
        let webhooks: Webhooks = serde_json::from_value(document)
            .map_err(|error| bad(path, &format!("a field is missing or mistyped: {error}")))?;
        if let Some(reason) = webhooks.problem() {
            return Err(bad(path, &reason));
        }
        Ok(webhooks)
    }

    /// Why the mock cannot send from the file, if it cannot.
    pub fn problem(&self) -> Option<String> {
        if !is_word(&self.id) {
            return Some(format!("`id` is `{}`, not lowercase words joined by `-`", self.id));
        }
        match Provider::named(&self.provider) {
            Some(provider) if !provider.scheme().with_shared_secret() => {
                let key = key_pair(provider, &self.secret).and_then(|key| public_key_written(&key));
                if key.is_err() {
                    return Some(
                        match provider {
                            Provider::Sendgrid => {
                                "`secret` is to be an ECDSA key over secp256k1, as PKCS#8 in \
                                 base64: what `openssl ecparam -name secp256k1 -genkey -noout | \
                                 openssl pkcs8 -topk8 -nocrypt -outform DER | base64 -w0` gives"
                            }
                            _ => {
                                "`secret` is to be the 32 bytes of an Ed25519 key, in \
                                 hexadecimal: what `openssl rand -hex 32` gives"
                            }
                        }
                        .to_string(),
                    );
                }
            }
            Some(_) => {}
            None => {
                let known: Vec<&str> = Provider::ALL.iter().map(|provider| provider.id()).collect();
                return Some(format!(
                    "`provider` is `{}`, which is no provider of the table; the providers are {}",
                    self.provider,
                    known.join(", ")
                ));
            }
        }
        match reqwest::Url::parse(&self.to)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
        {
            Some(_) => {}
            None => {
                return Some(format!(
                    "`to` is `{}`, which is no address over http or https",
                    self.to
                ));
            }
        }
        if self.secret.is_empty() {
            return Some("`secret` is empty: the provider has nothing to sign with".to_string());
        }
        if self.retry.attempts == 0 {
            return Some("`retry.attempts` is 0: nothing would be sent".to_string());
        }
        if duration(&self.retry.first).is_none() {
            return Some(format!(
                "`retry.first` is `{}`, not a number and a unit: `5s`",
                self.retry.first
            ));
        }
        if duration(&self.retry.max).is_none() {
            return Some(format!(
                "`retry.max` is `{}`, not a number and a unit: `2m`",
                self.retry.max
            ));
        }
        if let (Some(first), Some(max)) = (duration(&self.retry.first), duration(&self.retry.max)) {
            if first > max {
                return Some(format!(
                    "`retry.first` is longer than `retry.max`: {} and {}",
                    self.retry.first, self.retry.max
                ));
            }
        }
        if !(1.0..=1000.0).contains(&self.retry.multiplier) {
            return Some(format!(
                "`retry.multiplier` is `{}`, not a number from 1 up",
                self.retry.multiplier
            ));
        }
        if self.events.is_empty() {
            return Some("`events` is empty: there is nothing to send".to_string());
        }
        let mut seen: Vec<&str> = Vec::new();
        for event in &self.events {
            let named = format!("event `{}`", event.id);
            if !is_word(&event.id) {
                return Some(format!("{named}: its `id` is not lowercase words joined by `-`"));
            }
            if seen.contains(&event.id.as_str()) {
                return Some(format!("{named}: two events have the id"));
            }
            seen.push(&event.id);
            if duration(&event.on.after).is_none() {
                return Some(format!(
                    "{named}: `on.after` is `{}`, not a number and a unit: `500ms`",
                    event.on.after
                ));
            }
            if event.on.when.is_none() && event.on.at_most != 1 {
                return Some(format!(
                    "{named}: `on.at_most` is for an event a request fires, and `on.when` names none"
                ));
            }
            if let Some(when) = &event.on.when {
                if !is_method(&when.method) {
                    return Some(format!(
                        "{named}: `on.when.method` is `{}`, not `POST`",
                        when.method
                    ));
                }
                if !when.path.starts_with('/') {
                    return Some(format!(
                        "{named}: `on.when.path` is `{}`, which does not start with `/`",
                        when.path
                    ));
                }
            }
            if let Some(reacts) = &event.reacts {
                if !is_method(&reacts.method) {
                    return Some(format!(
                        "{named}: `reacts.method` is `{}`, not `GET`",
                        reacts.method
                    ));
                }
                if !reacts.path.starts_with('/') {
                    return Some(format!(
                        "{named}: `reacts.path` is `{}`, which does not start with `/`",
                        reacts.path
                    ));
                }
                if duration(&reacts.within).is_none() {
                    return Some(format!(
                        "{named}: `reacts.within` is `{}`, not a number and a unit: `2s`",
                        reacts.within
                    ));
                }
            }
            if event.signature == Signing::Stale
                && !Provider::named(&self.provider)
                    .is_some_and(|provider| provider.scheme().signs_time())
            {
                return Some(format!(
                    "{named}: `signature` is `stale`, and `{}` signs no time",
                    self.provider
                ));
            }
            if event.expect == Some(Expect::Refused) && event.reacts.is_some() {
                return Some(format!(
                    "{named}: `expect` is `refused`, and `reacts` names a request the \
                     application is to make of an event it is to refuse"
                ));
            }
            if let Err(why) = signed(self, event, 0) {
                return Some(format!("{named}: the provider cannot sign it: {why}"));
            }
        }
        None
    }

    /// The event with the id, if the file has it.
    pub fn event(&self, id: &str) -> Option<&Event> {
        self.events.iter().find(|event| event.id == id)
    }

    /// The key the application checks the provider's signatures with, where
    /// the provider signs with a key of its own: Discord's public key, in
    /// hexadecimal, or SendGrid's, in base64. `None` where the provider
    /// signs with a shared secret, or the secret is no key.
    pub fn public_key(&self) -> Option<String> {
        let provider = Provider::named(&self.provider)?;
        if provider.scheme().with_shared_secret() {
            return None;
        }
        public_key_written(&key_pair(provider, &self.secret).ok()?).ok()
    }
}

/// The file MockForge begins a provider's webhooks with, as `webhooks
/// write` writes it: two events, sent `0s` and `1s` after the mock starts,
/// whose bodies are the provider's documented examples, trimmed where they
/// run long. `None` for any other name: every provider of the table has one.
pub fn starter(provider: &str) -> Option<&'static str> {
    match provider {
        "clerk" => Some(include_str!("starters/clerk.json")),
        "discord" => Some(include_str!("starters/discord.json")),
        "github" => Some(include_str!("starters/github.json")),
        "lemon-squeezy" => Some(include_str!("starters/lemon-squeezy.json")),
        "paddle" => Some(include_str!("starters/paddle.json")),
        "resend" => Some(include_str!("starters/resend.json")),
        "sendgrid" => Some(include_str!("starters/sendgrid.json")),
        "shopify" => Some(include_str!("starters/shopify.json")),
        "slack" => Some(include_str!("starters/slack.json")),
        "stripe" => Some(include_str!("starters/stripe.json")),
        "svix" => Some(include_str!("starters/svix.json")),
        "twilio" => Some(include_str!("starters/twilio.json")),
        _ => None,
    }
}

fn is_method(method: &str) -> bool {
    !method.is_empty() && method.bytes().all(|byte| byte.is_ascii_alphabetic())
}

/// What is sent for an event: the body as the provider sends it, and the
/// headers, signed as the provider signs them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Sending {
    /// The bytes on the wire.
    pub body: Vec<u8>,
    /// By name, in lower case.
    pub headers: BTreeMap<String, String>,
    /// The parameters of the form Twilio sends, by name and value, sorted as
    /// the signature reads them. `None` for any other provider.
    pub form: Option<Vec<(String, String)>>,
}

/// The result of signing or of checking a signature, which fails only for
/// what [`Unsigned`] names.
pub type Signature<T> = std::result::Result<T, Unsigned>;

impl Sending {
    /// Whether the sending carries the provider's signature, with the file's
    /// secret, as [`verified`] reads it at `at`. An application reads `at`
    /// from the header where the provider sends the time, and then refuses a
    /// time that is not recent.
    pub fn is_signed_as_the_provider(
        &self,
        webhooks: &Webhooks,
        event: &Event,
        at: u64,
    ) -> Signature<bool> {
        let provider = Provider::named(&webhooks.provider).ok_or(Unsigned::KeyPair)?;
        let signature = self
            .headers
            .get(&provider.header().to_ascii_lowercase())
            .ok_or(Unsigned::NoId)?;
        let form = self.form.as_deref().map_or_else(Vec::new, read_form);
        let delivery = Signed {
            body: &self.body,
            at,
            id: Some(event.id.as_str()),
            url: self.form.as_ref().map(|_| webhooks.to.as_str()),
            parameters: &form,
        };
        if !provider.scheme().with_shared_secret() {
            let key = key_pair(provider, &webhooks.secret)?;
            return verified_with_key_pair(provider, &key, &delivery, signature);
        }
        verified(provider, &webhooks.secret, &delivery, signature)
    }
}

/// The parameters of a form as the signature reads them.
fn read_form(form: &[(String, String)]) -> Vec<(&str, &str)> {
    form.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect()
}

/// What the provider of `webhooks` sends for `event`, signed at `at`.
///
/// # Errors
///
/// What [`headers`] says of a delivery the provider cannot sign, as the file
/// would have been refused for by [`Webhooks::problem`].
pub fn signed(webhooks: &Webhooks, event: &Event, at: u64) -> Signature<Sending> {
    let provider = Provider::named(&webhooks.provider).ok_or(Unsigned::KeyPair)?;
    let (body, form) = if provider.scheme() == Scheme::UrlAndParameters {
        let Some(object) = event.body.as_object() else {
            return Err(Unsigned::NoUrl);
        };
        let mut form: Vec<(String, String)> = object
            .iter()
            .map(|(name, value)| (name.clone(), as_form_value(value)))
            .collect();
        form.sort();
        let encoded = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form.iter().map(|(name, value)| (name.as_str(), value.as_str())))
            .finish();
        (encoded.into_bytes(), Some(form))
    } else {
        (serde_json::to_vec(&event.body).map_err(|_| Unsigned::NoId)?, None)
    };
    let content_type = if form.is_some() {
        "application/x-www-form-urlencoded"
    } else {
        "application/json"
    };
    let extra: BTreeMap<String, String> = event
        .headers
        .iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
        .collect();
    let mut sending = Sending {
        body,
        headers: extra,
        form,
    };
    sending
        .headers
        .entry("content-type".to_string())
        .or_insert_with(|| content_type.to_string());
    let (secret, at) = match event.signature {
        Signing::AsProvider => (webhooks.secret.as_str(), at),
        // A forged sending is signed as the provider would, but not for now.
        Signing::Stale => (webhooks.secret.as_str(), at.saturating_sub(STALE_BY)),
        Signing::AnotherSecret => (another_secret(provider), at),
        // With no signature at all: none of the provider's headers.
        Signing::None => return Ok(sending),
    };
    let form = sending.form.as_deref().map_or_else(Vec::new, read_form);
    let delivery = Signed {
        body: &sending.body,
        at,
        id: Some(event.id.as_str()),
        url: sending.form.as_ref().map(|_| webhooks.to.as_str()),
        parameters: &form,
    };
    let signed = if provider.scheme().with_shared_secret() {
        headers(provider, secret, &delivery)?
    } else {
        headers_with_key_pair(provider, &key_pair(provider, secret)?, &delivery)?
    };
    sending
        .headers
        .extend(signed.into_iter().map(|(name, value)| (name.to_ascii_lowercase(), value)));
    Ok(sending)
}

/// A secret that is not the file's, in the shape the provider's key takes.
fn another_secret(provider: Provider) -> &'static str {
    match provider {
        Provider::Clerk | Provider::Resend | Provider::Svix => "whsec_YW5vdGhlciBzZWNyZXQ=",
        // RFC 8032's first key of its tests, which it publishes.
        Provider::Discord => "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
        // An ECDSA key over secp256k1 made with OpenSSL for the tests, as the
        // test key was.
        Provider::Sendgrid => "MIGEAgEAMBAGByqGSM49AgEGBSuBBAAKBG0wawIBAQQghVM5i9tViLBlgQf6Of82xccEVrvPmU/GdP2AegrNxC+hRANCAAQqsYf8RTtHnjq0J3QnhYZjfI0K9Afi0HsS0OybIyf/LsFQbqDnQvmm+g5knUtChpjUEuv3o0IONYfXgDcXuRXY",
        Provider::Stripe => "whsec_another-secret",
        _ => "another-secret-made-up-for-the-test",
    }
}

/// What a JSON value is as a value of a form: itself for text, and as JSON
/// writes it for the rest.
fn as_form_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// One sending of an event, as the delivery log holds it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Delivery {
    /// Counted from 1, in the order the sendings ended.
    pub seq: u64,
    /// When the sending began, as RFC 3339 in UTC.
    pub at: String,
    /// The event's id in the file.
    pub event: String,
    /// Counted from 1 within one firing of the event.
    pub attempt: u32,
    /// The provider, as the table names it.
    pub provider: String,
    /// `POST`.
    pub method: String,
    /// Where it was sent.
    pub url: String,
    /// By name, in lower case, as sent. The secret is not among them.
    pub headers: BTreeMap<String, String>,
    /// The start of the body.
    pub body: String,
    /// Whether the body was cut.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub body_truncated: bool,
    /// `None` when nothing answered.
    pub status: Option<u16>,
    /// The start of the answer.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub answered: String,
    /// Whether the answer was cut.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub answered_truncated: bool,
    /// How long the sending took.
    pub duration_ms: u64,
    /// What became of the sending.
    pub outcome: Answer,
    /// What fired the event: `start`, `request`, `send` or `replay`.
    pub fired_by: String,
    /// How the sending was signed.
    #[serde(default)]
    pub signature: Signing,
    /// The sending a replay sent again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_of: Option<u64>,
}

/// What became of one sending of an event.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Answer {
    /// The application answered with a success.
    Taken,
    /// The application answered with anything else.
    Refused,
    /// Nothing answered.
    Unreachable,
}

impl Answer {
    /// What an answer with `status`, or none at all, makes of a sending.
    pub fn of(status: Option<u16>) -> Self {
        match status {
            Some(status) if (200..300).contains(&status) => Self::Taken,
            Some(_) => Self::Refused,
            None => Self::Unreachable,
        }
    }
}

impl Delivery {
    /// A sending as it begins, before anything is known of the answer. Its
    /// number is the log's to give, and its time is now.
    pub fn begun(
        body: &[u8],
        headers: &BTreeMap<String, String>,
        webhooks: &Webhooks,
        event: &Event,
        attempt: u32,
        fired_by: &str,
    ) -> Self {
        let (body, body_truncated) = held(body);
        Self {
            seq: 0,
            at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
            event: event.id.clone(),
            attempt,
            provider: webhooks.provider.clone(),
            method: "POST".to_string(),
            url: webhooks.to.clone(),
            headers: headers.clone(),
            body,
            body_truncated,
            status: None,
            answered: String::new(),
            answered_truncated: false,
            duration_ms: 0,
            outcome: Answer::Unreachable,
            fired_by: fired_by.to_string(),
            signature: event.signature,
            replay_of: None,
        }
    }
}

/// Read a delivery log: one sending per line. A line that is not a sending
/// is an error that names it, never skipped: a log with a line missing has
/// sendings missing, and a judge must not pass one.
pub fn read_deliveries(text: &str, path: &str) -> Result<Vec<Delivery>> {
    let mut deliveries = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let delivery: Delivery =
            serde_json::from_str(line).map_err(|error| WebhooksError::Deliveries {
                path: path.to_string(),
                line: index + 1,
                reason: format!("not a delivery ({error})"),
            })?;
        deliveries.push(delivery);
    }
    Ok(deliveries)
}

/// What became of an event.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// A sending of it was answered with a success.
    Taken,
    /// Every sending was answered, none with a success.
    Refused,
    /// Nothing answered the last sending.
    Unreachable,
    /// It was never sent.
    NeverSent,
}

impl Outcome {
    /// The word the judge's text uses.
    pub fn label(self) -> &'static str {
        match self {
            Outcome::Taken => "taken",
            Outcome::Refused => "refused",
            Outcome::Unreachable => "unreachable",
            Outcome::NeverSent => "never sent",
        }
    }
}

/// What became of one event, and why.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct EventVerdict {
    /// The event's id in the file.
    pub id: String,
    /// The event's title in the file.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// What became of it.
    pub outcome: Outcome,
    /// What the file expects of it: to be taken or to be refused.
    pub expected: Expect,
    /// Whether what became of it is that.
    pub as_expected: bool,
    /// How many times it was sent.
    pub attempts: u32,
    /// The sending the application took, if it took one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<u64>,
    /// The last sending of it, by its number in the log: where a form for
    /// other tools places what it says of the event when none was taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sending: Option<u64>,
    /// Where the event names the request the application is to make:
    /// whether it reached the mock in time. `None` where none is named, or
    /// no exchange log was judged with the deliveries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reacted: Option<bool>,
    /// The exchange that is the reaction, if it came in time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reaction: Option<u64>,
    /// What the logs show.
    pub why: String,
}

/// What became of the events of a file of webhooks.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Judgement {
    /// [`JUDGEMENT_KIND`].
    pub kind: String,
    /// The file's id.
    pub webhooks: String,
    /// The file's title.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// The delivery log that was judged.
    pub deliveries: String,
    /// The exchange log it was judged with, if one was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    /// One for each event of the file, in its order.
    pub events: Vec<EventVerdict>,
    /// Sendings that were replays. A replay is sent as it was recorded, and
    /// is not judged.
    pub replays: usize,
}

impl Judgement {
    /// The events a sending of which was taken.
    pub fn taken(&self) -> usize {
        self.events.iter().filter(|event| event.outcome == Outcome::Taken).count()
    }

    /// The events that name a request the application is to make.
    pub fn named(&self) -> usize {
        self.events.iter().filter(|event| event.reacted.is_some()).count()
    }

    /// The events whose request reached the mock in time.
    pub fn reacted(&self) -> usize {
        self.events.iter().filter(|event| event.reacted == Some(true)).count()
    }

    /// The events that ended as the file expects them to.
    pub fn as_expected(&self) -> usize {
        self.events.iter().filter(|event| event.as_expected).count()
    }

    /// The events every sending of which the application refused.
    pub fn refused(&self) -> usize {
        self.events.iter().filter(|event| event.outcome == Outcome::Refused).count()
    }

    /// Whether every event ended as the file expects, and every named
    /// request came in time.
    pub fn kept(&self) -> bool {
        self.events
            .iter()
            .all(|event| event.as_expected && event.reacted != Some(false))
    }
}

/// Judge a delivery log against the file of webhooks it was written for.
/// `exchanges` is the mock's exchange log of the same run, if it was given:
/// without it nothing is said of a reaction. A replay is left out.
pub fn judge(
    webhooks: &Webhooks,
    deliveries_path: &str,
    deliveries: &[Delivery],
    log_path: Option<&str>,
    exchanges: Option<&[Exchange]>,
) -> Judgement {
    Judgement {
        kind: JUDGEMENT_KIND.to_string(),
        webhooks: webhooks.id.clone(),
        title: webhooks.title.clone(),
        deliveries: deliveries_path.to_string(),
        log: log_path.map(str::to_string),
        events: webhooks
            .events
            .iter()
            .map(|event| verdict(event, deliveries, exchanges))
            .collect(),
        replays: deliveries.iter().filter(|delivery| delivery.replay_of.is_some()).count(),
    }
}

fn verdict(event: &Event, deliveries: &[Delivery], exchanges: Option<&[Exchange]>) -> EventVerdict {
    let mut sent: Vec<&Delivery> = deliveries
        .iter()
        .filter(|delivery| delivery.event == event.id && delivery.replay_of.is_none())
        .collect();
    sent.sort_by_key(|delivery| delivery.seq);
    let expected = event.expected();
    let mut verdict = EventVerdict {
        id: event.id.clone(),
        title: event.title.clone(),
        outcome: Outcome::NeverSent,
        expected,
        as_expected: false,
        attempts: sent.len() as u32,
        delivery: None,
        last_sending: sent.last().map(|delivery| delivery.seq),
        reacted: None,
        reaction: None,
        why: String::new(),
    };
    let taken = sent.iter().find(|delivery| delivery.outcome == Answer::Taken);
    let (outcome, why) = match taken {
        Some(taken) => {
            verdict.delivery = Some(taken.seq);
            (
                Outcome::Taken,
                format!("attempt {} answered {}", taken.attempt, taken.status.unwrap_or(0)),
            )
        }
        None if sent.is_empty() => (Outcome::NeverSent, "never sent".to_string()),
        None => {
            let last = sent[sent.len() - 1];
            let answers: Vec<String> = sent
                .iter()
                .map(|delivery| {
                    delivery
                        .status
                        .map_or_else(|| "nothing".to_string(), |status| status.to_string())
                })
                .collect();
            let outcome = if last.outcome == Answer::Unreachable {
                Outcome::Unreachable
            } else {
                Outcome::Refused
            };
            let why = if answers.iter().all(|answer| answer == "nothing") {
                format!("{} attempt(s), none reached the application", sent.len())
            } else {
                format!("{} attempt(s), answered {}", sent.len(), answers.join(", "))
            };
            (outcome, why)
        }
    };
    verdict.outcome = outcome;
    verdict.why = why;
    // What became of the event is held to what the file expects of it.
    verdict.as_expected = matches!(
        (expected, outcome),
        (Expect::Taken, Outcome::Taken) | (Expect::Refused, Outcome::Refused)
    );
    if !verdict.as_expected {
        verdict.why.push_str(&format!(
            "; the file expects it {}",
            match expected {
                Expect::Taken => "taken",
                Expect::Refused => "refused",
            }
        ));
    }
    let Some(reacts) = &event.reacts else {
        return verdict;
    };
    let (Some(_), Some(exchanges), Some(at)) =
        (taken, exchanges, taken.and_then(|taken| moment(&taken.at)))
    else {
        if taken.is_none() {
            verdict.why.push_str("; not taken, so nothing was asked for it");
        } else {
            verdict
                .why
                .push_str("; no exchange log was given, so nothing is said of a reaction");
        }
        // An event that was not taken is not one the application reacted to.
        verdict.reacted = taken.is_none().then_some(false);
        return verdict;
    };
    let within = duration(&reacts.within).unwrap_or_default();
    let first = exchanges
        .iter()
        .filter(|exchange| reacts.matches(exchange))
        .filter_map(|exchange| moment(&exchange.at).map(|at_exchange| (exchange, at_exchange)))
        .find(|(_, at_exchange)| *at_exchange >= at);
    match first {
        Some((exchange, at_exchange))
            if at_exchange - at <= chrono::Duration::from_std(within).unwrap_or_default() =>
        {
            verdict.reacted = Some(true);
            verdict.reaction = Some(exchange.seq);
            verdict.why.push_str(&format!(
                "; exchange {} asked for it {} after",
                exchange.seq,
                after(at_exchange - at)
            ));
        }
        Some((_, at_exchange)) => {
            verdict.reacted = Some(false);
            verdict.why.push_str(&format!(
                "; asked for only {} after, past the {} named",
                after(at_exchange - at),
                reacts.within
            ));
        }
        None => {
            verdict.reacted = Some(false);
            verdict
                .why
                .push_str(&format!("; nothing asked for within the {} named", reacts.within));
        }
    }
    verdict
}

/// A time as the logs write it.
fn moment(text: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(text).ok()
}

/// How long after, in milliseconds unless that runs to seconds.
fn after(took: chrono::Duration) -> String {
    let milliseconds = took.num_milliseconds().max(0);
    if milliseconds < 10_000 {
        format!("{milliseconds} ms")
    } else {
        format!("{:.1} s", milliseconds as f64 / 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A file of webhooks as this version reads it.
    fn document() -> Value {
        serde_json::json!({
            "kind": WEBHOOKS_KIND, "schema_version": 1, "id": "stripe", "title": "A shop's payments",
            "provider": "stripe", "to": "http://127.0.0.1:4000/webhooks/stripe", "secret": "whsec_demo",
            "retry": { "attempts": 3, "first": "1s", "multiplier": 2, "max": "4s" },
            "events": [{
                "id": "payment-intent-succeeded", "title": "A payment succeeded",
                "body": { "id": "evt_1", "type": "payment_intent.succeeded", "data": { "object": { "id": "pi_1" } } },
                "on": { "after": "500ms", "when": { "method": "POST", "path": "/v1/payment_intents", "answered": 200 } },
                "reacts": { "method": "GET", "path": "/v1/events/evt_1", "within": "2s" }
            }, {
                "id": "payout-paid", "body": { "id": "evt_2", "type": "payout.paid" },
                "on": { "after": "0s" }
            }]
        })
    }

    /// A secret made up for each provider, as the table's own tests make one.
    /// RFC 8032's second key of its tests, which it publishes, and the
    /// public key it gives.
    const DISCORD_SEED: &str = "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb";
    const DISCORD_PUBLIC: &str = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";
    /// An ECDSA key over secp256k1 made with OpenSSL 3.0.13, as PKCS#8 in
    /// base64, and its public key as X.509 writes it.
    const SENDGRID_KEY: &str = "MIGEAgEAMBAGByqGSM49AgEGBSuBBAAKBG0wawIBAQQg/214rqPXU8AmPN7oIaJnX7MGul7FQYRkmap8aVWrasuhRANCAATOymg/2ik3uGhvNlXUGrAN2qOw11I5Ix6Eynd/5AlmjQmQmkf1GPmtt6Vtnrsu+U32sEAgZCQONjEf9Fpzgnsi";
    const SENDGRID_PUBLIC: &str = "MFYwEAYHKoZIzj0CAQYFK4EEAAoDQgAEzspoP9opN7hobzZV1BqwDdqjsNdSOSMehMp3f+QJZo0JkJpH9Rj5rbelbZ67LvlN9rBAIGQkDjYxH/Rac4J7Ig==";

    fn secret_of(provider: Provider) -> &'static str {
        match provider {
            Provider::Clerk | Provider::Resend | Provider::Svix => "whsec_YW5vdGhlciBzZWNyZXQ=",
            Provider::Discord => DISCORD_SEED,
            Provider::Sendgrid => SENDGRID_KEY,
            _ => "it's a secret to everybody",
        }
    }

    #[test]
    fn a_file_is_read_and_its_problems_are_named() {
        let webhooks =
            Webhooks::from_json(&document().to_string(), "stripe.webhooks.json").unwrap();
        assert!(webhooks.problem().is_none());
        assert_eq!(webhooks.event("payout-paid").unwrap().body["type"], "payout.paid");
        assert_eq!(webhooks.retry.wait_before(2), Some(Duration::from_secs(1)));
        assert_eq!(webhooks.retry.wait_before(3), Some(Duration::from_secs(2)));
        assert_eq!(webhooks.retry.wait_before(9), Some(Duration::from_secs(4)));

        let problem = |change: fn(&mut Value)| -> String {
            let mut changed = document();
            change(&mut changed);
            Webhooks::from_json(&changed.to_string(), "w")
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default()
        };
        assert!(problem(|document| document["kind"] = "mockforge-range-pack".into())
            .contains("not a file of webhooks"));
        assert!(
            problem(|document| document["schema_version"] = 2.into()).contains("newer MockForge")
        );
        assert!(problem(|document| document["id"] = "Stripe".into()).contains("`id` is `Stripe`"));
        assert!(problem(|document| document["provider"] = "visa".into())
            .contains("no provider of the table"));
        assert!(problem(|document| document["provider"] = "discord".into())
            .contains("the 32 bytes of an Ed25519 key"));
        assert!(problem(|document| document["provider"] = "sendgrid".into())
            .contains("an ECDSA key over secp256k1"));
        assert!(problem(|document| document["to"] = "ftp://x".into())
            .contains("no address over http or https"));
        assert!(problem(|document| document["secret"] = "".into()).contains("`secret` is empty"));
        assert!(problem(|document| document["retry"]["attempts"] = 0.into())
            .contains("`retry.attempts` is 0"));
        assert!(problem(|document| document["retry"]["first"] = "soon".into())
            .contains("`retry.first` is `soon`"));
        assert!(problem(|document| document["retry"]["max"] = "1ms".into())
            .contains("longer than `retry.max`"));
        assert!(problem(|document| document["retry"]["multiplier"] = 0.5.into())
            .contains("`retry.multiplier`"));
        assert!(problem(|document| document["events"] = serde_json::json!([]))
            .contains("`events` is empty"));
        assert!(
            problem(|document| document["events"][1]["id"] = "payment-intent-succeeded".into())
                .contains("two events have the id")
        );
        assert!(problem(|document| document["events"][1]["id"] = "payout paid".into())
            .contains("not lowercase words"));
        assert!(problem(|document| document["events"][1]["on"]["after"] = "later".into())
            .contains("`on.after` is `later`"));
        assert!(problem(|document| document["events"][1]["on"]["at_most"] = 2.into())
            .contains("`on.when` names none"));
        assert!(problem(
            |document| document["events"][0]["on"]["when"]["path"] = "v1/payment_intents".into()
        )
        .contains("does not start with `/`"));
        assert!(
            problem(|document| document["events"][0]["on"]["when"]["method"] = "P0ST".into())
                .contains("not `POST`")
        );
        assert!(problem(|document| document["events"][1]["reacts"] =
            serde_json::json!({ "method": "GET", "path": "/v1/events/evt_2", "within": "2" }))
        .contains("`reacts.within` is `2`"));
        assert!(problem(|document| document["no-such-field"] = 1.into()).contains("unknown field"));
        assert!(problem(|document| {
            document["provider"] = "svix".into();
            document["secret"] = "whsec_not base64!".into();
        })
        .contains("event `payment-intent-succeeded`: the provider cannot sign it"));
        assert!(Webhooks::from_json("not json", "w")
            .unwrap_err()
            .to_string()
            .contains("not JSON"));
    }

    #[test]
    fn a_duration_is_a_number_and_a_unit() {
        assert_eq!(duration("500ms"), Some(Duration::from_millis(500)));
        assert_eq!(duration("30s"), Some(Duration::from_secs(30)));
        assert_eq!(duration(" 15m "), Some(Duration::from_secs(15 * 60)));
        assert_eq!(duration("2h"), Some(Duration::from_secs(2 * 3600)));
        assert_eq!(duration("0s"), Some(Duration::ZERO));
        assert_eq!(duration("0"), None);
        assert_eq!(duration("soon"), None);
        assert_eq!(duration("5 parsecs"), None);
        assert_eq!(duration("-1s"), None);
    }

    #[test]
    fn an_event_is_signed_as_its_provider_signs_it() {
        let at = 1_764_300_000u64;
        for provider in Provider::ALL {
            let mut changed = document();
            changed["provider"] = provider.id().into();
            changed["secret"] = secret_of(provider).into();
            changed["events"][0]["on"] = serde_json::json!({ "after": "0s" });
            let webhooks = Webhooks::from_json(&changed.to_string(), "w").unwrap();
            let event = &webhooks.events[0];
            let sending = signed(&webhooks, event, at).unwrap();
            assert_eq!(sending.form.is_some(), provider == Provider::Twilio, "{}", provider.id());
            let name = provider.header().to_ascii_lowercase();
            let signature = sending
                .headers
                .get(&name)
                .unwrap_or_else(|| panic!("{} has no {name}", provider.id()));
            assert!(
                sending.is_signed_as_the_provider(&webhooks, event, at).unwrap(),
                "{}: {signature}",
                provider.id()
            );
            assert_eq!(
                sending.headers["content-type"],
                if provider == Provider::Twilio {
                    "application/x-www-form-urlencoded"
                } else {
                    "application/json"
                }
            );
            if let Some(id_header) = provider.id_header() {
                assert_eq!(sending.headers[&id_header.to_ascii_lowercase()], event.id);
            }
            // The secret is nowhere in what is sent.
            assert!(!sending.headers.values().any(|value| value.contains(&webhooks.secret)));
        }
    }

    #[test]
    fn a_body_is_sent_as_json_and_a_header_of_the_event_is_sent_with_it() {
        let mut changed = document();
        changed["events"][0]["body"] = serde_json::json!({ "b": 2, "a": 1 });
        changed["events"][0]["headers"] = serde_json::json!({ "X-Trace": "t-1" });
        let webhooks = Webhooks::from_json(&changed.to_string(), "w").unwrap();
        let sending = signed(&webhooks, &webhooks.events[0], 10).unwrap();
        // The object goes as JSON writes it, its names in order.
        assert_eq!(sending.body, br#"{"a":1,"b":2}"#);
        assert_eq!(sending.headers["x-trace"], "t-1");
    }

    #[test]
    fn twilio_sends_a_form_and_the_signature_covers_the_address() {
        let mut changed = document();
        changed["provider"] = "twilio".into();
        changed["events"][0]["body"] =
            serde_json::json!({ "CallStatus": "completed", "To": "+1 555", "n": 3 });
        let webhooks = Webhooks::from_json(&changed.to_string(), "w").unwrap();
        let event = &webhooks.events[0];
        let sending = signed(&webhooks, event, 10).unwrap();
        assert_eq!(sending.body, b"CallStatus=completed&To=%2B1+555&n=3");
        assert_eq!(
            sending.form.as_deref(),
            Some(
                [
                    ("CallStatus".to_string(), "completed".to_string()),
                    ("To".to_string(), "+1 555".to_string()),
                    ("n".to_string(), "3".to_string())
                ]
                .as_slice()
            )
        );
        assert!(sending.is_signed_as_the_provider(&webhooks, event, 10).unwrap());
        // The same event at another address is not the provider's signature.
        let mut elsewhere = document();
        elsewhere["provider"] = "twilio".into();
        elsewhere["events"][0]["body"] = event.body.clone();
        elsewhere["to"] = "http://127.0.0.1:4000/elsewhere".into();
        let elsewhere = Webhooks::from_json(&elsewhere.to_string(), "w").unwrap();
        assert!(!sending.is_signed_as_the_provider(&elsewhere, &elsewhere.events[0], 10).unwrap());
    }

    /// A sending as the log holds it, with what the application answered.
    fn delivery(seq: u64, event: &str, attempt: u32, status: Option<u16>, at: &str) -> Delivery {
        let mut delivery = Delivery {
            seq,
            at: at.to_string(),
            event: event.to_string(),
            attempt,
            provider: "stripe".to_string(),
            method: "POST".to_string(),
            url: "http://127.0.0.1:4000/webhooks/stripe".to_string(),
            headers: BTreeMap::new(),
            body: String::new(),
            body_truncated: false,
            status,
            answered: String::new(),
            answered_truncated: false,
            duration_ms: 4,
            outcome: Answer::of(status),
            fired_by: "start".to_string(),
            signature: Signing::AsProvider,
            replay_of: None,
        };
        if seq == 0 {
            delivery.replay_of = Some(1);
        }
        delivery
    }

    #[test]
    fn the_judge_says_of_each_event_what_became_of_it() {
        let webhooks =
            Webhooks::from_json(&document().to_string(), "stripe.webhooks.json").unwrap();
        let deliveries = vec![
            delivery(1, "payment-intent-succeeded", 1, Some(500), "2026-11-28T12:00:00.000000Z"),
            delivery(2, "payment-intent-succeeded", 2, Some(200), "2026-11-28T12:00:01.000000Z"),
            delivery(3, "payout-paid", 1, None, "2026-11-28T12:00:01.500000Z"),
            delivery(4, "payout-paid", 2, None, "2026-11-28T12:00:03.000000Z"),
            // A replay is written down and left out.
            delivery(0, "payment-intent-succeeded", 1, Some(200), "2026-11-28T12:00:09.000000Z"),
        ];
        let exchanges = vec![
            exchange(1, "POST", "/v1/payment_intents", "2026-11-28T11:59:59.000000Z"),
            // The reaction, 800 ms after the event was taken.
            exchange(2, "GET", "/v1/events/evt_1", "2026-11-28T12:00:01.800000Z"),
        ];
        let judged =
            judge(&webhooks, "deliveries.jsonl", &deliveries, Some("run.jsonl"), Some(&exchanges));
        assert_eq!(judged.replays, 1);
        assert_eq!(judged.taken(), 1);
        assert_eq!((judged.named(), judged.reacted()), (1, 1));
        let first = &judged.events[0];
        assert_eq!(
            (first.outcome, first.attempts, first.delivery, first.reacted, first.reaction),
            (Outcome::Taken, 2, Some(2), Some(true), Some(2))
        );
        assert_eq!(first.why, "attempt 2 answered 200; exchange 2 asked for it 800 ms after");
        let second = &judged.events[1];
        assert_eq!(
            (second.outcome, second.attempts, second.reacted),
            (Outcome::Unreachable, 2, None)
        );
        // It is the provider's own event, and the file expects it taken.
        assert_eq!(
            second.why,
            "2 attempt(s), none reached the application; the file expects it taken"
        );
        assert!(!second.as_expected);

        // Without an exchange log nothing is said of a reaction.
        let judged = judge(&webhooks, "deliveries.jsonl", &deliveries, None, None);
        assert_eq!(judged.events[0].reacted, None);
        assert!(judged.events[0]
            .why
            .ends_with("no exchange log was given, so nothing is said of a reaction"));

        // A reaction that comes late, one that never comes, and a refusal.
        let late = vec![exchange(
            3,
            "GET",
            "/v1/events/evt_1",
            "2026-11-28T12:00:04.000000Z",
        )];
        let judged = judge(&webhooks, "d", &deliveries, Some("r"), Some(&late));
        assert_eq!(judged.events[0].reacted, Some(false));
        assert!(judged.events[0]
            .why
            .ends_with("asked for only 3000 ms after, past the 2s named"));
        let judged = judge(&webhooks, "d", &deliveries, Some("r"), Some(&[]));
        assert!(judged.events[0].why.ends_with("nothing asked for within the 2s named"));
        let refused = vec![delivery(
            1,
            "payout-paid",
            1,
            Some(400),
            "2026-11-28T12:00:00Z",
        )];
        let judged = judge(&webhooks, "d", &refused, None, None);
        assert_eq!(judged.events[1].outcome, Outcome::Refused);
        // Refused, where the file expects the provider's own event taken.
        assert_eq!(judged.events[1].why, "1 attempt(s), answered 400; the file expects it taken");
        assert_eq!(judged.events[0].outcome, Outcome::NeverSent);
        assert!(!judged.kept());
    }

    fn exchange(seq: u64, method: &str, path: &str, at: &str) -> Exchange {
        Exchange {
            seq,
            at: at.to_string(),
            method: method.to_string(),
            path: path.to_string(),
            query: String::new(),
            request_headers: BTreeMap::new(),
            request_body: String::new(),
            request_body_truncated: false,
            status: 200,
            response_headers: BTreeMap::new(),
            response_body: String::new(),
            response_body_truncated: false,
            duration_ms: 1,
        }
    }

    #[test]
    fn an_event_can_be_sent_as_a_forger_would_send_it() {
        let at = 1_764_300_000_u64;
        let mut forged = document();
        forged["events"][0]["on"] = json!({ "after": "0s" });
        let mut signing = |signature: &str, provider: &str| -> (Webhooks, Sending) {
            forged["events"][0]["signature"] = json!(signature);
            forged["provider"] = json!(provider);
            let named = Provider::named(provider).expect("a provider of the table");
            forged["secret"] = json!(secret_of(named));
            let webhooks = Webhooks::from_json(&forged.to_string(), "w").unwrap();
            let sending = signed(&webhooks, &webhooks.events[0], at).unwrap();
            (webhooks, sending)
        };

        // With a key pair, as Discord and SendGrid sign: another key's
        // signature is not the file's, and one for an hour before holds for
        // its own time.
        for (provider, public) in [("discord", DISCORD_PUBLIC), ("sendgrid", SENDGRID_PUBLIC)] {
            let named = Provider::named(provider).expect("a provider of the table");
            let time = named.time_header().expect("the time is signed").to_ascii_lowercase();
            let (webhooks, sending) = signing("another-secret", provider);
            assert_eq!(sending.headers[&time], at.to_string());
            assert!(!sending
                .is_signed_as_the_provider(&webhooks, &webhooks.events[0], at)
                .unwrap());
            let (webhooks, sending) = signing("stale", provider);
            assert_eq!(webhooks.public_key().as_deref(), Some(public));
            assert!(sending
                .is_signed_as_the_provider(&webhooks, &webhooks.events[0], at - STALE_BY)
                .unwrap());
            assert!(!sending
                .is_signed_as_the_provider(&webhooks, &webhooks.events[0], at)
                .unwrap());
        }

        // With no signature at all: none of the provider's headers.
        let (_, sending) = signing("none", "stripe");
        assert!(!sending.headers.contains_key("stripe-signature"));
        assert_eq!(sending.headers["content-type"], "application/json");
        // With a secret that is not the file's, the signature is the provider's shape and not its.
        let (webhooks, sending) = signing("another-secret", "stripe");
        assert!(sending.headers["stripe-signature"].starts_with(&format!("t={at},v1=")));
        assert!(!sending.is_signed_as_the_provider(&webhooks, &webhooks.events[0], at).unwrap());
        // For an hour before, past every tolerance the table names.
        let (webhooks, sending) = signing("stale", "slack");
        assert_eq!(sending.headers["x-slack-request-timestamp"], (at - STALE_BY).to_string());
        // The signature itself holds, for the time it was made for; it is
        // the application's clock that refuses the sending.
        assert!(sending
            .is_signed_as_the_provider(&webhooks, &webhooks.events[0], at - STALE_BY)
            .unwrap());
        assert!(!sending.is_signed_as_the_provider(&webhooks, &webhooks.events[0], at).unwrap());
        // The default is the provider's own.
        assert!(
            Webhooks::from_json(&document().to_string(), "w").unwrap().events[0].signature
                == Signing::AsProvider
        );
        // Stale is for a provider that signs the time.
        forged["events"][0]["signature"] = json!("stale");
        forged["provider"] = json!("github");
        let problem = Webhooks::from_json(&forged.to_string(), "w").unwrap_err().to_string();
        assert!(
            problem.contains("`signature` is `stale`, and `github` signs no time"),
            "{problem}"
        );
        forged["provider"] = json!("svix");
        forged["secret"] = json!("whsec_YW5vdGhlciBzZWNyZXQ=");
        forged["events"][0]["signature"] = json!("another-secret");
        forged["events"][0]["expect"] = json!("refused");
        forged["events"][0]["reacts"] =
            json!({ "method": "GET", "path": "/v1/events/evt_1", "within": "2s" });
        let problem = Webhooks::from_json(&forged.to_string(), "w").unwrap_err().to_string();
        assert!(
            problem.contains("`expect` is `refused`, and `reacts` names a request"),
            "{problem}"
        );
        // A secret that is no key is named, where the provider signs with one.
        forged["provider"] = json!("discord");
        forged["secret"] = json!("whsec_demo");
        let problem = Webhooks::from_json(&forged.to_string(), "w").unwrap_err().to_string();
        assert!(
            problem.contains("`secret` is to be the 32 bytes of an Ed25519 key"),
            "{problem}"
        );
    }

    #[test]
    fn the_judge_holds_what_became_of_an_event_to_what_the_file_expects() {
        let mut changed = document();
        changed["events"] = json!([
            { "id": "payment-succeeded", "body": { "id": "evt_1" }, "on": { "after": "0s" } },
            { "id": "forged-unsigned", "body": { "id": "evt_2" }, "on": { "after": "0s" }, "signature": "none" },
            { "id": "forged-stale", "body": { "id": "evt_3" }, "on": { "after": "0s" }, "signature": "stale",
              "expect": "refused", "reacts": null }
        ]);
        let webhooks = Webhooks::from_json(&changed.to_string(), "w").unwrap();
        // The application takes what it should refuse, and refuses what it should refuse.
        let deliveries = vec![
            delivery(1, "payment-succeeded", 1, Some(200), "2026-11-28T12:00:00Z"),
            delivery(2, "forged-unsigned", 1, Some(200), "2026-11-28T12:00:00Z"),
            delivery(3, "forged-stale", 1, Some(400), "2026-11-28T12:00:00Z"),
        ];
        let judged = judge(&webhooks, "d", &deliveries, None, None);
        assert_eq!((judged.taken(), judged.refused(), judged.as_expected()), (2, 1, 2));
        assert!(judged.events[0].as_expected);
        assert_eq!(
            (
                judged.events[1].outcome,
                judged.events[1].expected,
                judged.events[1].as_expected
            ),
            (Outcome::Taken, Expect::Refused, false)
        );
        assert_eq!(judged.events[1].why, "attempt 1 answered 200; the file expects it refused");
        assert_eq!(
            (judged.events[2].outcome, judged.events[2].as_expected),
            (Outcome::Refused, true)
        );
        assert!(!judged.kept());
        // An event named to be taken that was not keeps the run from being kept, as before.
        let deliveries = vec![delivery(
            1,
            "payment-succeeded",
            1,
            Some(400),
            "2026-11-28T12:00:00Z",
        )];
        let judged = judge(&webhooks, "d", &deliveries, None, None);
        assert_eq!((judged.events[0].as_expected, judged.kept()), (false, false));
        assert!(judged.events[0].why.ends_with("the file expects it taken"));
    }

    #[test]
    fn a_delivery_log_is_read_and_a_line_that_is_not_a_delivery_is_named() {
        let line = serde_json::json!({ "seq": 1, "at": "2026-11-28T12:00:00.000000Z", "event": "payout-paid", "attempt": 1,
            "provider": "stripe", "method": "POST", "url": "http://127.0.0.1:4000/webhooks/stripe", "headers": {},
            "body": "{}", "status": 200, "duration_ms": 3, "outcome": "taken", "fired_by": "start" });
        let read = read_deliveries(&format!("{line}\n\n"), "deliveries.jsonl").unwrap();
        assert_eq!((read.len(), read[0].outcome, read[0].replay_of), (1, Answer::Taken, None));
        let error =
            read_deliveries(&format!("{line}\n{{\"seq\": 2}}\n"), "deliveries.jsonl").unwrap_err();
        // Where in the line the reading stopped is serde's to say.
        assert!(error
            .to_string()
            .starts_with("deliveries.jsonl: line 2: not a delivery (missing field `at`"));
    }

    #[test]
    fn what_has_the_provider_send_again() {
        assert!(AgainOn::NotTaken.sends_again(Some(400)));
        assert!(AgainOn::NotTaken.sends_again(Some(503)));
        assert!(AgainOn::NotTaken.sends_again(None));
        assert!(!AgainOn::NotTaken.sends_again(Some(204)));
        assert!(!AgainOn::ServerError.sends_again(Some(400)));
        assert!(AgainOn::ServerError.sends_again(Some(503)));
        assert!(AgainOn::ServerError.sends_again(None));
    }

    #[test]
    fn a_starter_is_a_file_the_mock_can_send_from() {
        for provider in Provider::ALL {
            let Some(text) = starter(provider.id()) else {
                assert!(
                    !provider.scheme().with_shared_secret(),
                    "{} has no starter",
                    provider.id()
                );
                continue;
            };
            let webhooks =
                Webhooks::from_json(text, &format!("{}.webhooks.json", provider.id())).unwrap();
            assert_eq!(webhooks.provider, provider.id());
            assert_eq!(webhooks.events.len(), 2, "{}", provider.id());
            assert!(webhooks
                .events
                .iter()
                .all(|event| event.on.when.is_none() && event.reacts.is_none()));
            for event in &webhooks.events {
                let sending = signed(&webhooks, event, 1_764_300_000_u64).unwrap();
                assert!(sending
                    .is_signed_as_the_provider(&webhooks, event, 1_764_300_000_u64)
                    .unwrap());
                let written = serde_json::to_string_pretty(&event.body).unwrap();
                assert!(written.len() > 40, "{}: {} holds nearly nothing", provider.id(), event.id);
            }
        }
        assert!(starter("visa").is_none());
    }

    #[test]
    fn a_request_fires_an_event_as_named() {
        let webhooks = Webhooks::from_json(&document().to_string(), "w").unwrap();
        let when = webhooks.events[0].on.when.as_ref().unwrap();
        assert!(when.matches("post", "/v1/payment_intents", 200));
        assert!(!when.matches("GET", "/v1/payment_intents", 200));
        assert!(!when.matches("POST", "/v1/payment_intents", 201));
        assert!(!when.matches("POST", "/v1/payment_intents/", 200));
    }
}
