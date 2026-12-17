//! The email-change flow against an in-memory store and a mailer that records.
//!
//! Every test is adversarial on purpose. Each one tries what a stolen
//! session, someone who reads the wrong inbox, or a replayed link would try,
//! and asserts the account did not move.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use super::*;
use crate::models::EMAIL_CHANGE_TOKEN_TTL_HOURS;
use crate::store::SqliteRegistryStore;
use async_trait::async_trait;

const PASSWORD: &str = "correct horse battery staple";
const CURRENT: &str = "owner@example.com";
const NEW: &str = "new-address@example.com";
const OTHER_NEW: &str = "other-address@example.com";

// ─── fixtures ──────────────────────────────────────────────────────────────

/// A password hash at the cheapest bcrypt cost: tests verify passwords
/// dozens of times, and the cost is read from the hash.
fn password_hash(password: &str) -> String {
    bcrypt::hash(password, 4).expect("hash fixture password")
}

/// Records what it was asked to send, and can be told to fail or to be
/// unconfigured.
struct RecordingMailer {
    configured: bool,
    failing: AtomicBool,
    sent: Mutex<Vec<EmailMessage>>,
}

impl RecordingMailer {
    fn new(configured: bool) -> Self {
        Self {
            configured,
            failing: AtomicBool::new(false),
            sent: Mutex::new(Vec::new()),
        }
    }

    fn set_failing(&self, failing: bool) {
        self.failing.store(failing, Ordering::SeqCst);
    }

    fn sent(&self) -> Vec<EmailMessage> {
        self.sent.lock().unwrap().clone()
    }

    /// Every recipient, in the order the mails went out.
    fn recipients(&self) -> Vec<String> {
        self.sent().into_iter().flat_map(|mail| mail.to).collect()
    }

    /// The mails sent to exactly `address`, oldest first.
    fn to(&self, address: &str) -> Vec<EmailMessage> {
        self.sent()
            .into_iter()
            .filter(|mail| mail.to.iter().any(|to| to == address))
            .collect()
    }

    fn assert_no_link_mailed_to(&self, address: &str) {
        let mails = self.to(address);
        assert!(!mails.is_empty(), "nothing was mailed to {address}");
        for mail in &mails {
            for body in [&mail.html_body, &mail.text_body] {
                assert!(!body.contains("token"), "token leaked to {address}: {body}");
                assert!(!body.contains("confirm-email-change"), "link leaked to {address}: {body}");
            }
        }
    }
}

#[async_trait]
impl Mailer for RecordingMailer {
    fn is_configured(&self) -> bool {
        self.configured
    }

    async fn send(&self, message: EmailMessage) -> anyhow::Result<()> {
        if self.failing.load(Ordering::SeqCst) {
            anyhow::bail!("fixture provider outage");
        }
        self.sent.lock().unwrap().push(message);
        Ok(())
    }
}

/// A fixed answer to "where else can this account sign in".
struct SignIn {
    social: Option<&'static str>,
    sso_domain: Option<&'static str>,
}

fn no_external_sign_in() -> SignIn {
    SignIn {
        social: None,
        sso_domain: None,
    }
}

#[async_trait]
impl ExternalSignIn for SignIn {
    async fn social_provider(&self, _user_id: Uuid) -> StoreResult<Option<String>> {
        Ok(self.social.map(str::to_string))
    }

    async fn sso_domain(&self, _email: &str) -> StoreResult<Option<String>> {
        Ok(self.sso_domain.map(str::to_string))
    }
}

async fn fixture_store() -> SqliteRegistryStore {
    SqliteRegistryStore::connect("sqlite::memory:").await.expect("in-memory store")
}

/// An account that signs in with `password`.
async fn account(store: &SqliteRegistryStore, email: &str, password: &str) -> User {
    let username = format!("user_{}", Uuid::new_v4().simple());
    store
        .create_user(&username, email, &password_hash(password))
        .await
        .expect("create account")
}

/// An account nobody has a password for: a random hash, the way an SSO login
/// creates one (`sso::provision_sso_user`), already verified.
async fn passwordless_account(store: &SqliteRegistryStore, email: &str) -> User {
    let username = format!("jit_{}", Uuid::new_v4().simple());
    let unknown = Uuid::new_v4().to_string();
    let user = store
        .create_user(&username, email, &password_hash(&unknown))
        .await
        .expect("create passwordless account");
    store.mark_user_verified(user.id).await.expect("verify");
    user
}

fn deps<'a>(
    store: &'a SqliteRegistryStore,
    mailer: &'a RecordingMailer,
    sign_in: &'a SignIn,
) -> EmailChangeDeps<'a> {
    EmailChangeDeps {
        store,
        mailer,
        external_sign_in: sign_in,
    }
}

/// The raw token in the most recent confirmation mail sent to `address`.
fn token_mailed_to(mailer: &RecordingMailer, address: &str) -> String {
    let mail = mailer
        .to(address)
        .pop()
        .unwrap_or_else(|| panic!("no mail was sent to {address}"));
    let (_, rest) = mail
        .text_body
        .split_once("confirm-email-change?token=")
        .unwrap_or_else(|| panic!("the mail to {address} carries no link"));
    rest.lines().next().unwrap().to_string()
}

async fn stored_user(store: &SqliteRegistryStore, user: &User) -> User {
    store
        .find_user_by_id(user.id)
        .await
        .unwrap()
        .unwrap_or_else(|| panic!("account {} is gone", user.id))
}

async fn stored_email(store: &SqliteRegistryStore, user: &User) -> String {
    stored_user(store, user).await.email
}

fn assert_refused<T: std::fmt::Debug>(result: ApiResult<T>, expected: &str) {
    match result {
        Err(ApiError::InvalidRequest(message)) => assert!(
            message.contains(expected),
            "expected the message to say {expected:?}, got {message:?}"
        ),
        other => panic!("expected the request to be refused with {expected:?}, got {other:?}"),
    }
}

/// Ask for the change with the account's password; return the token mailed.
async fn request_change(
    store: &SqliteRegistryStore,
    mailer: &RecordingMailer,
    sign_in: &SignIn,
    user: &User,
    new_email: &str,
) -> String {
    let outcome = request(&deps(store, mailer, sign_in), user.id, new_email, PASSWORD)
        .await
        .expect("the request is accepted");
    assert!(outcome.delivered, "the fixture mailer accepts every mail");
    token_mailed_to(mailer, new_email)
}

// ─── the gate: the password ────────────────────────────────────────────────

#[tokio::test]
async fn request_without_a_password_is_refused_and_changes_nothing() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();

    // An absent password is named as such. A blank one is not trimmed into
    // "absent": passwords are compared as written, so it is simply wrong.
    assert_refused(
        request(&deps(&store, &mailer, &sign_in), user.id, NEW, "").await,
        "Current password is required",
    );
    assert_refused(
        request(&deps(&store, &mailer, &sign_in), user.id, NEW, "   ").await,
        "Current password is incorrect",
    );

    assert_eq!(stored_email(&store, &user).await, CURRENT);
    assert!(pending(&store, user.id).await.unwrap().is_none());
    assert!(mailer.sent().is_empty(), "no mail leaves the server");
}

#[tokio::test]
async fn request_with_the_wrong_password_is_refused_and_changes_nothing() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();

    let result = request(&deps(&store, &mailer, &sign_in), user.id, NEW, "not-the-password").await;

    assert_refused(result, "Current password is incorrect");
    assert_eq!(stored_email(&store, &user).await, CURRENT);
    assert!(pending(&store, user.id).await.unwrap().is_none());
    assert!(store.find_email_change_request(user.id).await.unwrap().is_none());
    assert!(store.find_user_by_email(NEW).await.unwrap().is_none());
    assert!(mailer.sent().is_empty(), "no mail leaves the server");
}

#[tokio::test]
async fn a_stolen_session_cannot_move_the_account_by_any_route() {
    // A session is enough to read and to withdraw, and for nothing else.
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);

    assert_refused(request(&fx, user.id, NEW, "wrong").await, "Current password is incorrect");
    assert_refused(resend(&fx, user.id).await, "No pending email change");
    let guess = EmailChangeRequest::generate_token();
    for wrong in ["", "guessed-token", guess.as_str()] {
        assert_refused(confirm(&fx, wrong).await, INVALID_LINK_MESSAGE);
    }

    assert_eq!(stored_email(&store, &user).await, CURRENT);
    assert!(mailer.sent().is_empty());
}

#[tokio::test]
async fn an_unknown_user_is_refused() {
    let store = fixture_store().await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();

    assert_refused(
        request(&deps(&store, &mailer, &sign_in), Uuid::new_v4(), NEW, PASSWORD).await,
        "User not found",
    );
    assert!(mailer.sent().is_empty());
}

// ─── accounts without a password ───────────────────────────────────────────

#[tokio::test]
async fn an_sso_account_is_told_to_change_its_address_at_the_identity_provider() {
    let store = fixture_store().await;
    let user = passwordless_account(&store, "alice@acme.example").await;
    let mailer = RecordingMailer::new(true);
    let sign_in = SignIn {
        social: None,
        sso_domain: Some("acme.example"),
    };
    let fx = deps(&store, &mailer, &sign_in);

    // Whatever an SSO user types, there is no password to match.
    for attempt in ["", "anything", PASSWORD] {
        let message = match request(&fx, user.id, NEW, attempt).await {
            Err(ApiError::InvalidRequest(message)) => message,
            other => panic!("expected a refusal for {attempt:?}, got {other:?}"),
        };
        if attempt.is_empty() {
            assert!(message.contains("Current password is required"), "{message}");
        } else {
            assert!(message.contains("Current password is incorrect"), "{message}");
            assert!(
                message.contains("change the email address with your identity provider"),
                "{message}"
            );
        }
    }

    assert_eq!(stored_email(&store, &user).await, "alice@acme.example");
    assert!(pending(&store, user.id).await.unwrap().is_none());
    assert!(mailer.sent().is_empty(), "no mail leaves the server");
}

#[tokio::test]
async fn a_social_login_account_is_told_which_provider_manages_its_address() {
    let store = fixture_store().await;
    let user = passwordless_account(&store, CURRENT).await;
    let mailer = RecordingMailer::new(true);

    for (provider, expected) in [
        ("github", "with GitHub"),
        ("google", "with Google"),
        // A provider this code has no name for is not echoed back.
        ("acme-idp", "with your identity provider"),
    ] {
        let sign_in = SignIn {
            social: Some(provider),
            sso_domain: None,
        };
        let message = match request(&deps(&store, &mailer, &sign_in), user.id, NEW, PASSWORD).await
        {
            Err(ApiError::InvalidRequest(message)) => message,
            other => panic!("expected a refusal for {provider}, got {other:?}"),
        };
        assert!(message.contains("Current password is incorrect"), "{message}");
        assert!(message.contains(expected), "{message}");
        assert!(!message.contains("acme-idp"), "{message}");
    }

    assert!(pending(&store, user.id).await.unwrap().is_none());
    assert!(mailer.sent().is_empty());
}

#[tokio::test]
async fn a_failed_identity_lookup_still_refuses_the_request() {
    // The lookup only words the message. When it cannot be answered, the
    // plain refusal is used and nothing is let through.
    struct Broken;
    #[async_trait]
    impl ExternalSignIn for Broken {
        async fn social_provider(&self, _: Uuid) -> StoreResult<Option<String>> {
            Err(crate::error::StoreError::Hash("fixture lookup failure".into()))
        }
        async fn sso_domain(&self, _: &str) -> StoreResult<Option<String>> {
            Err(crate::error::StoreError::Hash("fixture lookup failure".into()))
        }
    }

    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let fx = EmailChangeDeps {
        store: &store,
        mailer: &mailer,
        external_sign_in: &Broken,
    };

    let result = request(&fx, user.id, NEW, "wrong").await;

    match result {
        Err(ApiError::InvalidRequest(message)) => {
            assert_eq!(message, "Current password is incorrect.")
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(pending(&store, user.id).await.unwrap().is_none());
}

#[tokio::test]
async fn an_account_with_a_working_password_changes_normally_however_else_it_can_sign_in() {
    // Linking a provider, or sitting in an SSO domain, is not a lockout: the
    // password is the gate, and it opened.
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = SignIn {
        social: Some("github"),
        sso_domain: Some("example.com"),
    };

    let outcome = request(&deps(&store, &mailer, &sign_in), user.id, NEW, PASSWORD)
        .await
        .expect("the password verified");

    assert!(outcome.delivered);
    assert_eq!(outcome.pending.new_email, NEW);
    assert_eq!(mailer.recipients(), vec![NEW.to_string(), CURRENT.to_string()]);
}

// ─── the address asked for ─────────────────────────────────────────────────

#[tokio::test]
async fn an_address_that_is_not_valid_is_refused() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);

    let too_long = format!("{}@example.com", "a".repeat(300));
    for bad in [
        "",
        "   ",
        "not-an-address",
        "@example.com",
        "owner@",
        "owner example@example.com",
        too_long.as_str(),
    ] {
        assert_refused(request(&fx, user.id, bad, PASSWORD).await, "Email address is not valid");
    }

    assert!(pending(&store, user.id).await.unwrap().is_none());
    assert!(mailer.sent().is_empty());
}

#[tokio::test]
async fn asking_for_the_current_address_is_refused() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);

    for same in [CURRENT, "  OWNER@Example.COM "] {
        assert_refused(
            request(&fx, user.id, same, PASSWORD).await,
            "must be different from your current email",
        );
    }

    assert!(pending(&store, user.id).await.unwrap().is_none());
    assert!(mailer.sent().is_empty());
}

#[tokio::test]
async fn an_address_another_account_owns_is_refused() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let _owner = account(&store, NEW, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();

    let result = request(&deps(&store, &mailer, &sign_in), user.id, NEW, PASSWORD).await;

    assert_refused(result, "Email is already in use");
    assert!(pending(&store, user.id).await.unwrap().is_none());
    assert!(mailer.sent().is_empty(), "nobody is told about a refused request");
}

// ─── step 1: the request changes nothing on the account ────────────────────

#[tokio::test]
async fn the_request_leaves_the_account_untouched_and_mails_both_inboxes() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();

    let outcome = request(&deps(&store, &mailer, &sign_in), user.id, NEW, PASSWORD)
        .await
        .expect("the request is accepted");

    // The account still signs in with its current address, as unverified as before.
    let stored = stored_user(&store, &user).await;
    assert_eq!(stored.email, CURRENT);
    assert!(!stored.is_verified);
    assert_eq!(store.find_user_by_email(CURRENT).await.unwrap().unwrap().id, user.id);
    assert!(store.find_user_by_email(NEW).await.unwrap().is_none());

    // The request is pending, for an hour.
    let pending = pending(&store, user.id).await.unwrap().expect("a pending change");
    assert_eq!(pending.new_email, NEW);
    assert_eq!(outcome.pending.new_email, NEW);
    let lifetime = chrono::Duration::hours(EMAIL_CHANGE_TOKEN_TTL_HOURS);
    assert!((pending.expires_at - Utc::now() - lifetime).num_seconds().abs() < 60);
    assert_eq!(outcome.pending.expires_at, pending.expires_at);

    // The new inbox gets the link. The current inbox is warned, without one.
    assert!(outcome.delivered);
    assert_eq!(mailer.recipients(), vec![NEW.to_string(), CURRENT.to_string()]);
    let token = token_mailed_to(&mailer, NEW);
    assert_eq!(token.len(), 43);
    let confirmation = &mailer.to(NEW)[0];
    assert!(confirmation.text_body.contains(&user.username));
    // The new inbox is not told the address the account is leaving.
    assert!(!confirmation.text_body.contains(CURRENT));
    mailer.assert_no_link_mailed_to(CURRENT);
    let notice = &mailer.to(CURRENT)[0];
    assert!(notice.text_body.contains(NEW));
    assert!(notice.text_body.contains("requested"));
}

#[tokio::test]
async fn only_the_hash_of_the_token_is_stored() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    request(&deps(&store, &mailer, &sign_in), user.id, NEW, PASSWORD).await.unwrap();

    let token = token_mailed_to(&mailer, NEW);
    let stored = store.find_email_change_request(user.id).await.unwrap().unwrap();
    assert_eq!(stored.token_hash, EmailChangeRequest::hash_token(&token));
    assert_eq!(stored.token_hash.len(), 64);
    assert!(!stored.token_hash.contains(&token));

    // The hash is what the public lookup accepts. The raw token is not.
    assert!(store.find_email_change_request_by_token(&token).await.unwrap().is_none());
    assert!(store
        .find_email_change_request_by_token(&stored.token_hash)
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn a_new_request_replaces_the_one_before_it() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);

    request(&fx, user.id, NEW, PASSWORD).await.unwrap();
    let superseded = token_mailed_to(&mailer, NEW);
    let outcome = request(&fx, user.id, OTHER_NEW, PASSWORD).await.unwrap();

    assert_eq!(outcome.pending.new_email, OTHER_NEW);
    let pending = pending(&store, user.id).await.unwrap().expect("still pending");
    assert_eq!(pending.new_email, OTHER_NEW);
    // One request per account: the link mailed first is dead already.
    assert_refused(confirm(&fx, &superseded).await, INVALID_LINK_MESSAGE);
    assert_eq!(stored_email(&store, &user).await, CURRENT);
    assert!(!stored_user(&store, &user).await.is_verified);

    // The request that replaced it still completes.
    let live = token_mailed_to(&mailer, OTHER_NEW);
    confirm(&fx, &live).await.expect("the newest link works");
    assert_eq!(stored_email(&store, &user).await, OTHER_NEW);
}

// ─── step 2: the confirmation ──────────────────────────────────────────────

#[tokio::test]
async fn confirming_moves_the_account_marks_it_verified_and_consumes_the_link() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    let token = request_change(&store, &mailer, &sign_in, &user, NEW).await;
    assert!(!stored_user(&store, &user).await.is_verified);

    let confirmed = confirm(&deps(&store, &mailer, &sign_in), &token)
        .await
        .expect("the link is valid");

    // Moved, and the new address is a verified sign-in. Nothing else changed.
    assert_eq!(confirmed.new_email, NEW);
    assert_eq!(confirmed.user.email, CURRENT);
    let moved = stored_user(&store, &user).await;
    assert_eq!(moved.email, NEW);
    assert!(moved.is_verified);
    assert_eq!(moved.username, user.username);
    assert!(store.find_user_by_email(NEW).await.unwrap().is_some());
    assert!(store.find_user_by_email(CURRENT).await.unwrap().is_none());

    // The request is gone, so the link cannot be used again from the store.
    assert!(pending(&store, user.id).await.unwrap().is_none());
    assert!(store.find_email_change_request(user.id).await.unwrap().is_none());

    // The previous inbox is told the account left it, without a token.
    assert_eq!(
        mailer.recipients(),
        vec![NEW.to_string(), CURRENT.to_string(), CURRENT.to_string()]
    );
    mailer.assert_no_link_mailed_to(CURRENT);
    let completed = &mailer.to(CURRENT)[1];
    assert!(completed.text_body.contains(NEW));
    assert!(completed.text_body.contains("was changed to"));
    // The address that was left is not named in the mail to the new one.
    assert!(!mailer.to(NEW)[0].text_body.contains(CURRENT));
}

#[tokio::test]
async fn a_confirmed_link_cannot_be_used_again() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);
    let token = request_change(&store, &mailer, &sign_in, &user, NEW).await;
    confirm(&fx, &token).await.expect("the first use works");

    // Replayed: the account does not move twice and nothing else happens.
    assert_refused(confirm(&fx, &token).await, INVALID_LINK_MESSAGE);
    assert_refused(confirm(&fx, &token).await, INVALID_LINK_MESSAGE);
    assert_eq!(stored_email(&store, &user).await, NEW);
    assert!(stored_user(&store, &user).await.is_verified);
    assert_eq!(
        mailer.recipients(),
        vec![NEW.to_string(), CURRENT.to_string(), CURRENT.to_string()],
        "a replay notifies nobody"
    );
}

#[tokio::test]
async fn a_token_nobody_was_mailed_confirms_nothing() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);
    let token = request_change(&store, &mailer, &sign_in, &user, NEW).await;

    // The real token with its last character changed.
    let last = token.chars().last().unwrap();
    let tampered = format!("{}{}", &token[..token.len() - 1], if last == 'A' { "B" } else { "A" });
    assert_ne!(tampered, token);
    for wrong in [
        "".to_string(),
        "not-a-token".to_string(),
        EmailChangeRequest::generate_token(),
        tampered,
        // The stored hash is not the credential.
        EmailChangeRequest::hash_token(&token),
    ] {
        assert_refused(confirm(&fx, &wrong).await, INVALID_LINK_MESSAGE);
    }

    assert_eq!(stored_email(&store, &user).await, CURRENT);
    assert!(pending(&store, user.id).await.unwrap().is_some());
    // A wrong guess does not burn the real link.
    confirm(&fx, &token).await.expect("the real link still works");
    assert_eq!(stored_email(&store, &user).await, NEW);
}

#[tokio::test]
async fn an_expired_link_confirms_nothing() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);
    let token = request_change(&store, &mailer, &sign_in, &user, NEW).await;

    // Wind the same request past its lifetime, as time passing would.
    let two_hours_ago = Utc::now() - chrono::Duration::hours(2);
    let expired = EmailChangeRequest::new(user.id, NEW, &token, two_hours_ago);
    assert!(!expired.is_live_at(Utc::now()));
    store.set_email_change_request(&expired).await.unwrap();
    assert!(
        pending(&store, user.id).await.unwrap().is_none(),
        "an expired request is not pending"
    );

    assert_refused(confirm(&fx, &token).await, INVALID_LINK_MESSAGE);
    let stored = stored_user(&store, &user).await;
    assert_eq!(stored.email, CURRENT);
    assert!(!stored.is_verified);
    // The dead request is cleaned up rather than left to be found.
    assert!(store.find_email_change_request(user.id).await.unwrap().is_none());
    assert_eq!(mailer.recipients(), vec![NEW.to_string(), CURRENT.to_string()]);
}

#[tokio::test]
async fn an_address_taken_between_the_request_and_the_confirmation_is_refused() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);
    let token = request_change(&store, &mailer, &sign_in, &user, NEW).await;

    // Someone registers the address while the link is in the air.
    let squatter = account(&store, NEW, PASSWORD).await;

    assert_refused(confirm(&fx, &token).await, "now in use by another account");

    // Neither account moved, and the dead request is gone.
    assert_eq!(stored_email(&store, &user).await, CURRENT);
    assert_eq!(stored_email(&store, &squatter).await, NEW);
    assert!(pending(&store, user.id).await.unwrap().is_none());
    assert!(store.find_email_change_request(user.id).await.unwrap().is_none());
    // The new owner of the address was told nothing.
    assert_eq!(mailer.recipients(), vec![NEW.to_string(), CURRENT.to_string()]);
}

#[tokio::test]
async fn a_deleted_accounts_link_confirms_nothing() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);
    let token = request_change(&store, &mailer, &sign_in, &user, NEW).await;

    // Erasure removes the account, and the pending address must go with it.
    store.delete_user_data_cascade(user.id).await.unwrap();
    assert!(store.find_user_by_id(user.id).await.unwrap().is_none());
    assert!(store.find_email_change_request(user.id).await.unwrap().is_none());

    assert_refused(confirm(&fx, &token).await, INVALID_LINK_MESSAGE);
    assert!(store.find_user_by_email(NEW).await.unwrap().is_none());
    assert_eq!(mailer.recipients(), vec![NEW.to_string(), CURRENT.to_string()]);
}

#[tokio::test]
async fn confirming_retires_links_that_were_mailed_to_the_previous_address() {
    // A password-reset or verification link sent to the old address must not
    // outlive it: whoever reads that inbox must not be able to use one.
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);
    let reset_link = store.create_verification_token(user.id).await.unwrap();
    let verification_link = store.create_verification_token(user.id).await.unwrap();
    let token = request_change(&store, &mailer, &sign_in, &user, NEW).await;

    confirm(&fx, &token).await.expect("the link is valid");

    for mailed in [reset_link, verification_link] {
        let stored = store
            .find_verification_token_by_token(&mailed.token)
            .await
            .unwrap()
            .expect("the row is kept");
        assert!(stored.used_at.is_some(), "a link mailed before is retired");
    }
}

// ─── resend and cancel ─────────────────────────────────────────────────────

#[tokio::test]
async fn resending_mails_a_fresh_link_and_retires_the_one_mailed_before() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);
    let first = request_change(&store, &mailer, &sign_in, &user, NEW).await;

    // Most of the lifetime has passed when the user asks for the link again.
    let nearly_expired =
        EmailChangeRequest::new(user.id, NEW, &first, Utc::now() - chrono::Duration::minutes(59));
    store.set_email_change_request(&nearly_expired).await.unwrap();

    let outcome = resend(&fx, user.id).await.expect("resend is accepted");

    let second = token_mailed_to(&mailer, NEW);
    assert_ne!(first, second);
    assert!(outcome.delivered);
    assert_eq!(outcome.pending.new_email, NEW);
    assert!(
        outcome.pending.expires_at > nearly_expired.expires_at,
        "the lifetime starts over"
    );
    // Only the new inbox is mailed again; the current one was already told.
    assert_eq!(mailer.recipients(), vec![NEW.to_string(), CURRENT.to_string(), NEW.to_string()]);
    // The first link is dead. The second one moves the account.
    assert_refused(confirm(&fx, &first).await, INVALID_LINK_MESSAGE);
    assert_eq!(stored_email(&store, &user).await, CURRENT);
    confirm(&fx, &second).await.expect("the fresh link works");
    assert_eq!(stored_email(&store, &user).await, NEW);
}

#[tokio::test]
async fn resending_without_a_pending_change_is_refused() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();

    assert_refused(
        resend(&deps(&store, &mailer, &sign_in), user.id).await,
        "No pending email change",
    );
    assert!(mailer.sent().is_empty());
}

#[tokio::test]
async fn resending_withdraws_a_change_whose_address_was_taken_meanwhile() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);
    let token = request_change(&store, &mailer, &sign_in, &user, NEW).await;
    let _squatter = account(&store, NEW, PASSWORD).await;

    assert_refused(resend(&fx, user.id).await, "now in use by another account");

    assert!(pending(&store, user.id).await.unwrap().is_none());
    assert_refused(confirm(&fx, &token).await, INVALID_LINK_MESSAGE);
    assert_eq!(stored_email(&store, &user).await, CURRENT);
    assert_eq!(
        mailer.to(NEW).len(),
        1,
        "nothing more is mailed to an address someone else owns"
    );
}

#[tokio::test]
async fn cancelling_withdraws_the_change_and_kills_the_link() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);
    let token = request_change(&store, &mailer, &sign_in, &user, NEW).await;

    let (cancelled_for, cancelled) = cancel(&store, user.id).await.unwrap();

    assert_eq!(cancelled_for.id, user.id);
    assert!(cancelled);
    assert!(pending(&store, user.id).await.unwrap().is_none());
    assert_refused(confirm(&fx, &token).await, INVALID_LINK_MESSAGE);
    assert_eq!(stored_email(&store, &user).await, CURRENT);
    assert_refused(resend(&fx, user.id).await, "No pending email change");

    // Cancelling again is harmless and says so. Nobody is mailed about it.
    let (_, again) = cancel(&store, user.id).await.unwrap();
    assert!(!again);
    assert_eq!(mailer.recipients(), vec![NEW.to_string(), CURRENT.to_string()]);
}

// ─── isolation and failure ─────────────────────────────────────────────────

#[tokio::test]
async fn a_pending_change_belongs_to_its_own_account() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let other = account(&store, "other@example.com", PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);
    request(&fx, user.id, NEW, PASSWORD).await.unwrap();

    // Another signed-in account can neither see, resend, nor withdraw it.
    assert!(pending(&store, other.id).await.unwrap().is_none());
    let (_, cancelled) = cancel(&store, other.id).await.unwrap();
    assert!(!cancelled);
    assert_refused(resend(&fx, other.id).await, "No pending email change");
    assert!(pending(&store, user.id).await.unwrap().is_some());
    assert_eq!(stored_email(&store, &other).await, "other@example.com");
}

#[tokio::test]
async fn a_link_for_one_account_cannot_be_confirmed_for_another() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let other = account(&store, "other@example.com", PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);
    let token = request_change(&store, &mailer, &sign_in, &user, NEW).await;

    // The store's confirm step takes the account as an argument. A caller
    // that pairs another account with this token must change nothing.
    let outcome = store
        .confirm_email_change(other.id, &EmailChangeRequest::hash_token(&token), NEW)
        .await
        .unwrap();

    assert_eq!(outcome, EmailChangeOutcome::Stale);
    assert_eq!(stored_email(&store, &other).await, "other@example.com");
    assert_eq!(stored_email(&store, &user).await, CURRENT);
    // The real owner's link still works.
    confirm(&fx, &token).await.expect("the link belongs to its own account");
    assert_eq!(stored_email(&store, &user).await, NEW);
}

#[tokio::test]
async fn a_mail_that_could_not_be_sent_is_reported_and_the_change_can_be_resent() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(true);
    mailer.set_failing(true);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);

    let outcome = request(&fx, user.id, NEW, PASSWORD).await.expect("the request itself is valid");

    // The user is not told to check an inbox that got nothing.
    assert!(!outcome.delivered);
    assert_eq!(outcome.pending.new_email, NEW);
    assert_eq!(stored_email(&store, &user).await, CURRENT);
    assert!(pending(&store, user.id).await.unwrap().is_some());

    // The provider recovers, and the pending change completes from there.
    mailer.set_failing(false);
    let resent = resend(&fx, user.id).await.expect("resend is accepted");
    assert!(resent.delivered);
    let token = token_mailed_to(&mailer, NEW);
    confirm(&fx, &token).await.expect("the link is valid");
    assert_eq!(stored_email(&store, &user).await, NEW);
}

#[tokio::test]
async fn without_an_email_provider_nothing_is_mailed_and_nothing_moves() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;
    let mailer = RecordingMailer::new(false);
    let sign_in = no_external_sign_in();
    let fx = deps(&store, &mailer, &sign_in);

    let outcome = request(&fx, user.id, NEW, PASSWORD).await.expect("the request itself is valid");
    assert!(!outcome.delivered);

    // Resending has nothing to send with either, and says so the same way.
    let resent = resend(&fx, user.id).await.expect("the pending change is still there");
    assert!(!resent.delivered);

    // With no link ever mailed there is no token to confirm with.
    assert_refused(confirm(&fx, &EmailChangeRequest::generate_token()).await, INVALID_LINK_MESSAGE);
    assert!(mailer.sent().is_empty());
    assert_eq!(stored_email(&store, &user).await, CURRENT);
}

#[tokio::test]
async fn nothing_is_pending_for_an_account_that_never_asked() {
    let store = fixture_store().await;
    let user = account(&store, CURRENT, PASSWORD).await;

    assert!(pending(&store, user.id).await.unwrap().is_none());
    assert!(pending(&store, Uuid::new_v4()).await.unwrap().is_none());
}
