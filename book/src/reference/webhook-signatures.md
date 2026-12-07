# Webhook Signatures

A provider signs each webhook it sends, so that the application can check that the event is the provider's and that nothing changed it on the way. This page is the table of how each does it: the header that carries the signature, what is signed, and how the signature is written.

Each row is taken from the provider's own documentation, read on 2026-11-27, and names the page it was taken from. It is kept in `mockforge_contracts::webhook_signatures`, where a test signs with a secret made up for each row, and a test holds this page to the table.

## The table

| Provider | Signature header | What is signed | Written as | Time allowed |
| --- | --- | --- | --- | --- |
| Clerk | `svix-signature`, with `svix-id` and `svix-timestamp` | id, time and body, each after a full stop | `v1,` then HMAC-SHA256 in base64 | not said |
| Discord | `X-Signature-Ed25519`, with `X-Signature-Timestamp` | time, then body | Ed25519 in hexadecimal | not said |
| GitHub | `X-Hub-Signature-256` | body | `sha256=` then HMAC-SHA256 in hexadecimal | not signed |
| Lemon Squeezy | `X-Signature` | body | HMAC-SHA256 in hexadecimal | not signed |
| Paddle | `Paddle-Signature` | time, a colon, then body | `ts=<time>;h1=<signature>` in hexadecimal | 5 seconds |
| Resend | `svix-signature`, with `svix-id` and `svix-timestamp` | id, time and body, each after a full stop | `v1,` then HMAC-SHA256 in base64 | not said |
| SendGrid | `X-Twilio-Email-Event-Webhook-Signature`, with `X-Twilio-Email-Event-Webhook-Timestamp` | time, then body | ECDSA with SHA-256 over secp256k1, in base64 as ASN.1 DER | not said |
| Shopify | `X-Shopify-Hmac-Sha256` | body | HMAC-SHA256 in base64 | not signed |
| Slack | `X-Slack-Signature`, with `X-Slack-Request-Timestamp` | `v0`, time and body, each after a colon | `v0=` then HMAC-SHA256 in hexadecimal | 5 minutes |
| Stripe | `Stripe-Signature` | time, a full stop, then body | `t=<time>,v1=<signature>` in hexadecimal | 5 minutes, as its libraries have it |
| Svix | `svix-signature`, with `svix-id` and `svix-timestamp` | id, time and body, each after a full stop | `v1,` then HMAC-SHA256 in base64 | not said |
| Twilio | `X-Twilio-Signature` | the URL, then each parameter of the form by name and value, sorted by name | HMAC-SHA1 in base64 | not signed |

Three things to know of it:

- **The body is signed as it was sent.** Nothing may parse it and write it again first: a key moved or a space added makes every signature wrong.
- **The time is there to refuse an old delivery sent again.** A provider that signs the time lets the application compare it with its own clock. The table says what the provider allows where the provider says; the rest is the application's to choose.
- **Two sign with a key of their own.** Discord and SendGrid have the application check with a public key. The table computes both: Discord's, an Ed25519 signature over the time and the body from the seed of the key; and SendGrid's, an ECDSA signature over secp256k1 of them from the key.

## Checking a handler

What a provider would send for a delivery can be had directly, to check that a handler takes it, and that it refuses a signature that is not the provider's.

```rust
use mockforge_contracts::webhook_signatures::{headers, verified, Delivery, Provider};

let secret = "It's a Secret to Everybody";
let delivery = Delivery::now(br#"{"type":"user.created"}"#);

// The headers GitHub sends with this delivery.
let sent = headers(Provider::Github, secret, &delivery)?;
// sent["X-Hub-Signature-256"] is "sha256=" and the signature.

// What a handler asks of a request it was sent.
let taken = verified(Provider::Github, secret, &delivery, &sent["X-Hub-Signature-256"])?;
assert!(taken);
```

`verified` judges the signature alone. Where the signature header holds the time, as Stripe's and Paddle's do, that is the time signed; elsewhere it is the delivery's. `Provider::tolerance` says how far from now the provider lets a delivery be, where the provider says.

Twilio signs the URL and the parameters of a form, so its delivery is given both:

```rust
use mockforge_contracts::webhook_signatures::{Delivery, Provider};

let delivery = Delivery::now(b"")
    .with_form("https://app.example/webhooks/twilio", &[("To", "+15551234567"), ("From", "+15557654321")]);
let sent = headers(Provider::Twilio, "an auth token", &delivery)?;
```

For a JSON body Twilio adds a `bodySHA256` parameter to the URL, holding the SHA-256 of the body, and signs that URL.

## Receiving an event

A handler that receives a provider's webhooks has more to decide than whether a signature is the provider's: whether the request is signed at all, whether it is of late where the provider says how late is too late, and whether everything the signature covers is there. `received` makes that decision for a request as it arrived:

```rust
use mockforge_contracts::webhook_signatures::{received, Key, Received, Provider, Refusal, Verdict};

// The request as it arrived: the headers by name and value, in any case,
// and the body as it came. `now` is the application's clock, in seconds.
let event = Received { headers: &request_headers, body: &request_body, form: None };

match received(Provider::Stripe, Key::Shared("whsec_…"), &event, now)? {
    Verdict::TheProviders => { /* the event is Stripe's */ }
    Verdict::NotTheProviders(Refusal::Unsigned) => { /* no signature, or none of what it covers */ }
    Verdict::NotTheProviders(Refusal::Forged) => { /* signed by another, or over another body */ }
    Verdict::NotTheProviders(Refusal::Stale) => { /* signed more than five minutes from now */ }
}
```

- **A request that lacks what the signature covers is refused, and is not an error:** with no signature header, without the time header where the provider sends one, or without `svix-id` where the signature covers it. An error says the application could check nothing: its secret is not one the provider could have given, or it holds a public key where the provider shares a secret, or the other way about.
- **The time is judged where the provider says how old is too old:** Paddle's 5 seconds, Slack's and Stripe's 5 minutes. For the rest nothing is judged, as their pages say nothing; an application that wants a limit of its own reads the time from the request's headers.
- **Discord and SendGrid are checked with the public key,** `Key::Public`: Discord's in hexadecimal and SendGrid's in base64, as `public_key_written` gives them from the key a mock signs with. SendGrid's is read between the lines of its armour as well, as a PEM gives it, for the reason the next section gives.
- **Twilio needs the URL and the form,** in `Received::form`, as `Delivery::with_form` gives them to sign.

The body is to be the bytes as they came, as it is for `verified`: parsed and written again, every signature is wrong.

## What the providers do not say

A row says only what its page says. These are left as the page leaves them:

- **Stripe** says the secret begins with `whsec_` and nothing more of it. The rest is used as it is written.
- **Discord** shows how it signs in code only, and says nothing of how old a delivery may be.
- **SendGrid** says ECDSA with SHA-256, and not which curve nor how old a delivery may be. The curve, secp256k1, is the one the Node helper the page links verifies with, and the key the application checks with is read by that helper as a PEM and by the Python one as base64.
- **Svix** says to check the time against your own, and gives no number. Clerk and Resend send through Svix: Clerk's page names `svix-id` alone, and Resend's names the headers in its examples only.
- **Lemon Squeezy** and **Twilio** show how they sign in code and examples, and not in words.

Where a provider changes how it signs, the row changes with it, and the test with the row.

## Where it is going

The range's `webhooks` pack plants, for every provider of the table, an endpoint that takes its event with no signature at all, and a test holds the pack to the table: a provider added here fails it until the pack takes its events. A mock that sends a provider's webhooks itself, signed as the provider signs them and with a delivery log to read them back from, is `serve --webhooks`; and a mock that receives them, and checks them where the application's setting says so, is the `x-mockforge-verify-webhook` extension of an operation: both are in [Webhooks: the Provider's Side](../user-guide/webhooks.md).
