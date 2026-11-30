//! How the providers sign the webhooks they send, in one table.
//!
//! A provider signs each webhook it sends, so that the application can check
//! that the event is the provider's and that nothing changed it on the way.
//! Each row of the table names the header that carries the signature and
//! says how the signature is computed. Each is taken from the provider's own
//! documentation, read on 2026-11-27 and named with the row, and not from a
//! rule set that says only that a header went unchecked. A test below signs
//! with a secret made up for each row.
//!
//! What it is for. The range's `webhooks` pack plants, for every provider
//! here, an endpoint that takes an event with no signature at all (#1735),
//! and a test holds the pack to this table; and a handler is checked in a
//! test with what is here. A mock that sends a provider's webhooks itself,
//! signed as the provider signs them, is #1703: these are the headers it
//! sends, for every provider of the table. [`headers`] gives what a provider
//! sends with a delivery, [`verified`] says whether a signature is one the
//! provider could have sent, and [`received`] says of a request that
//! arrived whether it is the provider's event.
//!
//! What is computed and what is not. A shared secret is computed here: the
//! HMAC of the body, of the time and the body, or of the URL and its
//! parameters. Two providers sign with a key of their own and have the
//! application check with the public one, and both are computed here
//! ([`headers_with_key_pair`]): Discord's, an Ed25519 signature over the time
//! and the body; and SendGrid's, an ECDSA signature over secp256k1 of them.
//!
//! What a row says of the time. A provider that puts the time of signing in
//! the signature lets an application refuse an old delivery that is sent
//! again. Where the provider says how old is too old, the row says it.
//! [`verified`] judges a signature alone. [`received`] is the decision an
//! application that receives webhooks makes of a request: the signature,
//! and the time against the clock it is given, where the provider says how
//! old is too old.

use std::collections::BTreeMap;
use std::time::Duration;

use base64::Engine as _;
use ed25519_dalek::{
    Signature as Ed25519Signature, Signer as _, SigningKey as Ed25519SigningKey, Verifier as _,
    VerifyingKey as Ed25519VerifyingKey,
};
use hmac::{Hmac, Mac};
use k256::ecdsa::signature::{Signer as _, Verifier as _};
use k256::ecdsa::{
    Signature as EcdsaSignature, SigningKey as EcdsaSigningKey, VerifyingKey as EcdsaVerifyingKey,
};
use k256::pkcs8::{DecodePrivateKey, DecodePublicKey, EncodePublicKey};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;
type HmacSha1 = Hmac<sha1::Sha1>;

const BASE64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// A signature as a header offers it, with the bytes it is over.
type Offered = (Vec<u8>, Vec<u8>);

/// A provider whose webhooks carry a signature the receiving application is
/// to check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Provider {
    /// Sends through Svix, with `svix-signature`.
    Clerk,
    /// `X-Signature-Ed25519`: a key pair.
    Discord,
    /// `X-Hub-Signature-256`.
    Github,
    /// `X-Signature`.
    LemonSqueezy,
    /// `Paddle-Signature`.
    Paddle,
    /// Sends through Svix, with `svix-signature`.
    Resend,
    /// `X-Twilio-Email-Event-Webhook-Signature`: a key pair.
    Sendgrid,
    /// `X-Shopify-Hmac-Sha256`.
    Shopify,
    /// `X-Slack-Signature`.
    Slack,
    /// `Stripe-Signature`.
    Stripe,
    /// `svix-signature`.
    Svix,
    /// `X-Twilio-Signature`.
    Twilio,
}

impl Provider {
    /// Every provider of the table, by name.
    pub const ALL: [Provider; 12] = [
        Provider::Clerk,
        Provider::Discord,
        Provider::Github,
        Provider::LemonSqueezy,
        Provider::Paddle,
        Provider::Resend,
        Provider::Sendgrid,
        Provider::Shopify,
        Provider::Slack,
        Provider::Stripe,
        Provider::Svix,
        Provider::Twilio,
    ];

    /// The provider a name of the table names, as [`Self::id`] writes it:
    /// `github`, `lemon-squeezy`. `None` for any other name.
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|provider| provider.id() == name)
    }

    /// The provider's name in the table and in the `webhooks` pack.
    pub fn id(self) -> &'static str {
        match self {
            Provider::Clerk => "clerk",
            Provider::Discord => "discord",
            Provider::Github => "github",
            Provider::LemonSqueezy => "lemon-squeezy",
            Provider::Paddle => "paddle",
            Provider::Resend => "resend",
            Provider::Sendgrid => "sendgrid",
            Provider::Shopify => "shopify",
            Provider::Slack => "slack",
            Provider::Stripe => "stripe",
            Provider::Svix => "svix",
            Provider::Twilio => "twilio",
        }
    }

    /// The provider as it writes its own name.
    pub fn name(self) -> &'static str {
        match self {
            Provider::Clerk => "Clerk",
            Provider::Discord => "Discord",
            Provider::Github => "GitHub",
            Provider::LemonSqueezy => "Lemon Squeezy",
            Provider::Paddle => "Paddle",
            Provider::Resend => "Resend",
            Provider::Sendgrid => "SendGrid",
            Provider::Shopify => "Shopify",
            Provider::Slack => "Slack",
            Provider::Stripe => "Stripe",
            Provider::Svix => "Svix",
            Provider::Twilio => "Twilio",
        }
    }

    /// The header that carries the signature.
    pub fn header(self) -> &'static str {
        match self {
            Provider::Clerk | Provider::Resend | Provider::Svix => "svix-signature",
            Provider::Discord => "X-Signature-Ed25519",
            Provider::Github => "X-Hub-Signature-256",
            Provider::LemonSqueezy => "X-Signature",
            Provider::Paddle => "Paddle-Signature",
            Provider::Sendgrid => "X-Twilio-Email-Event-Webhook-Signature",
            Provider::Shopify => "X-Shopify-Hmac-Sha256",
            Provider::Slack => "X-Slack-Signature",
            Provider::Stripe => "Stripe-Signature",
            Provider::Twilio => "X-Twilio-Signature",
        }
    }

    /// The header that carries the time of signing, where the provider
    /// sends it in a header of its own. Stripe and Paddle put the time in
    /// the signature header itself.
    pub fn time_header(self) -> Option<&'static str> {
        match self {
            Provider::Clerk | Provider::Resend | Provider::Svix => Some("svix-timestamp"),
            Provider::Discord => Some("X-Signature-Timestamp"),
            Provider::Sendgrid => Some("X-Twilio-Email-Event-Webhook-Timestamp"),
            Provider::Slack => Some("X-Slack-Request-Timestamp"),
            Provider::Github
            | Provider::LemonSqueezy
            | Provider::Paddle
            | Provider::Shopify
            | Provider::Stripe
            | Provider::Twilio => None,
        }
    }

    /// The header that carries the event's id, where the signature covers it.
    pub fn id_header(self) -> Option<&'static str> {
        match self {
            Provider::Clerk | Provider::Resend | Provider::Svix => Some("svix-id"),
            Provider::Discord
            | Provider::Github
            | Provider::LemonSqueezy
            | Provider::Paddle
            | Provider::Sendgrid
            | Provider::Shopify
            | Provider::Slack
            | Provider::Stripe
            | Provider::Twilio => None,
        }
    }

    /// How the signature is computed.
    pub fn scheme(self) -> Scheme {
        match self {
            Provider::Clerk | Provider::Resend | Provider::Svix => Scheme::IdTimeAndBody,
            Provider::Discord => Scheme::Ed25519TimeAndBody,
            Provider::Github | Provider::LemonSqueezy => Scheme::BodyInHex,
            Provider::Paddle => Scheme::TimeColonBody,
            Provider::Sendgrid => Scheme::EcdsaTimeAndBody,
            Provider::Shopify => Scheme::BodyInBase64,
            Provider::Slack => Scheme::VersionTimeAndBody,
            Provider::Stripe => Scheme::TimeDotBody,
            Provider::Twilio => Scheme::UrlAndParameters,
        }
    }

    /// How far from the time of signing a delivery may be, where the
    /// provider says. `None` where it says nothing.
    pub fn tolerance(self) -> Option<Duration> {
        match self {
            // "verify that the timestamp does not differ from local time by more than five minutes"
            Provider::Slack => Some(Duration::from_secs(5 * 60)),
            // "Our libraries have a default tolerance of 5 minutes"
            Provider::Stripe => Some(Duration::from_secs(5 * 60)),
            // "The SDK helper methods enforce a five-second timestamp tolerance by default"
            Provider::Paddle => Some(Duration::from_secs(5)),
            Provider::Clerk
            | Provider::Discord
            | Provider::Github
            | Provider::LemonSqueezy
            | Provider::Resend
            | Provider::Sendgrid
            | Provider::Shopify
            | Provider::Svix
            | Provider::Twilio => None,
        }
    }

    /// The provider's page that says all this.
    pub fn documentation(self) -> &'static str {
        match self {
            Provider::Clerk => "https://clerk.com/docs/guides/development/webhooks/overview",
            Provider::Discord => "https://docs.discord.com/developers/events/webhook-events",
            Provider::Github => {
                "https://docs.github.com/en/webhooks/using-webhooks/validating-webhook-deliveries"
            }
            Provider::LemonSqueezy => "https://docs.lemonsqueezy.com/help/webhooks/signing-requests",
            Provider::Paddle => "https://developer.paddle.com/webhooks/about/signature-verification",
            Provider::Resend => "https://resend.com/docs/dashboard/webhooks/verify-webhooks-requests",
            Provider::Sendgrid => {
                "https://www.twilio.com/docs/sendgrid/for-developers/tracking-events/getting-started-event-webhook-security-features"
            }
            Provider::Shopify => "https://shopify.dev/docs/apps/build/webhooks/subscribe/https",
            Provider::Slack => "https://docs.slack.dev/authentication/verifying-requests-from-slack/",
            Provider::Stripe => "https://docs.stripe.com/webhooks",
            Provider::Svix => "https://docs.svix.com/receiving/verifying-payloads/how-manual",
            Provider::Twilio => "https://www.twilio.com/docs/usage/webhooks/webhooks-security",
        }
    }
}

/// How a signature is computed: what is signed and how it is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    /// The HMAC-SHA256 of the body, in hexadecimal. GitHub writes `sha256=`
    /// before it; Lemon Squeezy writes it alone.
    BodyInHex,
    /// The HMAC-SHA256 of the body, in base64: Shopify.
    BodyInBase64,
    /// The HMAC-SHA256 of `v0`, the time of signing and the body, each after
    /// a colon, in hexadecimal after `v0=`: Slack.
    VersionTimeAndBody,
    /// The HMAC-SHA256 of the time of signing, a full stop and the body, in
    /// hexadecimal after `v1=` in `t=<time>,v1=<signature>`: Stripe. A
    /// second `v1` is there while a secret is being replaced.
    TimeDotBody,
    /// The HMAC-SHA256 of the event's id, its time of signing and its body,
    /// each after a full stop, in base64 after `v1,`: Svix, and Clerk and
    /// Resend by way of it.
    IdTimeAndBody,
    /// The HMAC-SHA256 of the time of signing, a colon and the body, in
    /// hexadecimal in `ts=<time>;h1=<signature>`: Paddle.
    TimeColonBody,
    /// The HMAC-SHA1 of the URL and of the parameters of a form, sorted by
    /// name and each written as its name then its value, in base64: Twilio.
    UrlAndParameters,
    /// Ed25519 of the time of signing and the body, in hexadecimal: Discord.
    Ed25519TimeAndBody,
    /// ECDSA with SHA-256 over secp256k1 of the time of signing and the body,
    /// in base64 as ASN.1 DER: SendGrid, as its own helper for Node reads it.
    EcdsaTimeAndBody,
}

impl Scheme {
    /// Whether the signature is computed here, from a secret the provider
    /// and the application share.
    pub fn with_shared_secret(self) -> bool {
        !matches!(self, Scheme::Ed25519TimeAndBody | Scheme::EcdsaTimeAndBody)
    }

    /// Whether the time of signing is among the bytes signed.
    pub fn signs_time(self) -> bool {
        !matches!(self, Scheme::BodyInHex | Scheme::BodyInBase64 | Scheme::UrlAndParameters)
    }
}

/// What a provider signs when it sends an event.
#[derive(Clone, Copy, Debug)]
pub struct Delivery<'a> {
    /// The body as it is sent: nothing has parsed it and written it again.
    pub body: &'a [u8],
    /// The time of signing, in seconds since the epoch.
    pub at: u64,
    /// The event's id, where the provider sends one and the signature covers it.
    pub id: Option<&'a str>,
    /// The URL the event is sent to, as Twilio is given it.
    pub url: Option<&'a str>,
    /// The parameters of the form Twilio sends, by name and value.
    pub parameters: &'a [(&'a str, &'a str)],
}

impl<'a> Delivery<'a> {
    /// A delivery of `body`, signed now, with nothing else.
    pub fn now(body: &'a [u8]) -> Self {
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        Self {
            body,
            at: since,
            id: None,
            url: None,
            parameters: &[],
        }
    }

    /// The same delivery, signed at `at`.
    pub fn at(mut self, at: u64) -> Self {
        self.at = at;
        self
    }

    /// The same delivery, carrying `id`.
    pub fn with_id(mut self, id: &'a str) -> Self {
        self.id = Some(id);
        self
    }

    /// The same delivery, sent to `url` with the parameters of a form.
    pub fn with_form(mut self, url: &'a str, parameters: &'a [(&'a str, &'a str)]) -> Self {
        self.url = Some(url);
        self.parameters = parameters;
        self
    }
}

/// Why a signature is not one this table computes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsigned {
    /// The provider signs with a key of its own, and the application checks
    /// with the public one, where this call signs with a shared secret.
    /// [`headers_with_key_pair`] signs Discord's and SendGrid's.
    KeyPair,
    /// The provider shares a secret with the application, and a public key
    /// is given where the secret is looked for.
    SharedSecret,
    /// The provider signs with a key of its own, and the secret is not a key
    /// of the kind it signs with.
    SecretNotAKey,
    /// The signature covers the event's id, and the delivery has none.
    NoId,
    /// The signature covers the URL, and the delivery has none.
    NoUrl,
    /// The provider gives its secret as base64 after a prefix, and the part
    /// of this one after the prefix is not base64.
    SecretNotBase64,
}

impl std::fmt::Display for Unsigned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unsigned::KeyPair => {
                write!(f, "signed with a key of its own, and not with a shared secret")
            }
            Unsigned::SharedSecret => {
                write!(f, "signed with a shared secret, and a public key is given for it")
            }
            Unsigned::SecretNotAKey => {
                write!(f, "the secret is not a key of the kind the provider signs with")
            }
            Unsigned::NoId => {
                write!(f, "the signature covers the event's id, and the delivery has none")
            }
            Unsigned::NoUrl => write!(f, "the signature covers the URL, and the delivery has none"),
            Unsigned::SecretNotBase64 => write!(f, "the secret is not base64 after its prefix"),
        }
    }
}

/// The bytes the provider signs for `delivery`.
///
/// For a JSON body Twilio signs the URL with a `bodySHA256` parameter added
/// to it, holding the SHA-256 of the body as hexadecimal; the URL is given
/// with it already.
pub fn signed_bytes(provider: Provider, delivery: &Delivery<'_>) -> Result<Vec<u8>, Unsigned> {
    let body = delivery.body;
    let at = delivery.at;
    let time_then_body = |start: String| {
        let mut signed = start.into_bytes();
        signed.extend_from_slice(body);
        signed
    };
    Ok(match provider.scheme() {
        Scheme::BodyInHex | Scheme::BodyInBase64 => body.to_vec(),
        Scheme::VersionTimeAndBody => time_then_body(format!("v0:{at}:")),
        Scheme::TimeDotBody => time_then_body(format!("{at}.")),
        Scheme::IdTimeAndBody => {
            time_then_body(format!("{}.{at}.", delivery.id.ok_or(Unsigned::NoId)?))
        }
        Scheme::TimeColonBody => time_then_body(format!("{at}:")),
        Scheme::Ed25519TimeAndBody | Scheme::EcdsaTimeAndBody => time_then_body(at.to_string()),
        Scheme::UrlAndParameters => {
            let mut signed = delivery.url.ok_or(Unsigned::NoUrl)?.as_bytes().to_vec();
            let mut parameters: Vec<&(&str, &str)> = delivery.parameters.iter().collect();
            parameters.sort();
            for (name, value) in parameters {
                signed.extend_from_slice(name.as_bytes());
                signed.extend_from_slice(value.as_bytes());
            }
            signed
        }
    })
}

/// The key a shared secret gives. Svix, and Clerk and Resend by way of it,
/// give a secret whose part after its prefix is base64. Stripe's secret
/// begins with `whsec_` too; its page says nothing more of it, and the rest
/// is taken as it is written.
fn key(provider: Provider, secret: &str) -> Result<Vec<u8>, Unsigned> {
    match provider {
        Provider::Clerk | Provider::Resend | Provider::Svix => BASE64
            .decode(secret.split_once('_').map_or(secret, |(_, rest)| rest))
            .map_err(|_| Unsigned::SecretNotBase64),
        Provider::Stripe => Ok(secret.strip_prefix("whsec_").unwrap_or(secret).as_bytes().to_vec()),
        Provider::Discord
        | Provider::Github
        | Provider::LemonSqueezy
        | Provider::Paddle
        | Provider::Sendgrid
        | Provider::Shopify
        | Provider::Slack
        | Provider::Twilio => Ok(secret.as_bytes().to_vec()),
    }
}

/// An HMAC state, keyed with the shared secret, for the hash the scheme
/// uses: SHA-1 for Twilio, SHA-256 for the rest.
enum State {
    /// HMAC-SHA256, every provider but Twilio.
    Sha256(HmacSha256),
    /// HMAC-SHA1, Twilio.
    Sha1(HmacSha1),
}

impl State {
    fn new(scheme: Scheme, key: &[u8]) -> Self {
        if scheme == Scheme::UrlAndParameters {
            Self::Sha1(HmacSha1::new_from_slice(key).expect("HMAC takes a key of any length"))
        } else {
            Self::Sha256(HmacSha256::new_from_slice(key).expect("HMAC takes a key of any length"))
        }
    }

    /// The signature over `signed`, as bytes.
    fn seal(self, signed: &[u8]) -> Vec<u8> {
        match self {
            Self::Sha256(mut mac) => {
                mac.update(signed);
                mac.finalize().into_bytes().to_vec()
            }
            Self::Sha1(mut mac) => {
                mac.update(signed);
                mac.finalize().into_bytes().to_vec()
            }
        }
    }

    /// Whether `offered` is the signature over `signed`. The comparison
    /// takes the same time whatever differs.
    fn holds(self, signed: &[u8], offered: &[u8]) -> bool {
        match self {
            Self::Sha256(mut mac) => {
                mac.update(signed);
                mac.verify_slice(offered).is_ok()
            }
            Self::Sha1(mut mac) => {
                mac.update(signed);
                mac.verify_slice(offered).is_ok()
            }
        }
    }
}

/// The headers the provider sends with the signature of `delivery`, signed
/// with `secret`, by the names the provider writes them.
///
/// For Discord and SendGrid the result is [`Unsigned::KeyPair`]: they sign
/// with a key of their own. [`headers_with_key_pair`] signs both.
///
/// # Errors
///
/// [`Unsigned::KeyPair`] for the two providers that sign with a key pair,
/// [`Unsigned::NoId`] where the signature covers an id the delivery has
/// none, [`Unsigned::NoUrl`] for Twilio without a URL, and
/// [`Unsigned::SecretNotBase64`] where the secret is to be base64 after its
/// prefix and is not.
pub fn headers(
    provider: Provider,
    secret: &str,
    delivery: &Delivery<'_>,
) -> Result<BTreeMap<&'static str, String>, Unsigned> {
    if !provider.scheme().with_shared_secret() {
        return Err(Unsigned::KeyPair);
    }
    let signed = signed_bytes(provider, delivery)?;
    let seal = State::new(provider.scheme(), &key(provider, secret)?).seal(&signed);
    let written = match provider.scheme() {
        Scheme::BodyInHex if provider == Provider::Github => {
            format!("sha256={}", hex::encode(seal))
        }
        Scheme::BodyInHex => hex::encode(seal),
        Scheme::BodyInBase64 | Scheme::UrlAndParameters => BASE64.encode(seal),
        Scheme::VersionTimeAndBody => format!("v0={}", hex::encode(seal)),
        Scheme::TimeDotBody => format!("t={},v1={}", delivery.at, hex::encode(seal)),
        Scheme::IdTimeAndBody => format!("v1,{}", BASE64.encode(seal)),
        Scheme::TimeColonBody => format!("ts={};h1={}", delivery.at, hex::encode(seal)),
        Scheme::Ed25519TimeAndBody | Scheme::EcdsaTimeAndBody => String::new(),
    };
    let mut headers = BTreeMap::new();
    headers.insert(provider.header(), written);
    if let Some(time) = provider.time_header() {
        headers.insert(time, delivery.at.to_string());
    }
    if let Some(id) = provider.id_header() {
        headers.insert(id, delivery.id.ok_or(Unsigned::NoId)?.to_string());
    }
    Ok(headers)
}

/// The key pair a provider signs with where it shares no secret, as the file
/// of webhooks holds it.
#[derive(Clone, PartialEq, Eq)]
pub enum KeyPair {
    /// The seed of an Ed25519 key, as Discord's is given in hexadecimal.
    Ed25519([u8; 32]),
    /// An ECDSA key over secp256k1, as PKCS#8 in DER, as SendGrid's is given
    /// in base64.
    Secp256k1(Vec<u8>),
}

/// The public half of a [`KeyPair`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublicKey {
    /// An Ed25519 public key.
    Ed25519([u8; 32]),
    /// An ECDSA public key over secp256k1, as X.509 writes it, in DER.
    Secp256k1(Vec<u8>),
}

/// The kind of the key, and never the key: a private key is not to be
/// written by a log.
impl std::fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            KeyPair::Ed25519(_) => "an Ed25519 key",
            KeyPair::Secp256k1(_) => "an ECDSA key over secp256k1",
        })
    }
}

/// The key pair the `secret` of a file names, for a provider that signs with
/// one.
///
/// # Errors
///
/// [`Unsigned::SecretNotAKey`] where the provider signs with a shared
/// secret, or the secret is not a key of the kind the provider signs with.
pub fn key_pair(provider: Provider, secret: &str) -> Result<KeyPair, Unsigned> {
    match provider {
        Provider::Discord => hex::decode(secret)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .map(KeyPair::Ed25519)
            .ok_or(Unsigned::SecretNotAKey),
        Provider::Sendgrid => BASE64
            .decode(secret.trim())
            .map(KeyPair::Secp256k1)
            .map_err(|_| Unsigned::SecretNotAKey),
        _ => Err(Unsigned::SecretNotAKey),
    }
}

/// The public half of `key`, which the application checks with.
///
/// # Errors
///
/// [`Unsigned::SecretNotAKey`] where the key is not one of its kind.
pub fn public_key(key: &KeyPair) -> Result<PublicKey, Unsigned> {
    match key {
        KeyPair::Ed25519(seed) => Ok(PublicKey::Ed25519(
            Ed25519SigningKey::from_bytes(seed).verifying_key().to_bytes(),
        )),
        KeyPair::Secp256k1(pkcs8) => EcdsaSigningKey::from_pkcs8_der(pkcs8)
            .map_err(|_| Unsigned::SecretNotAKey)
            .and_then(|signing| {
                signing.verifying_key().to_public_key_der().map_err(|_| Unsigned::SecretNotAKey)
            })
            .map(|public| PublicKey::Secp256k1(public.as_bytes().to_vec())),
    }
}

/// [`public_key`] as the application is given it: in hexadecimal, as Discord
/// has it; in base64, as SendGrid's own helpers take it.
///
/// # Errors
///
/// What [`public_key`] returns.
pub fn public_key_written(key: &KeyPair) -> Result<String, Unsigned> {
    Ok(match public_key(key)? {
        PublicKey::Ed25519(public) => hex::encode(public),
        PublicKey::Secp256k1(public) => BASE64.encode(public),
    })
}

/// Whether `key` is of the kind `provider` signs with.
fn its_key(provider: Provider, key: &KeyPair) -> Result<(), Unsigned> {
    match (provider, key) {
        (Provider::Discord, KeyPair::Ed25519(_)) | (Provider::Sendgrid, KeyPair::Secp256k1(_)) => {
            Ok(())
        }
        _ => Err(Unsigned::SecretNotAKey),
    }
}

/// The headers the provider sends with the signature of `delivery`, signed
/// with the key pair `key`, by the names the provider writes them: Discord's
/// Ed25519 signature over the time and the body, in hexadecimal; SendGrid's
/// ECDSA signature over secp256k1 of them, in base64 as ASN.1 DER.
///
/// # Errors
///
/// [`Unsigned::SecretNotAKey`] where the key is not of the kind the provider
/// signs with, [`Unsigned::NoId`] where the signature covers an id the
/// delivery has none.
pub fn headers_with_key_pair(
    provider: Provider,
    key: &KeyPair,
    delivery: &Delivery<'_>,
) -> Result<BTreeMap<&'static str, String>, Unsigned> {
    its_key(provider, key)?;
    let signed = signed_bytes(provider, delivery)?;
    let signature = match key {
        KeyPair::Ed25519(seed) => {
            hex::encode(Ed25519SigningKey::from_bytes(seed).sign(&signed).to_bytes())
        }
        KeyPair::Secp256k1(pkcs8) => {
            let signing =
                EcdsaSigningKey::from_pkcs8_der(pkcs8).map_err(|_| Unsigned::SecretNotAKey)?;
            let signature: EcdsaSignature = signing.sign(&signed);
            BASE64.encode(signature.to_der().as_bytes())
        }
    };
    let mut headers = BTreeMap::new();
    headers.insert(provider.header(), signature);
    if let Some(time) = provider.time_header() {
        headers.insert(time, delivery.at.to_string());
    }
    if let Some(id) = provider.id_header() {
        headers.insert(id, delivery.id.ok_or(Unsigned::NoId)?.to_string());
    }
    Ok(headers)
}

/// Whether `signature`, the value of the provider's signature header, is
/// one the provider could have sent for `delivery` with the key pair `key`.
/// A signature that is not one of the provider's is not one it could have
/// sent.
///
/// # Errors
///
/// What [`headers_with_key_pair`] returns.
pub fn verified_with_key_pair(
    provider: Provider,
    key: &KeyPair,
    delivery: &Delivery<'_>,
    signature: &str,
) -> Result<bool, Unsigned> {
    its_key(provider, key)?;
    let signed = signed_bytes(provider, delivery)?;
    Ok(holds_with(&public_key(key)?, &signed, signature))
}

/// Whether `signature`, the value of the provider's signature header, is
/// one the provider could have sent for `delivery`, checked as the
/// application checks it: with the public half of the key the provider signs
/// with. For a key pair this end holds, [`verified_with_key_pair`] is the
/// same check.
///
/// # Errors
///
/// What [`signed_bytes`] returns, where the signature covers what the
/// delivery has none.
pub fn verified_with_public_key(
    provider: Provider,
    public: &PublicKey,
    delivery: &Delivery<'_>,
    signature: &str,
) -> Result<bool, Unsigned> {
    let signed = signed_bytes(provider, delivery)?;
    Ok(holds_with(public, &signed, signature))
}

/// Whether `signature` was made over `signed` with the private half of
/// `public`. A signature that is not one of the provider's is not one it
/// could have sent.
fn holds_with(public: &PublicKey, signed: &[u8], signature: &str) -> bool {
    match public {
        PublicKey::Ed25519(public) => {
            let (Ok(verifier), Ok(offered)) =
                (Ed25519VerifyingKey::from_bytes(public), hex::decode(signature.trim()))
            else {
                return false;
            };
            let Ok(offered) = Ed25519Signature::from_slice(&offered) else {
                return false;
            };
            verifier.verify(signed, &offered).is_ok()
        }
        PublicKey::Secp256k1(public) => {
            let (Ok(verifier), Ok(offered)) =
                (EcdsaVerifyingKey::from_public_key_der(public), BASE64.decode(signature.trim()))
            else {
                return false;
            };
            let Ok(offered) = EcdsaSignature::from_der(&offered) else {
                return false;
            };
            // A signature with a high S is the provider's too, as OpenSSL
            // and SendGrid's own helpers read it: taken to its low form first.
            let offered = offered.normalize_s();
            verifier.verify(signed, &offered).is_ok()
        }
    }
}

/// The signatures in the value of the provider's signature header, as bytes,
/// each with the bytes they are over. What the header holds of the time of
/// signing is used, where it holds it; elsewhere the delivery's is.
fn offered(
    provider: Provider,
    delivery: &Delivery<'_>,
    signature: &str,
) -> Result<Vec<Offered>, Unsigned> {
    let scheme = provider.scheme();
    let mut found = Vec::new();
    let mut take = |seal: &str, signed: Vec<u8>| {
        let decoded = if matches!(
            scheme,
            Scheme::BodyInBase64 | Scheme::IdTimeAndBody | Scheme::UrlAndParameters
        ) {
            BASE64.decode(seal.trim()).ok()
        } else {
            hex::decode(seal.trim()).ok()
        };
        if let Some(seal) = decoded {
            found.push((signed, seal));
        }
    };
    // The bytes signed with a time of the header's own, before the body.
    let time_then_body = |time: &str| {
        let mut signed = match scheme {
            Scheme::TimeDotBody => format!("{time}.").into_bytes(),
            Scheme::TimeColonBody => format!("{time}:").into_bytes(),
            _ => Vec::new(),
        };
        signed.extend_from_slice(delivery.body);
        signed
    };
    match scheme {
        Scheme::BodyInHex if provider == Provider::Github => {
            if let Some(seal) = signature.strip_prefix("sha256=") {
                take(seal, signed_bytes(provider, delivery)?);
            }
        }
        Scheme::BodyInHex | Scheme::BodyInBase64 | Scheme::UrlAndParameters => {
            take(signature, signed_bytes(provider, delivery)?);
        }
        Scheme::VersionTimeAndBody => {
            if let Some(seal) = signature.strip_prefix("v0=") {
                take(seal, signed_bytes(provider, delivery)?);
            }
        }
        // Entries the provider has not told of are passed over, as Stripe
        // says an application must.
        Scheme::TimeDotBody => {
            let time = signature
                .split(',')
                .filter_map(|entry| entry.strip_prefix("t="))
                .next()
                .unwrap_or_default();
            for seal in signature.split(',').filter_map(|entry| entry.strip_prefix("v1=")) {
                take(seal, time_then_body(time));
            }
        }
        Scheme::IdTimeAndBody => {
            for seal in signature.split(' ').filter_map(|part| part.strip_prefix("v1,")) {
                take(seal, signed_bytes(provider, delivery)?);
            }
        }
        Scheme::TimeColonBody => {
            let time = signature
                .split(';')
                .filter_map(|entry| entry.strip_prefix("ts="))
                .next()
                .unwrap_or_default();
            for seal in signature.split(';').filter_map(|entry| entry.strip_prefix("h1=")) {
                take(seal, time_then_body(time));
            }
        }
        // The signature of a key pair is not compared here.
        Scheme::Ed25519TimeAndBody | Scheme::EcdsaTimeAndBody => {}
    }
    Ok(found)
}

/// Whether `signature`, the value of the provider's signature header, is
/// one the provider could have sent for `delivery` with `secret`.
///
/// Where the signature header holds the time of signing, that time is the
/// one signed, as the provider signs it; elsewhere it is the delivery's.
/// The time itself is not judged: [`Provider::tolerance`] says what the
/// provider allows, against the application's clock.
///
/// # Errors
///
/// What [`headers`] returns, for the same reasons.
pub fn verified(
    provider: Provider,
    secret: &str,
    delivery: &Delivery<'_>,
    signature: &str,
) -> Result<bool, Unsigned> {
    if !provider.scheme().with_shared_secret() {
        return Err(Unsigned::KeyPair);
    }
    let key = key(provider, secret)?;
    let scheme = provider.scheme();
    Ok(offered(provider, delivery, signature)?
        .into_iter()
        .any(|(signed, seal)| State::new(scheme, &key).holds(&signed, &seal)))
}

/// A form as Twilio sends one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Form<'a> {
    /// The URL the event was sent to: the scheme, the host and the path, with
    /// no query.
    pub url: &'a str,
    /// The parameters of the form, by name and value.
    pub parameters: &'a [(&'a str, &'a str)],
}

/// A request as it arrived where the provider sends its events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Received<'a> {
    /// The headers, by name and value, in any case. Of a name that comes more
    /// than once, the first is the one.
    pub headers: &'a [(String, String)],
    /// The body as it came: nothing has parsed it and written it again.
    pub body: &'a [u8],
    /// What Twilio signs beside the body. `None` is right for any other
    /// provider.
    pub form: Option<Form<'a>>,
}

impl Received<'_> {
    /// The first value of the header `name`, in any case it is written.
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(held, _)| held.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// What an application checks a received event with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key<'a> {
    /// The secret the provider and the application share.
    Shared(&'a str),
    /// The public key of a provider that signs with a key of its own, as the
    /// application holds it: Discord's in hexadecimal and SendGrid's in
    /// base64, as [`public_key_written`] writes them. SendGrid's is taken
    /// between the lines of its armour too, as a PEM gives it.
    Public(&'a str),
}

/// Whether a received event is the provider's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Signed by the provider, and of late where the provider says how late
    /// is too late.
    TheProviders,
    /// Not to be trusted, and why.
    NotTheProviders(Refusal),
}

/// Why a received event is not the provider's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A header the signature covers is not there: the signature's own, or
    /// the time's or the id's where the provider sends them apart.
    Unsigned,
    /// A signature the provider could not have sent with what the application
    /// holds: made with another secret or another key, over another body,
    /// with a time that is not one, or nothing that can be read.
    Forged,
    /// Signed for a time further from now than [`Provider::tolerance`]
    /// allows: an old one, sent again.
    Stale,
}

/// The time the signature is over, where the provider signs one: from the
/// header of its own where it has one, and else from the signature header,
/// where Stripe and Paddle put it. `None` where the provider signs no time,
/// or where the time is not there or is not a number.
fn signed_time(provider: Provider, event: &Received<'_>, signature: Option<&str>) -> Option<u64> {
    let read = |text: &str| text.trim().parse::<u64>().ok();
    if let Some(time) = provider.time_header().and_then(|name| event.header(name)) {
        return read(time);
    }
    let entry =
        |before: &str| signature?.split([',', ';']).find_map(|entry| entry.strip_prefix(before));
    match provider.scheme() {
        Scheme::TimeDotBody => entry("t=").and_then(read),
        Scheme::TimeColonBody => entry("ts=").and_then(read),
        _ => None,
    }
}

/// The public key the application holds, as a key of the kind `provider`
/// signs with.
fn public_key_read(provider: Provider, written: &str) -> Result<PublicKey, Unsigned> {
    match provider {
        Provider::Discord => hex::decode(written.trim())
            .map_err(|_| Unsigned::SecretNotAKey)
            .and_then(|bytes| {
                bytes.try_into().map(PublicKey::Ed25519).map_err(|_| Unsigned::SecretNotAKey)
            }),
        Provider::Sendgrid => {
            // As X.509 writes it, in base64. Between the lines of its armour,
            // where it is given as a PEM: nothing else is on those lines.
            let bare: String = written
                .lines()
                .map(str::trim)
                .filter(|line| !line.starts_with("-----"))
                .collect();
            BASE64
                .decode(bare)
                .map(PublicKey::Secp256k1)
                .map_err(|_| Unsigned::SecretNotAKey)
        }
        _ => Err(Unsigned::SharedSecret),
    }
}

/// Whether an event that arrived is the provider's: the decision an
/// application that receives the provider's webhooks makes of a request.
///
/// `event` is the request as it arrived and `key` what the application holds.
/// The signature is read as [`verified`] reads it. Where the provider signs
/// the time and says how old is too old, an event signed for a time further
/// from `now` than that is refused as [`Refusal::Stale`]; `now` is the
/// application's clock, in seconds since the epoch.
///
/// A request without a header the signature covers is refused
/// ([`Refusal::Unsigned`]) and is not an error: it is not the provider's
/// event. One with every header there, and a signature that is not the
/// provider's, is refused as [`Refusal::Forged`]. An error says the
/// application could check nothing.
///
/// # Errors
///
/// [`Unsigned::SecretNotBase64`] and [`Unsigned::SecretNotAKey`] where the
/// application's key is not one of the provider's kind;
/// [`Unsigned::SharedSecret`] where a public key is given for a provider that
/// shares a secret, and [`Unsigned::KeyPair`] the other way about;
/// [`Unsigned::NoUrl`] for Twilio with no URL.
pub fn received(
    provider: Provider,
    key: Key<'_>,
    event: &Received<'_>,
    now: u64,
) -> Result<Verdict, Unsigned> {
    let signature = event.header(provider.header());
    let time = signed_time(provider, event, signature);
    // The headers the signature covers, and the request does not have.
    let complete = signature.is_some()
        && provider.time_header().is_none_or(|name| event.header(name).is_some())
        && provider.id_header().is_none_or(|name| event.header(name).is_some());
    let (Some(signature), true) = (signature, complete) else {
        return Ok(Verdict::NotTheProviders(Refusal::Unsigned));
    };
    // Everything is there, and the time is not one: Stripe and Paddle keep it
    // in the signature header, and a header that is nothing that can be read
    // is no signature of the provider's.
    if provider.scheme().signs_time() && time.is_none() {
        return Ok(Verdict::NotTheProviders(Refusal::Forged));
    }
    let form = match provider.scheme() {
        Scheme::UrlAndParameters => Some(event.form.ok_or(Unsigned::NoUrl)?),
        _ => None,
    };
    let delivery = Delivery {
        body: event.body,
        at: time.unwrap_or(0),
        id: provider.id_header().and_then(|name| event.header(name)),
        url: form.map(|form| form.url),
        parameters: form.map_or(&[], |form| form.parameters),
    };
    let holds = match key {
        Key::Shared(secret) => verified(provider, secret, &delivery, signature)?,
        Key::Public(written) => verified_with_public_key(
            provider,
            &public_key_read(provider, written)?,
            &delivery,
            signature,
        )?,
    };
    if !holds {
        return Ok(Verdict::NotTheProviders(Refusal::Forged));
    }
    if let Some(tolerance) = provider.tolerance() {
        // A provider with a tolerance signs the time, and the time is there.
        let signed_at = time.unwrap_or(now);
        if now.abs_diff(signed_at) > tolerance.as_secs() {
            return Ok(Verdict::NotTheProviders(Refusal::Stale));
        }
    }
    Ok(Verdict::TheProviders)
}

/// Whether `held` is what `provider`'s events are checked with: of the kind
/// the provider signs with, and one that can be read. `None` when it is, and
/// else what [`received`] returns for it: this is the check `received` makes
/// of the key before any request is read, for a receiver that is to say of
/// its key before the first event comes.
pub fn key_problem(provider: Provider, held: Key<'_>) -> Option<Unsigned> {
    match held {
        Key::Shared(_) if !provider.scheme().with_shared_secret() => Some(Unsigned::KeyPair),
        Key::Shared(secret) => key(provider, secret).map(|_| ()).err(),
        Key::Public(written) => public_key_read(provider, written).map(|_| ()).err(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A secret made up for the tests.
    const SECRET: &str = "it's a secret to everybody";
    /// Svix's secret is base64 after its prefix, as Svix gives one.
    const SVIX_SECRET: &str = "whsec_U2VjcmV0IHRvIGV2ZXJ5Ym9keQ==";
    const STRIPE_SECRET: &str = "whsec_X2hzZWN0";
    const TEXT: &str = r#"{"type":"ping","at":"2026-11-27T16:00:00Z"}"#;
    const BODY: &[u8] = TEXT.as_bytes();
    const AT: u64 = 1_764_250_000;

    const FORM: [(&str, &str); 3] = [
        ("To", "+15551234567"),
        ("From", "+15557654321"),
        ("Body", "Hi"),
    ];

    fn delivery() -> Delivery<'static> {
        Delivery::now(BODY)
            .at(AT)
            .with_id("msg_7f3e")
            .with_form("https://example.test/webhooks/twilio", &FORM)
    }

    fn hmac_sha256(key: &[u8], signed: &[u8]) -> Vec<u8> {
        let mut mac = HmacSha256::new_from_slice(key).unwrap();
        mac.update(signed);
        mac.finalize().into_bytes().to_vec()
    }

    /// The secret of a row, as its provider gives one.
    fn secret_of(provider: Provider) -> &'static str {
        match provider {
            Provider::Clerk | Provider::Resend | Provider::Svix => SVIX_SECRET,
            Provider::Stripe => STRIPE_SECRET,
            _ => SECRET,
        }
    }

    /// Another secret than the row's, well made for the row.
    fn other_secret(provider: Provider) -> &'static str {
        match provider {
            Provider::Clerk | Provider::Resend | Provider::Svix => "whsec_YW5vdGhlciBzZWNyZXQ=",
            _ => "another secret altogether",
        }
    }

    fn signature_of(provider: Provider, delivery: &Delivery<'_>) -> String {
        headers(provider, secret_of(provider), delivery).unwrap()[provider.header()].clone()
    }

    #[test]
    fn every_row_names_what_its_provider_documents() {
        for provider in Provider::ALL {
            let own = provider.documentation();
            let domain = match provider {
                Provider::Clerk => "clerk.com/",
                Provider::Discord => "docs.discord.com/",
                Provider::Github => "docs.github.com/",
                Provider::LemonSqueezy => "docs.lemonsqueezy.com/",
                Provider::Paddle => "developer.paddle.com/",
                Provider::Resend => "resend.com/",
                Provider::Sendgrid => "twilio.com/docs/sendgrid/",
                Provider::Shopify => "shopify.dev/",
                Provider::Slack => "docs.slack.dev/",
                Provider::Stripe => "docs.stripe.com/",
                Provider::Svix => "docs.svix.com/",
                Provider::Twilio => "twilio.com/docs/usage/webhooks/",
            };
            assert!(own.starts_with("https://") && own.contains(domain), "{provider:?}: {own}");
            assert_eq!(Provider::named(provider.id()), Some(provider));
            // A time that is signed is sent, in a header or in the signature.
            assert!(provider.scheme().signs_time() || provider.time_header().is_none());
        }
        assert_eq!(Provider::named("lemon-squeezy"), Some(Provider::LemonSqueezy));
        assert_eq!(Provider::named("nobody"), None);
        assert_eq!(Provider::ALL.len(), 12);
    }

    #[test]
    fn github_is_as_its_own_example() {
        // The secret, the payload and the signature of the page named with
        // the row.
        let delivery = Delivery::now(b"Hello, World!").at(1);
        let sent = headers(Provider::Github, "It's a Secret to Everybody", &delivery).unwrap();
        assert_eq!(
            sent[Provider::Github.header()],
            "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17"
        );
        assert_eq!(sent.len(), 1, "GitHub sends the time in no header");
    }

    #[test]
    fn a_signature_of_the_body_is_the_hmac_of_the_body() {
        let delivery = delivery();
        let of_body = hmac_sha256(SECRET.as_bytes(), BODY);
        assert_eq!(
            signature_of(Provider::Github, &delivery),
            format!("sha256={}", hex::encode(&of_body))
        );
        assert_eq!(signature_of(Provider::LemonSqueezy, &delivery), hex::encode(&of_body));
        assert_eq!(signature_of(Provider::Shopify, &delivery), BASE64.encode(&of_body));
        // The body as it was sent, not as it would be written again.
        assert_ne!(
            signature_of(
                Provider::LemonSqueezy,
                &Delivery::now(b"{\"at\":\"2026-11-27T16:00:00Z\",\"type\":\"ping\"}").at(AT)
            ),
            hex::encode(&of_body)
        );
    }

    #[test]
    fn a_signature_of_the_time_and_the_body_is_the_hmac_of_both() {
        let delivery = delivery();
        let slack = headers(Provider::Slack, SECRET, &delivery).unwrap();
        assert_eq!(slack["X-Slack-Request-Timestamp"], AT.to_string());
        assert_eq!(
            slack[Provider::Slack.header()],
            format!(
                "v0={}",
                hex::encode(hmac_sha256(SECRET.as_bytes(), format!("v0:{AT}:{TEXT}").as_bytes()))
            )
        );
        assert_eq!(slack.len(), 2);

        let stripe = headers(Provider::Stripe, STRIPE_SECRET, &delivery).unwrap();
        let expected = hex::encode(hmac_sha256(b"X2hzZWN0", format!("{AT}.{TEXT}").as_bytes()));
        assert_eq!(stripe[Provider::Stripe.header()], format!("t={AT},v1={expected}"));
        assert_eq!(stripe.len(), 1, "the time is in the signature header");

        let paddle = headers(Provider::Paddle, SECRET, &delivery).unwrap();
        let expected =
            hex::encode(hmac_sha256(SECRET.as_bytes(), format!("{AT}:{TEXT}").as_bytes()));
        assert_eq!(paddle[Provider::Paddle.header()], format!("ts={AT};h1={expected}"));
    }

    #[test]
    fn a_signature_of_the_id_the_time_and_the_body_is_svix_s() {
        let delivery = delivery();
        // The part of the secret after `whsec_`, read as base64.
        let expected = BASE64.encode(hmac_sha256(
            b"Secret to everybody",
            format!("msg_7f3e.{AT}.{TEXT}").as_bytes(),
        ));
        for provider in [Provider::Svix, Provider::Clerk, Provider::Resend] {
            let sent = headers(provider, SVIX_SECRET, &delivery).unwrap();
            assert_eq!(sent[provider.header()], format!("v1,{expected}"), "{provider:?}");
            assert_eq!(sent["svix-timestamp"], AT.to_string());
            assert_eq!(sent["svix-id"], "msg_7f3e");
            assert_eq!(sent.len(), 3);
        }
    }

    #[test]
    fn twilio_signs_the_url_and_the_sorted_form() {
        let delivery = delivery();
        // Sorted by name: Body, From, To; each as its name then its value.
        let signed = "https://example.test/webhooks/twilioBodyHiFrom+15557654321To+15551234567";
        let mut mac = HmacSha1::new_from_slice(SECRET.as_bytes()).unwrap();
        mac.update(signed.as_bytes());
        let expected = BASE64.encode(mac.finalize().into_bytes());
        assert_eq!(signature_of(Provider::Twilio, &delivery), expected);
        assert_eq!(signed_bytes(Provider::Twilio, &delivery).unwrap(), signed.as_bytes());
    }

    /// The seed of an Ed25519 key pair made up for the tests: RFC 8032's
    /// second, in its section 7.1, which publishes it.
    const SEED: &str = "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb";
    /// The public key of that seed, as RFC 8032 publishes it.
    const PUBLIC: &str = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";
    /// An ECDSA key over secp256k1 made with OpenSSL 3.0.13 for the tests,
    /// as PKCS#8 in DER and in base64.
    const PKCS8: &str = "MIGEAgEAMBAGByqGSM49AgEGBSuBBAAKBG0wawIBAQQg/214rqPXU8AmPN7oIaJnX7MGul7FQYRkmap8aVWrasuhRANCAATOymg/2ik3uGhvNlXUGrAN2qOw11I5Ix6Eynd/5AlmjQmQmkf1GPmtt6Vtnrsu+U32sEAgZCQONjEf9Fpzgnsi";
    /// Its public key, as X.509 writes it, in base64.
    const X509: &str = "MFYwEAYHKoZIzj0CAQYFK4EEAAoDQgAEzspoP9opN7hobzZV1BqwDdqjsNdSOSMehMp3f+QJZo0JkJpH9Rj5rbelbZ67LvlN9rBAIGQkDjYxH/Rac4J7Ig==";
    /// Another such key, made the same way, for a forger.
    const OTHER_PKCS8: &str = "MIGEAgEAMBAGByqGSM49AgEGBSuBBAAKBG0wawIBAQQghVM5i9tViLBlgQf6Of82xccEVrvPmU/GdP2AegrNxC+hRANCAAQqsYf8RTtHnjq0J3QnhYZjfI0K9Afi0HsS0OybIyf/LsFQbqDnQvmm+g5knUtChpjUEuv3o0IONYfXgDcXuRXY";
    /// What OpenSSL 3.0.13 signs the time and the body with the test key:
    /// the ASN.1 DER of the signature, in base64.
    const X509_SIGNATURE: &str = "MEUCIH1ZGiFaqRTcLens0o2O3/udVqo8zNeSUAL9cjsAcCeAAiEAqiF/ASw3XFL6R5O4TeifIsiR4Dm4hdD/Dp/Fj4+wyW0=";

    fn discord() -> KeyPair {
        key_pair(Provider::Discord, SEED).unwrap()
    }

    fn sendgrid() -> KeyPair {
        key_pair(Provider::Sendgrid, PKCS8).unwrap()
    }

    #[test]
    fn the_key_pair_is_the_one_rfc_8032_names() {
        // RFC 8032, section 7.1, TEST 1: a seed, the public key it gives,
        // and the signature of no bytes.
        let seed: [u8; 32] =
            hex::decode("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
                .unwrap()
                .try_into()
                .unwrap();
        assert_eq!(
            public_key_written(&KeyPair::Ed25519(seed)).unwrap(),
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        );
        let signature = Ed25519SigningKey::from_bytes(&seed).sign(b"");
        assert_eq!(
            hex::encode(signature.to_bytes()),
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
             5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
        );
        // The key made up for the tests gives the public key RFC 8032 names.
        assert_eq!(public_key_written(&discord()).unwrap(), PUBLIC);
    }

    #[test]
    fn the_two_who_sign_with_a_key_pair_sign_as_their_providers_do() {
        let delivery = delivery();
        for provider in [Provider::Discord, Provider::Sendgrid] {
            assert!(!provider.scheme().with_shared_secret());
            assert_eq!(headers(provider, SECRET, &delivery), Err(Unsigned::KeyPair));
            assert_eq!(verified(provider, SECRET, &delivery, "00"), Err(Unsigned::KeyPair));
            // The time of signing as it is sent, then the body.
            assert_eq!(
                signed_bytes(provider, &delivery).unwrap(),
                format!("{AT}{TEXT}").as_bytes()
            );
            assert!(provider.time_header().is_some());
        }

        // Discord: the signature in hexadecimal, and the time beside it.
        let sent = headers_with_key_pair(Provider::Discord, &discord(), &delivery).unwrap();
        assert_eq!(sent["X-Signature-Timestamp"], AT.to_string());
        let signature = sent["X-Signature-Ed25519"].as_str();
        // What OpenSSL 3.0.13 signs the time and the body with that key.
        assert_eq!(
            signature,
            "a0f978d15cb0757a046768612e11b777ed403679627cd24871c5e55e96cf0f29\
             d4019964ed7a900047b889818e9ad33e7de8d7ba898304ce33602b7e5067e10c"
        );
        assert_eq!(
            verified_with_key_pair(Provider::Discord, &discord(), &delivery, signature),
            Ok(true)
        );
        // Another key, or a body changed by one byte, refuses it; so does a
        // signature that is not one of the provider's.
        let other = KeyPair::Ed25519([7; 32]);
        assert_eq!(
            verified_with_key_pair(Provider::Discord, &other, &delivery, signature),
            Ok(false)
        );
        let changed = Delivery::now(b"{\"type\":\"ping\"}").at(AT);
        assert_eq!(
            verified_with_key_pair(Provider::Discord, &discord(), &changed, signature),
            Ok(false)
        );
        assert_eq!(
            verified_with_key_pair(Provider::Discord, &discord(), &delivery, "not hex"),
            Ok(false)
        );

        // SendGrid: the signature in base64 as ASN.1 DER, which opens with a
        // SEQUENCE, and the time beside it.
        let sent = headers_with_key_pair(Provider::Sendgrid, &sendgrid(), &delivery).unwrap();
        assert_eq!(sent["X-Twilio-Email-Event-Webhook-Timestamp"], AT.to_string());
        let signature = sent["X-Twilio-Email-Event-Webhook-Signature"].as_str();
        assert_eq!(BASE64.decode(signature).unwrap()[0], 0x30);
        assert_eq!(
            verified_with_key_pair(Provider::Sendgrid, &sendgrid(), &delivery, signature),
            Ok(true),
            "what the mock signs holds under its own check"
        );
        assert_eq!(public_key_written(&sendgrid()).unwrap(), X509);
        // What OpenSSL 3.0.13 signs the time and the body with that key.
        assert_eq!(
            verified_with_key_pair(Provider::Sendgrid, &sendgrid(), &delivery, X509_SIGNATURE),
            Ok(true),
            "what OpenSSL signs holds"
        );
        // Another key, or a body changed by one byte, refuses it; so does a
        // signature that is not ASN.1 DER in base64.
        let other = key_pair(Provider::Sendgrid, OTHER_PKCS8).unwrap();
        assert_eq!(
            verified_with_key_pair(Provider::Sendgrid, &other, &delivery, signature),
            Ok(false)
        );
        assert_eq!(
            verified_with_key_pair(Provider::Sendgrid, &other, &delivery, X509_SIGNATURE),
            Ok(false)
        );
        assert_eq!(
            verified_with_key_pair(Provider::Sendgrid, &sendgrid(), &changed, signature),
            Ok(false)
        );
        assert_eq!(
            verified_with_key_pair(Provider::Sendgrid, &sendgrid(), &delivery, "AAAA"),
            Ok(false)
        );

        // A key of the other kind, or one given for a provider that signs
        // with a shared secret, is named; so is a secret that is no key.
        for (provider, key) in [
            (Provider::Discord, &sendgrid()),
            (Provider::Sendgrid, &discord()),
            (Provider::Stripe, &discord()),
        ] {
            assert_eq!(
                headers_with_key_pair(provider, key, &delivery),
                Err(Unsigned::SecretNotAKey),
                "{provider:?}"
            );
            assert_eq!(
                verified_with_key_pair(provider, key, &delivery, "00"),
                Err(Unsigned::SecretNotAKey),
                "{provider:?}"
            );
        }
        assert_eq!(key_pair(Provider::Stripe, SECRET), Err(Unsigned::SecretNotAKey));
        assert_eq!(key_pair(Provider::Discord, "not a key"), Err(Unsigned::SecretNotAKey));
        assert_eq!(key_pair(Provider::Sendgrid, "AAAA"), Ok(KeyPair::Secp256k1(vec![0; 3])));
        assert_eq!(
            public_key_written(&KeyPair::Secp256k1(vec![0; 3])),
            Err(Unsigned::SecretNotAKey)
        );
    }

    #[test]
    fn what_a_row_signs_is_what_it_takes_and_nothing_else() {
        let delivery = delivery();
        for provider in Provider::ALL {
            if !provider.scheme().with_shared_secret() {
                continue;
            }
            let sent = signature_of(provider, &delivery);
            assert_eq!(
                verified(provider, secret_of(provider), &delivery, &sent),
                Ok(true),
                "{provider:?}"
            );
            // A body changed by one byte, or for Twilio a parameter of its
            // form changed by one: Twilio signs the form and not the body
            // beside it.
            let changed =
                Delivery::now(b"{\"type\":\"ping\",\"at\":\"2026-11-27T16:00:01Z\"}").at(AT);
            let changed = match provider.id_header() {
                Some(_) => changed.with_id("msg_7f3e"),
                None => changed,
            };
            let changed = match provider.scheme() {
                Scheme::UrlAndParameters => changed.with_form(
                    "https://example.test/webhooks/twilio",
                    &[
                        ("To", "+15551234567"),
                        ("From", "+15557654321"),
                        ("Body", "Ho"),
                    ],
                ),
                _ => changed,
            };
            assert_eq!(
                verified(provider, secret_of(provider), &changed, &sent),
                Ok(false),
                "{provider:?}: what was signed changed is taken"
            );
            // Another secret.
            assert_eq!(
                verified(provider, other_secret(provider), &delivery, &sent),
                Ok(false),
                "{provider:?}: another secret's signature is taken"
            );
        }
    }

    #[test]
    fn a_time_signed_is_the_time_sent() {
        let delivery = delivery();
        for provider in [
            Provider::Slack,
            Provider::Discord,
            Provider::Sendgrid,
            Provider::Svix,
            Provider::Clerk,
            Provider::Resend,
        ] {
            if !provider.scheme().with_shared_secret() {
                continue;
            }
            let sent = signature_of(provider, &delivery);
            let later = Delivery::now(BODY).at(AT + 60 * 60 * 24 * 365).with_id("msg_7f3e");
            assert_eq!(
                verified(provider, secret_of(provider), &later, &sent),
                Ok(false),
                "{provider:?}: the time signed is the time of the header"
            );
        }
        // Stripe and Paddle hold the time in the signature header itself.
        let stripe = signature_of(Provider::Stripe, &delivery);
        let replaced = stripe.replace(&format!("t={AT},"), &format!("t={},", AT + 31_536_000));
        assert_eq!(verified(Provider::Stripe, STRIPE_SECRET, &delivery, &replaced), Ok(false));
        assert_eq!(verified(Provider::Stripe, STRIPE_SECRET, &delivery, &stripe), Ok(true));
        let paddle = signature_of(Provider::Paddle, &delivery);
        let replaced = paddle.replace(&format!("ts={AT};"), &format!("ts={},", AT + 31_536_000));
        assert_eq!(verified(Provider::Paddle, SECRET, &delivery, &replaced), Ok(false));
    }

    #[test]
    fn several_signatures_and_entries_untold_of_are_taken_as_the_providers_say() {
        let delivery = delivery();
        // Stripe: a second signature from the time a secret is replaced, an
        // entry of another scheme, and entries that are nobody's business.
        let v1 = signature_of(Provider::Stripe, &delivery);
        let v1 = v1.strip_prefix(&format!("t={AT},")).unwrap();
        let wrong = hex::encode([0xaa; 32]);
        let header = format!("t={AT},v1={wrong},v0=zzz,secret=whsec_****,{v1},destination=we_1");
        assert_eq!(verified(Provider::Stripe, STRIPE_SECRET, &delivery, &header), Ok(true));
        let header = format!("t={AT},v0={v1},v1={wrong},destination=we_1");
        assert_eq!(verified(Provider::Stripe, STRIPE_SECRET, &delivery, &header), Ok(false));

        // Svix: a space-separated list, where one is the delivery's.
        let v1 = signature_of(Provider::Svix, &delivery);
        let header = format!("v1,AAAA{}, {v1}", "A".repeat(20));
        assert_eq!(verified(Provider::Svix, SVIX_SECRET, &delivery, &header), Ok(true));
        assert_eq!(
            verified(Provider::Svix, SVIX_SECRET, &delivery, &v1.replace("v1,", "v2,")),
            Ok(false)
        );

        // Paddle: more than one h1 while a secret is replaced.
        let h1 = signature_of(Provider::Paddle, &delivery);
        let header = format!("{};h1={}", h1, hex::encode([0u8; 32]));
        assert_eq!(verified(Provider::Paddle, SECRET, &delivery, &header), Ok(true));
    }

    #[test]
    fn what_is_missing_is_named() {
        let delivery = Delivery::now(BODY);
        assert_eq!(headers(Provider::Svix, SVIX_SECRET, &delivery), Err(Unsigned::NoId));
        assert_eq!(
            verified(Provider::Svix, SVIX_SECRET, &delivery, "v1,AAAA"),
            Err(Unsigned::NoId)
        );
        assert_eq!(headers(Provider::Twilio, SECRET, &delivery), Err(Unsigned::NoUrl));
        assert_eq!(verified(Provider::Twilio, SECRET, &delivery, "AAAA"), Err(Unsigned::NoUrl));
        assert_eq!(
            headers(Provider::Svix, "whsec_not base64!", &Delivery::now(BODY).with_id("x")),
            Err(Unsigned::SecretNotBase64)
        );
        assert_eq!(
            Unsigned::NoId.to_string(),
            "the signature covers the event's id, and the delivery has none"
        );
        assert_eq!(
            Unsigned::KeyPair.to_string(),
            "signed with a key of its own, and not with a shared secret"
        );
    }

    #[test]
    fn the_reference_page_lists_every_provider_as_the_table_does() {
        let page = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../book/src/reference/webhook-signatures.md");
        let page = std::fs::read_to_string(&page)
            .unwrap_or_else(|error| panic!("{}: {error}", page.display()));
        for provider in Provider::ALL {
            let row = page
                .lines()
                .find(|line| line.starts_with(&format!("| {} |", provider.name())))
                .unwrap_or_else(|| panic!("{} has no row on the page", provider.name()));
            for header in [
                Some(provider.header()),
                provider.time_header(),
                provider.id_header(),
            ]
            .into_iter()
            .flatten()
            {
                assert!(
                    row.contains(&format!("`{header}`")),
                    "{header} is not in {provider:?}'s row: {row}"
                );
            }
            let allowed = match provider.tolerance() {
                None if provider.scheme().signs_time() => "not said",
                None => "not signed",
                Some(time) if time.as_secs() < 60 => "5 seconds",
                Some(_) => "5 minutes",
            };
            assert!(row.contains(allowed), "{allowed} is not in {provider:?}'s row: {row}");
        }
    }

    #[test]
    fn a_tolerance_is_said_where_the_provider_says_one() {
        assert_eq!(Provider::Slack.tolerance(), Some(Duration::from_secs(300)));
        assert_eq!(Provider::Stripe.tolerance(), Some(Duration::from_secs(300)));
        assert_eq!(Provider::Paddle.tolerance(), Some(Duration::from_secs(5)));
        for provider in [
            Provider::Clerk,
            Provider::Discord,
            Provider::Github,
            Provider::LemonSqueezy,
            Provider::Resend,
            Provider::Sendgrid,
            Provider::Shopify,
            Provider::Svix,
            Provider::Twilio,
        ] {
            assert_eq!(provider.tolerance(), None, "{provider:?}");
        }
    }

    /// Another Ed25519 seed, RFC 8032's first of its tests in section 7.1,
    /// for a forger.
    const OTHER_SEED: &str = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";

    /// The key pair of a provider that signs with one, for the tests.
    fn pair_of(provider: Provider) -> KeyPair {
        match provider {
            Provider::Discord => discord(),
            Provider::Sendgrid => sendgrid(),
            _ => unreachable!("{provider:?} shares a secret"),
        }
    }

    /// What the application holds to check the provider's events with.
    fn the_key(provider: Provider) -> Key<'static> {
        if provider.scheme().with_shared_secret() {
            Key::Shared(secret_of(provider))
        } else {
            Key::Public(match provider {
                Provider::Discord => PUBLIC,
                Provider::Sendgrid => X509,
                _ => unreachable!("{provider:?} shares a secret"),
            })
        }
    }

    /// The form Twilio sends for the delivery of the tests, as a request
    /// that arrived holds it.
    fn form() -> Form<'static> {
        Form {
            url: "https://example.test/webhooks/twilio",
            parameters: &FORM,
        }
    }

    /// The delivery of the tests as signed with `secret`, or with `key`, as
    /// a request that arrived: the headers in any case the provider writes
    /// them, the body, and Twilio's form.
    fn arrival(provider: Provider, secret: &str, key: Option<&KeyPair>) -> Received<'static> {
        let delivery = delivery();
        let sent = match key {
            Some(key) => headers_with_key_pair(provider, key, &delivery).unwrap(),
            None => headers(provider, secret, &delivery).unwrap(),
        };
        let mut headers: Vec<(String, String)> =
            sent.into_iter().map(|(name, value)| (name.to_string(), value)).collect();
        // As a request carries them, the names in any case: here as the
        // provider writes them, which is not always lower case.
        headers[0].0 = headers[0].0.to_uppercase();
        let headers = Box::leak(headers.into_boxed_slice());
        let form = (provider == Provider::Twilio).then_some(form());
        Received {
            headers,
            body: BODY,
            form,
        }
    }

    /// What the provider sends for the delivery of the tests.
    fn arrival_of(provider: Provider) -> Received<'static> {
        let key = (!provider.scheme().with_shared_secret()).then(|| pair_of(provider));
        arrival(provider, secret_of(provider), key.as_ref())
    }

    #[test]
    fn a_public_key_verifies_what_the_key_pair_signed() {
        let delivery = delivery();
        for provider in [Provider::Discord, Provider::Sendgrid] {
            let key = pair_of(provider);
            let sent = headers_with_key_pair(provider, &key, &delivery).unwrap();
            let signature = &sent[provider.header()];
            assert!(verified_with_key_pair(provider, &key, &delivery, signature).unwrap());
            let public = public_key(&key).unwrap();
            assert!(verified_with_public_key(provider, &public, &delivery, signature).unwrap());
            assert_eq!(
                verified_with_public_key(provider, &public, &delivery, "not a signature"),
                Ok(false)
            );
        }
    }

    #[test]
    fn an_event_the_provider_signed_is_the_provider_s() {
        for provider in Provider::ALL {
            let event = arrival_of(provider);
            assert_eq!(
                received(provider, the_key(provider), &event, AT),
                Ok(Verdict::TheProviders),
                "{provider:?}"
            );
            // An hour later, where the provider says how late is too late.
            let later = AT + 60 * 60;
            let expected = provider
                .tolerance()
                .map_or(Verdict::TheProviders, |_| Verdict::NotTheProviders(Refusal::Stale));
            assert_eq!(
                received(provider, the_key(provider), &event, later),
                Ok(expected),
                "{provider:?}"
            );
        }
        // Three say how old is too old.
        let strict: Vec<_> = Provider::ALL
            .into_iter()
            .filter(|provider| provider.tolerance().is_some())
            .collect();
        assert_eq!(strict, [Provider::Paddle, Provider::Slack, Provider::Stripe]);
    }

    #[test]
    fn an_event_with_no_signature_is_unsigned() {
        for provider in Provider::ALL {
            let event = arrival_of(provider);
            let headers: Vec<(String, String)> = event
                .headers
                .iter()
                .filter(|(name, _)| !name.eq_ignore_ascii_case(provider.header()))
                .cloned()
                .collect();
            let event = Received {
                headers: &headers,
                ..event
            };
            assert_eq!(
                received(provider, the_key(provider), &event, AT),
                Ok(Verdict::NotTheProviders(Refusal::Unsigned)),
                "{provider:?}"
            );
        }
    }

    #[test]
    fn an_event_signed_by_another_is_forged() {
        for provider in Provider::ALL {
            let signed = arrival_of(provider);
            let forged = if provider.scheme().with_shared_secret() {
                arrival(provider, other_secret(provider), None)
            } else {
                let other = match provider {
                    Provider::Discord => key_pair(provider, OTHER_SEED),
                    Provider::Sendgrid => key_pair(provider, OTHER_PKCS8),
                    _ => unreachable!(),
                }
                .unwrap();
                arrival(provider, SECRET, Some(&other))
            };
            let ask = |headers: &[(String, String)]| {
                received(
                    provider,
                    the_key(provider),
                    &Received {
                        headers,
                        body: signed.body,
                        form: signed.form,
                    },
                    AT,
                )
            };
            assert_eq!(ask(signed.headers), Ok(Verdict::TheProviders), "{provider:?}");
            let mut headers: Vec<(String, String)> = signed.headers.to_vec();
            let at = headers
                .iter()
                .position(|(name, _)| name.eq_ignore_ascii_case(provider.header()))
                .expect("the signature header");
            let theirs = forged
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(provider.header()))
                .expect("the forged signature")
                .1
                .clone();
            headers[at].1 = theirs;
            assert_eq!(
                ask(&headers),
                Ok(Verdict::NotTheProviders(Refusal::Forged)),
                "{provider:?}: signed by another"
            );
            // Nothing that can be read as the provider's signature.
            headers[at].1 = "not a signature".to_string();
            assert_eq!(
                ask(&headers),
                Ok(Verdict::NotTheProviders(Refusal::Forged)),
                "{provider:?}: nothing that can be read"
            );
            // The body changed on the way.
            let changed = Received {
                body: b"{\"type\":\"ping\",\"at\":\"2026-11-27T16:01:00Z\"}",
                ..signed
            };
            if provider == Provider::Twilio {
                // Twilio signs the URL and the form, and the body is not among them.
                assert_eq!(
                    received(provider, the_key(provider), &changed, AT),
                    Ok(Verdict::TheProviders)
                );
            } else {
                assert_eq!(
                    received(provider, the_key(provider), &changed, AT),
                    Ok(Verdict::NotTheProviders(Refusal::Forged)),
                    "{provider:?}: the body changed"
                );
            }
        }
    }

    #[test]
    fn an_old_event_is_stale_where_the_provider_says_how_old() {
        for provider in Provider::ALL {
            let Some(tolerance) = provider.tolerance() else {
                continue;
            };
            let event = arrival_of(provider);
            let key = the_key(provider);
            let at = |now: u64| received(provider, key, &event, now);
            assert_eq!(
                at(AT + tolerance.as_secs()),
                Ok(Verdict::TheProviders),
                "{provider:?}: as late as it allows"
            );
            assert_eq!(
                at(AT - tolerance.as_secs()),
                Ok(Verdict::TheProviders),
                "{provider:?}: a clock a little behind"
            );
            assert_eq!(
                at(AT + tolerance.as_secs() + 1),
                Ok(Verdict::NotTheProviders(Refusal::Stale)),
                "{provider:?}: later than it allows"
            );
            assert_eq!(
                at(AT.saturating_sub(tolerance.as_secs() + 1)),
                Ok(Verdict::NotTheProviders(Refusal::Stale)),
                "{provider:?}: signed for a time yet to come"
            );
        }
    }

    #[test]
    fn an_event_without_what_its_signature_covers_is_unsigned() {
        for provider in Provider::ALL {
            let covered: Vec<&str> =
                provider.time_header().into_iter().chain(provider.id_header()).collect();
            for name in covered {
                let event = arrival_of(provider);
                let headers: Vec<(String, String)> = event
                    .headers
                    .iter()
                    .filter(|(held, _)| !held.eq_ignore_ascii_case(name))
                    .cloned()
                    .collect();
                let event = Received {
                    headers: &headers,
                    ..event
                };
                assert_eq!(
                    received(provider, the_key(provider), &event, AT),
                    Ok(Verdict::NotTheProviders(Refusal::Unsigned)),
                    "{provider:?} without {name}"
                );
            }
        }
    }

    #[test]
    fn a_time_that_is_not_a_number_is_forged() {
        for provider in [Provider::Stripe, Provider::Paddle] {
            let event = arrival_of(provider);
            let mut headers: Vec<(String, String)> = event.headers.to_vec();
            let at = headers
                .iter()
                .position(|(name, _)| name.eq_ignore_ascii_case(provider.header()))
                .expect("the signature header");
            // The time is in the signature header for these two.
            assert!(
                headers[at].1.contains(&AT.to_string()),
                "{provider:?}: the time is in the signature header"
            );
            let broken = headers[at].1.replace(&AT.to_string(), "not-a-time");
            headers[at].1 = broken;
            let event = Received {
                headers: &headers,
                ..event
            };
            // Every header is there, and the signature is nothing the provider could have sent.
            assert_eq!(
                received(provider, the_key(provider), &event, AT),
                Ok(Verdict::NotTheProviders(Refusal::Forged)),
                "{provider:?}"
            );
        }
    }

    #[test]
    fn the_key_must_be_of_the_provider_s_kind() {
        let stripe = arrival_of(Provider::Stripe);
        let svix = arrival_of(Provider::Svix);
        let from_discord = arrival_of(Provider::Discord);
        let from_sendgrid = arrival_of(Provider::Sendgrid);
        // A public key where the provider shares a secret.
        assert_eq!(
            received(Provider::Stripe, Key::Public(PUBLIC), &stripe, AT),
            Err(Unsigned::SharedSecret)
        );
        // A secret where the provider signs with a key of its own.
        assert_eq!(
            received(Provider::Discord, Key::Shared(SECRET), &from_discord, AT),
            Err(Unsigned::KeyPair)
        );
        // A secret that is not as the provider gives one.
        assert_eq!(
            received(Provider::Svix, Key::Shared("whsec_not base64!"), &svix, AT),
            Err(Unsigned::SecretNotBase64)
        );
        // A public key that is not one.
        for (provider, event) in [
            (Provider::Discord, &from_discord),
            (Provider::Sendgrid, &from_sendgrid),
        ] {
            assert_eq!(
                received(provider, Key::Public("not a key"), event, AT),
                Err(Unsigned::SecretNotAKey),
                "{provider:?}"
            );
        }
        // SendGrid's public key between the lines of its armour is the same key.
        let pem = format!("-----BEGIN PUBLIC KEY-----\n{X509}\n-----END PUBLIC KEY-----\n");
        assert_eq!(
            received(Provider::Sendgrid, Key::Public(&pem), &from_sendgrid, AT),
            Ok(Verdict::TheProviders)
        );
        // The key the tests hold for Discord is the one RFC 8032 names for the seed.
        assert_eq!(public_key_written(&discord()).unwrap(), PUBLIC);
    }

    #[test]
    fn twilio_is_checked_against_the_url_and_the_form() {
        let event = arrival_of(Provider::Twilio);
        let without = Received {
            form: None,
            ..event
        };
        assert_eq!(
            received(Provider::Twilio, Key::Shared(SECRET), &without, AT),
            Err(Unsigned::NoUrl)
        );
        let elsewhere = Form {
            url: "https://evil.test/webhooks/twilio",
            parameters: &FORM,
        };
        let event = Received {
            form: Some(elsewhere),
            ..event
        };
        assert_eq!(
            received(Provider::Twilio, Key::Shared(SECRET), &event, AT),
            Ok(Verdict::NotTheProviders(Refusal::Forged))
        );
        let retyped: [(&str, &str); 3] = [
            ("To", "+15551234567"),
            ("From", "+15557654321"),
            ("Body", "Bye"),
        ];
        let event = Received {
            form: Some(Form {
                url: "https://example.test/webhooks/twilio",
                parameters: &retyped,
            }),
            ..event
        };
        assert_eq!(
            received(Provider::Twilio, Key::Shared(SECRET), &event, AT),
            Ok(Verdict::NotTheProviders(Refusal::Forged))
        );
    }

    #[test]
    fn a_key_is_judged_before_any_event_is_read() {
        for provider in Provider::ALL {
            assert_eq!(key_problem(provider, the_key(provider)), None, "{provider:?}");
            // The other kind of key, for the same provider.
            let other = if provider.scheme().with_shared_secret() {
                Key::Public(PUBLIC)
            } else {
                Key::Shared(SECRET)
            };
            assert_eq!(
                key_problem(provider, other),
                Some(if provider.scheme().with_shared_secret() {
                    Unsigned::SharedSecret
                } else {
                    Unsigned::KeyPair
                }),
                "{provider:?}"
            );
        }
        // A secret that is not as the provider gives one, and a public key that is not one.
        assert_eq!(
            key_problem(Provider::Svix, Key::Shared("whsec_not base64!")),
            Some(Unsigned::SecretNotBase64)
        );
        for provider in [Provider::Discord, Provider::Sendgrid] {
            assert_eq!(
                key_problem(provider, Key::Public("not a key")),
                Some(Unsigned::SecretNotAKey),
                "{provider:?}"
            );
        }
    }
}
