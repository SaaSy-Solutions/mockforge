//! Email notification service for user communications
//!
//! Supports multiple email providers:
//! - Postmark (via API)
//! - Brevo (via API)
//! - SMTP (direct SMTP sending)

use anyhow::{Context, Result};
use chrono::Datelike;
use lettre::{
    message::{header::ContentType, Mailbox, MultiPart, SinglePart},
    transport::smtp::authentication::Credentials,
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
};
use serde::Serialize;
use std::time::Duration;

/// Email configuration
#[derive(Debug, Clone)]
pub struct EmailConfig {
    pub provider: EmailProvider,
    pub from_email: String,
    pub from_name: String,
    pub api_key: Option<String>,   // For Postmark/Brevo
    pub smtp_host: Option<String>, // For SMTP fallback
    pub smtp_port: Option<u16>,
    pub smtp_username: Option<String>,
    pub smtp_password: Option<String>,
}

/// Email provider type
#[derive(Debug, Clone)]
pub enum EmailProvider {
    Postmark,
    Brevo,
    Smtp,
    Disabled, // For development/testing
}

impl EmailProvider {
    fn from_str(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "postmark" => EmailProvider::Postmark,
            "brevo" | "sendinblue" => EmailProvider::Brevo,
            "smtp" => EmailProvider::Smtp,
            _ => EmailProvider::Disabled,
        }
    }
}

/// Email message.
///
/// `to`/`cc`/`bcc` are vectors so a single message can fan out to
/// multiple recipients (issue #630). The transactional emails the
/// registry sends (welcome, verification, password reset, …) are
/// single-recipient and build a one-element `to`; the incident
/// dispatcher's notification channel can carry several. `cc`/`bcc`
/// default to empty and `reply_to` to `None`, so `..Default::default()`
/// keeps the single-recipient construction sites terse.
#[derive(Debug, Clone, Default)]
pub struct EmailMessage {
    /// Primary recipients. A real send needs at least one.
    pub to: Vec<String>,
    /// Carbon-copy recipients (visible to everyone on the message).
    pub cc: Vec<String>,
    /// Blind-carbon-copy recipients (hidden from other recipients).
    pub bcc: Vec<String>,
    /// Optional `Reply-To` address; replies go here instead of `From`.
    pub reply_to: Option<String>,
    pub subject: String,
    pub html_body: String,
    pub text_body: String,
}

/// Trim each address and drop blanks. Used for `cc`/`bcc` where an empty
/// result is fine (the field is simply omitted from the provider call).
fn clean_addresses(addrs: &[String]) -> Vec<String> {
    addrs
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Trim a single optional address, collapsing a blank/whitespace value to
/// `None`. Used for `reply_to`.
fn clean_optional(addr: Option<&str>) -> Option<String> {
    addr.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// Normalize the `to` list and require at least one usable recipient.
/// A message with no recipient is a caller bug, not something to send
/// silently — every provider rejects an empty `To` anyway.
fn require_recipients(to: &[String]) -> Result<Vec<String>> {
    let cleaned = clean_addresses(to);
    if cleaned.is_empty() {
        anyhow::bail!("email message has no recipient (`to` is empty)");
    }
    Ok(cleaned)
}

/// Email service
pub struct EmailService {
    config: EmailConfig,
    client: reqwest::Client,
}

impl EmailService {
    /// Create a new email service
    ///
    /// # Errors
    /// Returns an error if the HTTP client cannot be created
    pub fn new(config: EmailConfig) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| anyhow::anyhow!("Failed to create HTTP client: {}", e))?;

        Ok(Self { config, client })
    }

    /// Create email service from environment variables
    ///
    /// # Errors
    /// Returns an error if the HTTP client cannot be created
    pub fn from_env() -> Result<Self> {
        let provider = std::env::var("EMAIL_PROVIDER").unwrap_or_else(|_| "disabled".to_string());

        let config = EmailConfig {
            provider: EmailProvider::from_str(&provider),
            from_email: std::env::var("EMAIL_FROM")
                .unwrap_or_else(|_| "noreply@mockforge.dev".to_string()),
            from_name: std::env::var("EMAIL_FROM_NAME").unwrap_or_else(|_| "MockForge".to_string()),
            api_key: std::env::var("EMAIL_API_KEY").ok(),
            smtp_host: std::env::var("SMTP_HOST").ok(),
            smtp_port: std::env::var("SMTP_PORT").ok().and_then(|p| p.parse().ok()),
            smtp_username: std::env::var("SMTP_USERNAME").ok(),
            smtp_password: std::env::var("SMTP_PASSWORD").ok(),
        };

        Self::new(config)
    }

    /// Whether a real provider is configured. Returns false when
    /// `EMAIL_PROVIDER` is unset or set to a value that doesn't map to
    /// a known provider — in that case `send()` no-ops and silently
    /// returns Ok, which is fine for user-onboarding paths (where a
    /// missing welcome email isn't an outage) but surprising for the
    /// incident dispatcher (where the operator believes their alert
    /// went out). Callers that need to surface "not configured" to the
    /// user should check this before calling `send`.
    pub fn is_configured(&self) -> bool {
        !matches!(self.config.provider, EmailProvider::Disabled)
    }

    /// Name of the configured provider, for logging / observability.
    pub fn provider_name(&self) -> &'static str {
        match self.config.provider {
            EmailProvider::Postmark => "postmark",
            EmailProvider::Brevo => "brevo",
            EmailProvider::Smtp => "smtp",
            EmailProvider::Disabled => "disabled",
        }
    }

    /// Send an email
    pub async fn send(&self, message: EmailMessage) -> Result<()> {
        match &self.config.provider {
            EmailProvider::Postmark => self.send_via_postmark(message).await,
            EmailProvider::Brevo => self.send_via_brevo(message).await,
            EmailProvider::Smtp => self.send_via_smtp(message).await,
            EmailProvider::Disabled => {
                tracing::info!(
                    "Email disabled, would send: {} to {}",
                    message.subject,
                    message.to.join(", ")
                );
                Ok(())
            }
        }
    }

    /// Send email via Postmark API
    async fn send_via_postmark(&self, message: EmailMessage) -> Result<()> {
        let api_key = self.config.api_key.as_ref().context("Postmark requires EMAIL_API_KEY")?;

        let to = require_recipients(&message.to)?;
        let cc = clean_addresses(&message.cc);
        let bcc = clean_addresses(&message.bcc);
        let reply_to = clean_optional(message.reply_to.as_deref());

        // Postmark takes To/Cc/Bcc as comma-separated address lists and
        // a single ReplyTo. Empty fields are omitted so we don't send
        // `"Cc": ""` (which Postmark rejects as an invalid address).
        #[derive(Serialize)]
        #[allow(non_snake_case)]
        struct PostmarkRequest {
            From: String,
            To: String,
            #[serde(skip_serializing_if = "String::is_empty")]
            Cc: String,
            #[serde(skip_serializing_if = "String::is_empty")]
            Bcc: String,
            #[serde(skip_serializing_if = "Option::is_none")]
            ReplyTo: Option<String>,
            Subject: String,
            HtmlBody: String,
            TextBody: String,
        }

        let request = PostmarkRequest {
            From: format!("{} <{}>", self.config.from_name, self.config.from_email),
            To: to.join(", "),
            Cc: cc.join(", "),
            Bcc: bcc.join(", "),
            ReplyTo: reply_to,
            Subject: message.subject,
            HtmlBody: message.html_body,
            TextBody: message.text_body,
        };

        let response = self
            .client
            .post("https://api.postmarkapp.com/email")
            .header("X-Postmark-Server-Token", api_key)
            .header("Content-Type", "application/json")
            .json(&request)
            .send()
            .await
            .context("Failed to send email via Postmark")?;

        if !response.status().is_success() {
            let error_text = response.text().await.unwrap_or_default();
            anyhow::bail!("Postmark API error: {}", error_text);
        }

        Ok(())
    }

    /// Send email via Brevo API
    async fn send_via_brevo(&self, message: EmailMessage) -> Result<()> {
        let api_key = self.config.api_key.as_ref().context("Brevo requires EMAIL_API_KEY")?;

        let to = require_recipients(&message.to)?;
        let cc = clean_addresses(&message.cc);
        let bcc = clean_addresses(&message.bcc);
        let reply_to = clean_optional(message.reply_to.as_deref());

        #[derive(Serialize)]
        struct BrevoSender {
            name: String,
            email: String,
        }

        #[derive(Serialize)]
        struct BrevoContact {
            email: String,
        }

        // Brevo wants to/cc/bcc as arrays of `{ "email": ... }` and a
        // single `replyTo` contact. Empty arrays / a missing replyTo are
        // omitted rather than sent empty.
        #[derive(Serialize)]
        #[allow(non_snake_case)]
        struct BrevoRequest {
            sender: BrevoSender,
            to: Vec<BrevoContact>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            cc: Vec<BrevoContact>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            bcc: Vec<BrevoContact>,
            #[serde(skip_serializing_if = "Option::is_none")]
            replyTo: Option<BrevoContact>,
            subject: String,
            htmlContent: String,
            textContent: String,
        }

        let to_contact = |email: String| BrevoContact { email };
        let request = BrevoRequest {
            sender: BrevoSender {
                name: self.config.from_name.clone(),
                email: self.config.from_email.clone(),
            },
            to: to.into_iter().map(to_contact).collect(),
            cc: cc.into_iter().map(to_contact).collect(),
            bcc: bcc.into_iter().map(to_contact).collect(),
            replyTo: reply_to.map(to_contact),
            subject: message.subject,
            htmlContent: message.html_body,
            textContent: message.text_body,
        };

        let response = self
            .client
            .post("https://api.brevo.com/v3/smtp/email")
            .header("api-key", api_key)
            .header("Content-Type", "application/json")
            .json(&request)
            .send()
            .await
            .context("Failed to send email via Brevo")?;

        if !response.status().is_success() {
            let error_text = response.text().await.unwrap_or_default();
            anyhow::bail!("Brevo API error: {}", error_text);
        }

        Ok(())
    }

    /// Send email via SMTP
    async fn send_via_smtp(&self, message: EmailMessage) -> Result<()> {
        let smtp_host = self.config.smtp_host.as_ref().context("SMTP requires SMTP_HOST")?;

        let smtp_port = self.config.smtp_port.unwrap_or(587);

        // Parse from address
        let from_mailbox: Mailbox =
            format!("{} <{}>", self.config.from_name, self.config.from_email)
                .parse()
                .context("Invalid from email address")?;

        let to = require_recipients(&message.to)?;
        let cc = clean_addresses(&message.cc);
        let bcc = clean_addresses(&message.bcc);
        let reply_to = clean_optional(message.reply_to.as_deref());

        // Store for logging before the message is consumed.
        let log_to = to.join(", ");
        let log_subject = message.subject.clone();

        // Attach every recipient. lettre's builder methods are additive,
        // so we fold over each list; a single bad address fails the whole
        // send rather than silently dropping a recipient.
        let mut builder = Message::builder().from(from_mailbox);
        for addr in &to {
            let mbox: Mailbox = addr.parse().context("Invalid recipient (to) email address")?;
            builder = builder.to(mbox);
        }
        for addr in &cc {
            let mbox: Mailbox = addr.parse().context("Invalid cc email address")?;
            builder = builder.cc(mbox);
        }
        for addr in &bcc {
            let mbox: Mailbox = addr.parse().context("Invalid bcc email address")?;
            builder = builder.bcc(mbox);
        }
        if let Some(addr) = &reply_to {
            let mbox: Mailbox = addr.parse().context("Invalid reply-to email address")?;
            builder = builder.reply_to(mbox);
        }

        // Build the email message with both HTML and plain text parts
        let email = builder
            .subject(message.subject)
            .multipart(
                MultiPart::alternative()
                    .singlepart(
                        SinglePart::builder()
                            .header(ContentType::TEXT_PLAIN)
                            .body(message.text_body),
                    )
                    .singlepart(
                        SinglePart::builder()
                            .header(ContentType::TEXT_HTML)
                            .body(message.html_body),
                    ),
            )
            .context("Failed to build email message")?;

        // Build the SMTP transport
        let mailer: AsyncSmtpTransport<Tokio1Executor> = if let (Some(username), Some(password)) =
            (self.config.smtp_username.as_ref(), self.config.smtp_password.as_ref())
        {
            // Authenticated SMTP
            let creds = Credentials::new(username.clone(), password.clone());

            if smtp_port == 465 {
                // SMTPS (implicit TLS)
                AsyncSmtpTransport::<Tokio1Executor>::relay(smtp_host)
                    .context("Failed to create SMTP relay")?
                    .credentials(creds)
                    .port(smtp_port)
                    .build()
            } else {
                // STARTTLS (explicit TLS on port 587 or 25)
                AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(smtp_host)
                    .context("Failed to create SMTP STARTTLS relay")?
                    .credentials(creds)
                    .port(smtp_port)
                    .build()
            }
        } else {
            // Unauthenticated SMTP (for local/dev mail servers)
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(smtp_host)
                .port(smtp_port)
                .build()
        };

        // Send the email
        mailer.send(email).await.context("Failed to send email via SMTP")?;

        tracing::info!("Email sent via SMTP to {} with subject: {}", log_to, log_subject);

        Ok(())
    }

    /// Generate welcome email content
    pub fn generate_welcome_email(username: &str, email: &str) -> EmailMessage {
        let html_body = format!(
            r#"
<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <style>
        body {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif; line-height: 1.6; color: #333; max-width: 600px; margin: 0 auto; padding: 20px; }}
        .header {{ background: linear-gradient(135deg, #667eea 0%, #764ba2 100%); color: white; padding: 40px 20px; text-align: center; border-radius: 8px 8px 0 0; }}
        .content {{ background: #ffffff; padding: 30px; border: 1px solid #e0e0e0; border-top: none; border-radius: 0 0 8px 8px; }}
        .button {{ display: inline-block; padding: 12px 24px; background: #667eea; color: white; text-decoration: none; border-radius: 6px; margin: 20px 0; }}
        .footer {{ text-align: center; color: #666; font-size: 12px; margin-top: 30px; padding-top: 20px; border-top: 1px solid #e0e0e0; }}
    </style>
</head>
<body>
    <div class="header">
        <h1>Welcome to MockForge Cloud! 🎉</h1>
    </div>
    <div class="content">
        <p>Hi {},</p>
        <p>Welcome to MockForge Cloud! We're excited to have you on board.</p>
        <p>MockForge helps you build, test, and deploy API mocks with ease. Here's what you can do:</p>
        <ul>
            <li>🚀 Deploy hosted mocks with shareable URLs</li>
            <li>📦 Browse and install plugins from our marketplace</li>
            <li>📋 Use templates and scenarios to accelerate development</li>
            <li>🤖 Leverage AI-powered mock generation (BYOK on Free tier)</li>
        </ul>
        <p style="text-align: center;">
            <a href="https://app.mockforge.dev" class="button">Get Started</a>
        </p>
        <p>If you have any questions, feel free to reach out to our support team.</p>
        <p>Happy mocking!<br>The MockForge Team</p>
    </div>
    <div class="footer">
        <p>© {} MockForge. All rights reserved.</p>
        <p><a href="https://mockforge.dev/terms">Terms of Service</a> | <a href="https://mockforge.dev/privacy">Privacy Policy</a></p>
    </div>
</body>
</html>
"#,
            username,
            chrono::Utc::now().year()
        );

        let text_body = format!(
            r#"
Welcome to MockForge Cloud!

Hi {},

Welcome to MockForge Cloud! We're excited to have you on board.

MockForge helps you build, test, and deploy API mocks with ease. Here's what you can do:

- Deploy hosted mocks with shareable URLs
- Browse and install plugins from our marketplace
- Use templates and scenarios to accelerate development
- Leverage AI-powered mock generation (BYOK on Free tier)

Get started: https://app.mockforge.dev

If you have any questions, feel free to reach out to our support team.

Happy mocking!
The MockForge Team

© {} MockForge. All rights reserved.
Terms: https://mockforge.dev/terms
Privacy: https://mockforge.dev/privacy
"#,
            username,
            chrono::Utc::now().year()
        );

        EmailMessage {
            to: vec![email.to_string()],
            subject: "Welcome to MockForge Cloud! 🎉".to_string(),
            html_body,
            text_body,
            ..Default::default()
        }
    }

    /// Generate a security-alert email for an account-level event (password
    /// change, 2FA enabled/disabled, etc). Gated by `users.security_alerts`
    /// at the call site.
    pub fn generate_security_alert_email(
        username: &str,
        email: &str,
        headline: &str,
        detail: &str,
    ) -> EmailMessage {
        let year = chrono::Utc::now().year();
        let html_body = format!(
            r#"<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <style>
        body {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Arial, sans-serif; line-height: 1.6; color: #333; max-width: 600px; margin: 0 auto; padding: 20px; }}
        .header {{ background: #dc2626; color: white; padding: 30px 20px; text-align: center; border-radius: 8px 8px 0 0; }}
        .content {{ background: #ffffff; padding: 30px; border: 1px solid #e0e0e0; border-top: none; border-radius: 0 0 8px 8px; }}
        .footer {{ text-align: center; color: #666; font-size: 12px; margin-top: 30px; padding-top: 20px; border-top: 1px solid #e0e0e0; }}
        .detail {{ background: #fef3f2; border-left: 4px solid #dc2626; padding: 12px 16px; margin: 16px 0; }}
    </style>
</head>
<body>
    <div class="header"><h1>🔒 Security Alert</h1></div>
    <div class="content">
        <p>Hi {username},</p>
        <p><strong>{headline}</strong></p>
        <div class="detail">{detail}</div>
        <p>You're receiving this because you have security alerts enabled. You can manage this preference in <a href="https://app.mockforge.dev">your account settings</a>.</p>
        <p>— The MockForge Team</p>
    </div>
    <div class="footer"><p>© {year} MockForge</p></div>
</body>
</html>"#,
        );

        let text_body = format!(
            "Security Alert — {headline}\n\nHi {username},\n\n{detail}\n\nYou're receiving this because you have security alerts enabled. Manage this preference at https://app.mockforge.dev.\n\n— The MockForge Team\n© {year} MockForge\n",
        );

        EmailMessage {
            to: vec![email.to_string()],
            subject: format!("[MockForge] {}", headline),
            html_body,
            text_body,
            ..Default::default()
        }
    }

    /// Generate subscription confirmation email
    pub fn generate_subscription_confirmation(
        username: &str,
        email: &str,
        plan: &str,
        amount: Option<f64>,
        period_end: Option<chrono::DateTime<chrono::Utc>>,
    ) -> EmailMessage {
        let amount_text =
            amount.map(|a| format!("${:.2}", a)).unwrap_or_else(|| "your plan".to_string());

        let period_text = period_end
            .map(|d| format!("Your subscription renews on {}", d.format("%B %d, %Y")))
            .unwrap_or_else(|| "Your subscription is active".to_string());

        let html_body = format!(
            r#"
<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <style>
        body {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif; line-height: 1.6; color: #333; max-width: 600px; margin: 0 auto; padding: 20px; }}
        .header {{ background: linear-gradient(135deg, #667eea 0%, #764ba2 100%); color: white; padding: 40px 20px; text-align: center; border-radius: 8px 8px 0 0; }}
        .content {{ background: #ffffff; padding: 30px; border: 1px solid #e0e0e0; border-top: none; border-radius: 0 0 8px 8px; }}
        .button {{ display: inline-block; padding: 12px 24px; background: #667eea; color: white; text-decoration: none; border-radius: 6px; margin: 20px 0; }}
        .info-box {{ background: #f8f9fa; border-left: 4px solid #667eea; padding: 15px; margin: 20px 0; }}
        .footer {{ text-align: center; color: #666; font-size: 12px; margin-top: 30px; padding-top: 20px; border-top: 1px solid #e0e0e0; }}
    </style>
</head>
<body>
    <div class="header">
        <h1>Subscription Confirmed! ✅</h1>
    </div>
    <div class="content">
        <p>Hi {},</p>
        <p>Your subscription to MockForge Cloud <strong>{}</strong> plan has been confirmed!</p>
        <div class="info-box">
            <p><strong>Plan:</strong> {}</p>
            <p><strong>Amount:</strong> {}</p>
            <p><strong>{}</strong></p>
        </div>
        <p>You now have access to all features included in your plan. Thank you for choosing MockForge!</p>
        <p style="text-align: center;">
            <a href="https://app.mockforge.dev/billing" class="button">Manage Subscription</a>
        </p>
        <p>If you have any questions about your subscription, please contact our support team.</p>
        <p>Best regards,<br>The MockForge Team</p>
    </div>
    <div class="footer">
        <p>© {} MockForge. All rights reserved.</p>
        <p><a href="https://mockforge.dev/terms">Terms of Service</a> | <a href="https://mockforge.dev/privacy">Privacy Policy</a></p>
    </div>
</body>
</html>
"#,
            username,
            plan,
            plan,
            amount_text,
            period_text,
            chrono::Utc::now().year()
        );

        let text_body = format!(
            r#"
Subscription Confirmed!

Hi {},

Your subscription to MockForge Cloud {} plan has been confirmed!

Plan: {}
Amount: {}
{}

You now have access to all features included in your plan. Thank you for choosing MockForge!

Manage your subscription: https://app.mockforge.dev/billing

If you have any questions about your subscription, please contact our support team.

Best regards,
The MockForge Team

© {} MockForge. All rights reserved.
Terms: https://mockforge.dev/terms
Privacy: https://mockforge.dev/privacy
"#,
            username,
            plan,
            plan,
            amount_text,
            period_text,
            chrono::Utc::now().year()
        );

        EmailMessage {
            to: vec![email.to_string()],
            subject: format!("Subscription Confirmed - MockForge Cloud {}", plan),
            html_body,
            text_body,
            ..Default::default()
        }
    }

    /// Generate payment failed email
    pub fn generate_payment_failed(
        username: &str,
        email: &str,
        plan: &str,
        amount: f64,
        retry_date: Option<chrono::DateTime<chrono::Utc>>,
    ) -> EmailMessage {
        let retry_text = retry_date
            .map(|d| format!("We'll automatically retry on {}.", d.format("%B %d, %Y")))
            .unwrap_or_else(|| {
                "Please update your payment method to continue service.".to_string()
            });

        let html_body = format!(
            r#"
<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <style>
        body {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif; line-height: 1.6; color: #333; max-width: 600px; margin: 0 auto; padding: 20px; }}
        .header {{ background: linear-gradient(135deg, #e74c3c 0%, #c0392b 100%); color: white; padding: 40px 20px; text-align: center; border-radius: 8px 8px 0 0; }}
        .content {{ background: #ffffff; padding: 30px; border: 1px solid #e0e0e0; border-top: none; border-radius: 0 0 8px 8px; }}
        .button {{ display: inline-block; padding: 12px 24px; background: #e74c3c; color: white; text-decoration: none; border-radius: 6px; margin: 20px 0; }}
        .warning-box {{ background: #fff3cd; border-left: 4px solid #ffc107; padding: 15px; margin: 20px 0; }}
        .footer {{ text-align: center; color: #666; font-size: 12px; margin-top: 30px; padding-top: 20px; border-top: 1px solid #e0e0e0; }}
    </style>
</head>
<body>
    <div class="header">
        <h1>Payment Failed ⚠️</h1>
    </div>
    <div class="content">
        <p>Hi {},</p>
        <p>We were unable to process your payment for your MockForge Cloud <strong>{}</strong> subscription.</p>
        <div class="warning-box">
            <p><strong>Amount:</strong> ${:.2}</p>
            <p><strong>Plan:</strong> {}</p>
            <p>{}</p>
        </div>
        <p>To avoid service interruption, please update your payment method as soon as possible.</p>
        <p style="text-align: center;">
            <a href="https://app.mockforge.dev/billing" class="button">Update Payment Method</a>
        </p>
        <p>If you continue to experience issues, please contact our support team for assistance.</p>
        <p>Best regards,<br>The MockForge Team</p>
    </div>
    <div class="footer">
        <p>© {} MockForge. All rights reserved.</p>
        <p><a href="https://mockforge.dev/terms">Terms of Service</a> | <a href="https://mockforge.dev/privacy">Privacy Policy</a></p>
    </div>
</body>
</html>
"#,
            username,
            plan,
            amount,
            plan,
            retry_text,
            chrono::Utc::now().year()
        );

        let text_body = format!(
            r#"
Payment Failed

Hi {},

We were unable to process your payment for your MockForge Cloud {} subscription.

Amount: ${:.2}
Plan: {}
{}

To avoid service interruption, please update your payment method as soon as possible.

Update payment method: https://app.mockforge.dev/billing

If you continue to experience issues, please contact our support team for assistance.

Best regards,
The MockForge Team

© {} MockForge. All rights reserved.
Terms: https://mockforge.dev/terms
Privacy: https://mockforge.dev/privacy
"#,
            username,
            plan,
            amount,
            plan,
            retry_text,
            chrono::Utc::now().year()
        );

        EmailMessage {
            to: vec![email.to_string()],
            subject: "Payment Failed - Action Required".to_string(),
            html_body,
            text_body,
            ..Default::default()
        }
    }

    /// Generate subscription canceled email
    pub fn generate_subscription_canceled(
        username: &str,
        email: &str,
        plan: &str,
        access_until: Option<chrono::DateTime<chrono::Utc>>,
    ) -> EmailMessage {
        let access_text = access_until
            .map(|d| {
                format!(
                    "You'll continue to have access to {} features until {}.",
                    plan,
                    d.format("%B %d, %Y")
                )
            })
            .unwrap_or_else(|| format!("Your {} subscription has been canceled.", plan));

        let html_body = format!(
            r#"
<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <style>
        body {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif; line-height: 1.6; color: #333; max-width: 600px; margin: 0 auto; padding: 20px; }}
        .header {{ background: linear-gradient(135deg, #95a5a6 0%, #7f8c8d 100%); color: white; padding: 40px 20px; text-align: center; border-radius: 8px 8px 0 0; }}
        .content {{ background: #ffffff; padding: 30px; border: 1px solid #e0e0e0; border-top: none; border-radius: 0 0 8px 8px; }}
        .button {{ display: inline-block; padding: 12px 24px; background: #667eea; color: white; text-decoration: none; border-radius: 6px; margin: 20px 0; }}
        .info-box {{ background: #f8f9fa; border-left: 4px solid #95a5a6; padding: 15px; margin: 20px 0; }}
        .footer {{ text-align: center; color: #666; font-size: 12px; margin-top: 30px; padding-top: 20px; border-top: 1px solid #e0e0e0; }}
    </style>
</head>
<body>
    <div class="header">
        <h1>Subscription Canceled</h1>
    </div>
    <div class="content">
        <p>Hi {},</p>
        <p>Your MockForge Cloud <strong>{}</strong> subscription has been canceled.</p>
        <div class="info-box">
            <p>{}</p>
        </div>
        <p>We're sorry to see you go! If you change your mind, you can reactivate your subscription at any time.</p>
        <p style="text-align: center;">
            <a href="https://app.mockforge.dev/billing" class="button">Reactivate Subscription</a>
        </p>
        <p>If you have any feedback about your experience, we'd love to hear from you.</p>
        <p>Best regards,<br>The MockForge Team</p>
    </div>
    <div class="footer">
        <p>© {} MockForge. All rights reserved.</p>
        <p><a href="https://mockforge.dev/terms">Terms of Service</a> | <a href="https://mockforge.dev/privacy">Privacy Policy</a></p>
    </div>
</body>
</html>
"#,
            username,
            plan,
            access_text,
            chrono::Utc::now().year()
        );

        let text_body = format!(
            r#"
Subscription Canceled

Hi {},

Your MockForge Cloud {} subscription has been canceled.

{}

We're sorry to see you go! If you change your mind, you can reactivate your subscription at any time.

Reactivate: https://app.mockforge.dev/billing

If you have any feedback about your experience, we'd love to hear from you.

Best regards,
The MockForge Team

© {} MockForge. All rights reserved.
Terms: https://mockforge.dev/terms
Privacy: https://mockforge.dev/privacy
"#,
            username,
            plan,
            access_text,
            chrono::Utc::now().year()
        );

        EmailMessage {
            to: vec![email.to_string()],
            subject: "Subscription Canceled".to_string(),
            html_body,
            text_body,
            ..Default::default()
        }
    }

    /// Generate the reminder sent when Stripe reports a trial ends in about
    /// three days (`customer.subscription.trial_will_end`, #714).
    ///
    /// Trials start without a card and are canceled if none is on file when
    /// they end, so the copy covers both outcomes rather than guessing which
    /// one applies.
    pub fn generate_trial_ending(
        username: &str,
        email: &str,
        plan: &str,
        amount: Option<f64>,
        trial_end: Option<chrono::DateTime<chrono::Utc>>,
    ) -> EmailMessage {
        let when = trial_end
            .map(|d| format!("on {}", d.format("%B %d, %Y")))
            .unwrap_or_else(|| "in a few days".to_string());
        let price = amount
            .map(|a| format!("${:.2} per billing period", a))
            .unwrap_or_else(|| "the plan price".to_string());
        let continue_text = format!(
            "If a payment method is on file, your {plan} plan continues and you'll be charged {price}."
        );
        let cancel_text = "If not, the subscription is canceled when the trial ends and your organization moves to the Free plan.";
        let name = html_escape(username);

        let html_body = format!(
            r#"
<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <style>
        body {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif; line-height: 1.6; color: #333; max-width: 600px; margin: 0 auto; padding: 20px; }}
        .header {{ background: linear-gradient(135deg, #667eea 0%, #764ba2 100%); color: white; padding: 40px 20px; text-align: center; border-radius: 8px 8px 0 0; }}
        .content {{ background: #ffffff; padding: 30px; border: 1px solid #e0e0e0; border-top: none; border-radius: 0 0 8px 8px; }}
        .button {{ display: inline-block; padding: 12px 24px; background: #667eea; color: white; text-decoration: none; border-radius: 6px; margin: 20px 0; }}
        .info-box {{ background: #f8f9fa; border-left: 4px solid #667eea; padding: 15px; margin: 20px 0; }}
        .footer {{ text-align: center; color: #666; font-size: 12px; margin-top: 30px; padding-top: 20px; border-top: 1px solid #e0e0e0; }}
    </style>
</head>
<body>
    <div class="header">
        <h1>Your trial ends soon</h1>
    </div>
    <div class="content">
        <p>Hi {name},</p>
        <p>Your MockForge Cloud <strong>{plan}</strong> trial ends {when}.</p>
        <div class="info-box">
            <p>{continue_text}</p>
            <p>{cancel_text}</p>
        </div>
        <p style="text-align: center;">
            <a href="https://app.mockforge.dev/billing" class="button">Manage Billing</a>
        </p>
        <p>If you have any questions about your subscription, please contact our support team.</p>
        <p>Best regards,<br>The MockForge Team</p>
    </div>
    <div class="footer">
        <p>© {year} MockForge. All rights reserved.</p>
        <p><a href="https://mockforge.dev/terms">Terms of Service</a> | <a href="https://mockforge.dev/privacy">Privacy Policy</a></p>
    </div>
</body>
</html>
"#,
            year = chrono::Utc::now().year()
        );

        let text_body = format!(
            r#"
Your trial ends soon

Hi {username},

Your MockForge Cloud {plan} trial ends {when}.

{continue_text}
{cancel_text}

Manage billing: https://app.mockforge.dev/billing

If you have any questions about your subscription, please contact our support team.

Best regards,
The MockForge Team

© {year} MockForge. All rights reserved.
Terms: https://mockforge.dev/terms
Privacy: https://mockforge.dev/privacy
"#,
            year = chrono::Utc::now().year()
        );

        EmailMessage {
            to: vec![email.to_string()],
            subject: format!("Your MockForge Cloud {plan} trial ends {when}"),
            html_body,
            text_body,
            ..Default::default()
        }
    }

    /// Generate usage-threshold warning email (e.g. crossed 75% or 90% of a
    /// metric limit on the current billing period).
    pub fn generate_usage_threshold_warning(
        username: &str,
        email: &str,
        metric_label: &str,
        plan: &str,
        used_pretty: &str,
        limit_pretty: &str,
        threshold_pct: u16,
    ) -> EmailMessage {
        // At/over 100% the org has entered overage. For request mocks there is
        // no hard cutoff (#748) — the message must inform, not warn of an
        // impending limit that's already been reached.
        let is_over = threshold_pct >= 100;
        let headline = if is_over {
            "Usage Limit Reached"
        } else {
            "Usage Approaching Limit"
        };
        let crossed_html = if is_over {
            format!(
                "Your MockForge Cloud organization has reached <strong>{threshold_pct}%</strong> of its <strong>{metric_label}</strong> allotment for the current billing period."
            )
        } else {
            format!(
                "Your MockForge Cloud organization has crossed <strong>{threshold_pct}%</strong> of its <strong>{metric_label}</strong> limit on the current billing period."
            )
        };
        let crossed_text = if is_over {
            format!(
                "Your MockForge Cloud organization has reached {threshold_pct}% of its {metric_label} allotment for the current billing period."
            )
        } else {
            format!(
                "Your MockForge Cloud organization has crossed {threshold_pct}% of its {metric_label} limit on the current billing period."
            )
        };
        let guidance = if is_over {
            "You've used your full allotment for this period. Upgrade for a higher limit, or contact us if you expect a temporary spike."
        } else {
            "If you continue at the current rate, you may hit your plan limit before the end of the period. Consider upgrading or contacting us if you expect a temporary spike."
        };
        let subject = if is_over {
            format!("MockForge: {} limit reached on {} plan", metric_label, plan)
        } else {
            format!("MockForge: {}% of {} used on {} plan", threshold_pct, metric_label, plan)
        };
        let html_body = format!(
            r#"
<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <style>
        body {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif; line-height: 1.6; color: #333; max-width: 600px; margin: 0 auto; padding: 20px; }}
        .header {{ background: #f59e0b; color: white; padding: 40px 20px; text-align: center; border-radius: 8px 8px 0 0; }}
        .content {{ background: #ffffff; padding: 30px; border: 1px solid #e0e0e0; border-top: none; border-radius: 0 0 8px 8px; }}
        .button {{ display: inline-block; padding: 12px 24px; background: #667eea; color: white; text-decoration: none; border-radius: 6px; margin: 20px 0; }}
        .info-box {{ background: #fff7ed; border-left: 4px solid #f59e0b; padding: 15px; margin: 20px 0; }}
        .footer {{ text-align: center; color: #666; font-size: 12px; margin-top: 30px; padding-top: 20px; border-top: 1px solid #e0e0e0; }}
    </style>
</head>
<body>
    <div class="header">
        <h1>{headline}</h1>
    </div>
    <div class="content">
        <p>Hi {username},</p>
        <p>{crossed_html}</p>
        <div class="info-box">
            <p><strong>Metric:</strong> {metric_label}</p>
            <p><strong>Plan:</strong> {plan}</p>
            <p><strong>Used:</strong> {used_pretty} of {limit_pretty}</p>
        </div>
        <p>{guidance}</p>
        <p style="text-align: center;">
            <a href="https://app.mockforge.dev/usage" class="button">View Usage</a>
        </p>
        <p>You can dismiss this alert from the usage dashboard.</p>
        <p>Best regards,<br>The MockForge Team</p>
    </div>
    <div class="footer">
        <p>© {year} MockForge. All rights reserved.</p>
        <p><a href="https://mockforge.dev/terms">Terms of Service</a> | <a href="https://mockforge.dev/privacy">Privacy Policy</a></p>
    </div>
</body>
</html>
"#,
            headline = headline,
            username = username,
            crossed_html = crossed_html,
            plan = plan,
            metric_label = metric_label,
            used_pretty = used_pretty,
            limit_pretty = limit_pretty,
            guidance = guidance,
            year = chrono::Utc::now().year()
        );

        let text_body = format!(
            r#"
{headline}

Hi {username},

{crossed_text}

Metric: {metric_label}
Plan: {plan}
Used: {used_pretty} of {limit_pretty}

{guidance}

View usage: https://app.mockforge.dev/usage

Best regards,
The MockForge Team

© {year} MockForge. All rights reserved.
"#,
            headline = headline,
            username = username,
            crossed_text = crossed_text,
            plan = plan,
            metric_label = metric_label,
            used_pretty = used_pretty,
            limit_pretty = limit_pretty,
            guidance = guidance,
            year = chrono::Utc::now().year()
        );

        EmailMessage {
            to: vec![email.to_string()],
            subject,
            html_body,
            text_body,
            ..Default::default()
        }
    }

    /// Generate support request confirmation email
    pub fn generate_support_confirmation(
        username: &str,
        email: &str,
        ticket_id: &str,
        subject: &str,
    ) -> EmailMessage {
        let html_body = format!(
            r#"
<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <style>
        body {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif; line-height: 1.6; color: #333; max-width: 600px; margin: 0 auto; padding: 20px; }}
        .header {{ background: linear-gradient(135deg, #667eea 0%, #764ba2 100%); color: white; padding: 40px 20px; text-align: center; border-radius: 8px 8px 0 0; }}
        .content {{ background: #ffffff; padding: 30px; border: 1px solid #e0e0e0; border-top: none; border-radius: 0 0 8px 8px; }}
        .info-box {{ background: #f8f9fa; border-left: 4px solid #667eea; padding: 15px; margin: 20px 0; }}
        .footer {{ text-align: center; color: #666; font-size: 12px; margin-top: 30px; padding-top: 20px; border-top: 1px solid #e0e0e0; }}
    </style>
</head>
<body>
    <div class="header">
        <h1>Support Request Received ✅</h1>
    </div>
    <div class="content">
        <p>Hi {},</p>
        <p>We've received your support request and will respond as soon as possible based on your plan's SLA.</p>
        <div class="info-box">
            <p><strong>Ticket ID:</strong> {}</p>
            <p><strong>Subject:</strong> {}</p>
        </div>
        <p>You can track the status of your request using the ticket ID above. We'll send you updates via email.</p>
        <p>If you need to add more information to this request, please reply to this email or submit a new request with the ticket ID in the subject.</p>
        <p>Thank you for contacting MockForge support!</p>
        <p>Best regards,<br>The MockForge Support Team</p>
    </div>
    <div class="footer">
        <p>© {} MockForge. All rights reserved.</p>
        <p><a href="https://mockforge.dev/terms">Terms of Service</a> | <a href="https://mockforge.dev/privacy">Privacy Policy</a></p>
    </div>
</body>
</html>
"#,
            html_escape(username),
            ticket_id,
            html_escape(subject),
            chrono::Utc::now().year()
        );

        let text_body = format!(
            r#"
Support Request Received

Hi {},

We've received your support request and will respond as soon as possible based on your plan's SLA.

Ticket ID: {}
Subject: {}

You can track the status of your request using the ticket ID above. We'll send you updates via email.

If you need to add more information to this request, please reply to this email or submit a new request with the ticket ID in the subject.

Thank you for contacting MockForge support!

Best regards,
The MockForge Support Team

© {} MockForge. All rights reserved.
Terms: https://mockforge.dev/terms
Privacy: https://mockforge.dev/privacy
"#,
            username,
            ticket_id,
            subject,
            chrono::Utc::now().year()
        );

        EmailMessage {
            to: vec![email.to_string()],
            subject: format!("Support Request Received - {}", ticket_id),
            html_body,
            text_body,
            ..Default::default()
        }
    }

    /// Generate email verification email
    pub fn generate_verification_email(
        username: &str,
        email: &str,
        verification_token: &str,
    ) -> EmailMessage {
        let verification_url = format!(
            "{}/verify-email?token={}",
            std::env::var("APP_BASE_URL")
                .unwrap_or_else(|_| "https://app.mockforge.dev".to_string()),
            verification_token
        );

        let html_body = format!(
            r#"
<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <style>
        body {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif; line-height: 1.6; color: #333; max-width: 600px; margin: 0 auto; padding: 20px; }}
        .header {{ background: linear-gradient(135deg, #667eea 0%, #764ba2 100%); color: white; padding: 40px 20px; text-align: center; border-radius: 8px 8px 0 0; }}
        .content {{ background: #ffffff; padding: 30px; border: 1px solid #e0e0e0; border-top: none; border-radius: 0 0 8px 8px; }}
        .button {{ display: inline-block; padding: 12px 24px; background: #667eea; color: white; text-decoration: none; border-radius: 6px; margin: 20px 0; }}
        .footer {{ text-align: center; color: #666; font-size: 12px; margin-top: 30px; padding-top: 20px; border-top: 1px solid #e0e0e0; }}
        .code {{ background: #f8f9fa; padding: 10px; border-radius: 4px; font-family: monospace; word-break: break-all; }}
    </style>
</head>
<body>
    <div class="header">
        <h1>Verify Your Email Address</h1>
    </div>
    <div class="content">
        <p>Hi {},</p>
        <p>Thank you for signing up for MockForge Cloud! Please verify your email address to complete your registration.</p>
        <p style="text-align: center;">
            <a href="{}" class="button">Verify Email Address</a>
        </p>
        <p>Or copy and paste this link into your browser:</p>
        <div class="code">{}</div>
        <p>This verification link will expire in 24 hours.</p>
        <p>If you didn't create an account with MockForge, you can safely ignore this email.</p>
        <p>Best regards,<br>The MockForge Team</p>
    </div>
    <div class="footer">
        <p>© {} MockForge. All rights reserved.</p>
        <p><a href="https://mockforge.dev/terms">Terms of Service</a> | <a href="https://mockforge.dev/privacy">Privacy Policy</a></p>
    </div>
</body>
</html>
"#,
            username,
            verification_url,
            verification_url,
            chrono::Utc::now().year()
        );

        let text_body = format!(
            r#"
Verify Your Email Address

Hi {},

Thank you for signing up for MockForge Cloud! Please verify your email address to complete your registration.

Click this link to verify your email:
{}

This verification link will expire in 24 hours.

If you didn't create an account with MockForge, you can safely ignore this email.

Best regards,
The MockForge Team

© {} MockForge. All rights reserved.
Terms: https://mockforge.dev/terms
Privacy: https://mockforge.dev/privacy
"#,
            username,
            verification_url,
            chrono::Utc::now().year()
        );

        EmailMessage {
            to: vec![email.to_string()],
            subject: "Verify Your Email Address - MockForge Cloud".to_string(),
            html_body,
            text_body,
            ..Default::default()
        }
    }

    /// Generate API token rotation reminder email
    pub fn generate_token_rotation_reminder(
        username: &str,
        email: &str,
        token_name: &str,
        token_age_days: i64,
        rotation_url: &str,
    ) -> EmailMessage {
        let html_body = format!(
            r#"
<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <style>
        body {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif; line-height: 1.6; color: #333; max-width: 600px; margin: 0 auto; padding: 20px; }}
        .header {{ background: linear-gradient(135deg, #667eea 0%, #764ba2 100%); color: white; padding: 40px 20px; text-align: center; border-radius: 8px 8px 0 0; }}
        .content {{ background: #ffffff; padding: 30px; border: 1px solid #e0e0e0; border-top: none; border-radius: 0 0 8px 8px; }}
        .button {{ display: inline-block; padding: 12px 24px; background: #667eea; color: white; text-decoration: none; border-radius: 6px; margin: 20px 0; }}
        .footer {{ text-align: center; color: #666; font-size: 12px; margin-top: 30px; padding-top: 20px; border-top: 1px solid #e0e0e0; }}
        .warning {{ background: #fff3cd; border-left: 4px solid #ffc107; padding: 15px; margin: 20px 0; }}
    </style>
</head>
<body>
    <div class="header">
        <h1>API Token Rotation Reminder</h1>
    </div>
    <div class="content">
        <p>Hi {},</p>
        <div class="warning">
            <strong>Security Best Practice:</strong> Your API token "<strong>{}</strong>" is {} days old and should be rotated for security.
        </div>
        <p>Regularly rotating API tokens is a security best practice that helps protect your account and data. We recommend rotating tokens every 90 days.</p>
        <p style="text-align: center;">
            <a href="{}" class="button">Rotate Token Now</a>
        </p>
        <p>Or visit your API tokens page to rotate this token manually.</p>
        <p>If you no longer need this token, you can delete it from your settings.</p>
        <p>Best regards,<br>The MockForge Team</p>
    </div>
    <div class="footer">
        <p>© {} MockForge. All rights reserved.</p>
        <p><a href="https://mockforge.dev/terms">Terms of Service</a> | <a href="https://mockforge.dev/privacy">Privacy Policy</a></p>
    </div>
</body>
</html>
"#,
            username,
            token_name,
            token_age_days,
            rotation_url,
            chrono::Utc::now().year()
        );

        let text_body = format!(
            r#"
API Token Rotation Reminder

Hi {},

Security Best Practice: Your API token "{}" is {} days old and should be rotated for security.

Regularly rotating API tokens is a security best practice that helps protect your account and data. We recommend rotating tokens every 90 days.

Rotate your token: {}

Or visit your API tokens page to rotate this token manually.

If you no longer need this token, you can delete it from your settings.

Best regards,
The MockForge Team

© {} MockForge. All rights reserved.
Terms: https://mockforge.dev/terms
Privacy: https://mockforge.dev/privacy
"#,
            username,
            token_name,
            token_age_days,
            rotation_url,
            chrono::Utc::now().year()
        );

        EmailMessage {
            to: vec![email.to_string()],
            subject: format!("Action Required: Rotate Your API Token '{}'", token_name),
            html_body,
            text_body,
            ..Default::default()
        }
    }

    /// Generate password reset email
    pub fn generate_password_reset_email(
        username: &str,
        email: &str,
        reset_token: &str,
    ) -> EmailMessage {
        let reset_url = format!(
            "{}/reset-password?token={}",
            std::env::var("APP_BASE_URL")
                .unwrap_or_else(|_| "https://app.mockforge.dev".to_string()),
            reset_token
        );

        let html_body = format!(
            r#"
<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <style>
        body {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif; line-height: 1.6; color: #333; max-width: 600px; margin: 0 auto; padding: 20px; }}
        .header {{ background: linear-gradient(135deg, #667eea 0%, #764ba2 100%); color: white; padding: 40px 20px; text-align: center; border-radius: 8px 8px 0 0; }}
        .content {{ background: #ffffff; padding: 30px; border: 1px solid #e0e0e0; border-top: none; border-radius: 0 0 8px 8px; }}
        .button {{ display: inline-block; padding: 12px 24px; background: #667eea; color: white; text-decoration: none; border-radius: 6px; margin: 20px 0; }}
        .footer {{ text-align: center; color: #666; font-size: 12px; margin-top: 30px; padding-top: 20px; border-top: 1px solid #e0e0e0; }}
        .warning {{ background: #fff3cd; border-left: 4px solid #ffc107; padding: 15px; margin: 20px 0; }}
        .code {{ background: #f8f9fa; padding: 10px; border-radius: 4px; font-family: monospace; word-break: break-all; }}
    </style>
</head>
<body>
    <div class="header">
        <h1>Reset Your Password</h1>
    </div>
    <div class="content">
        <p>Hi {},</p>
        <p>We received a request to reset your password for your MockForge Cloud account.</p>
        <p style="text-align: center;">
            <a href="{}" class="button">Reset Password</a>
        </p>
        <p>Or copy and paste this link into your browser:</p>
        <div class="code">{}</div>
        <div class="warning">
            <strong>Security Notice:</strong> This password reset link will expire in 1 hour. If you didn't request a password reset, you can safely ignore this email.
        </div>
        <p>If you continue to have problems, please contact our support team.</p>
        <p>Best regards,<br>The MockForge Team</p>
    </div>
    <div class="footer">
        <p>© {} MockForge. All rights reserved.</p>
        <p><a href="https://mockforge.dev/terms">Terms of Service</a> | <a href="https://mockforge.dev/privacy">Privacy Policy</a></p>
    </div>
</body>
</html>
"#,
            username,
            reset_url,
            reset_url,
            chrono::Utc::now().year()
        );

        let text_body = format!(
            r#"
Reset Your Password

Hi {},

We received a request to reset your password for your MockForge Cloud account.

Click this link to reset your password:
{}

This password reset link will expire in 1 hour. If you didn't request a password reset, you can safely ignore this email.

If you continue to have problems, please contact our support team.

Best regards,
The MockForge Team

© {} MockForge. All rights reserved.
Terms: https://mockforge.dev/terms
Privacy: https://mockforge.dev/privacy
"#,
            username,
            reset_url,
            chrono::Utc::now().year()
        );

        EmailMessage {
            to: vec![email.to_string()],
            subject: "Reset Your Password - MockForge Cloud".to_string(),
            html_body,
            text_body,
            ..Default::default()
        }
    }

    /// Confirmation mail for a pending email change (#1904), sent to the NEW
    /// address. It is the only one of the three that carries the token: the
    /// account moves when the link is opened, so it belongs to the inbox that
    /// is about to receive password resets.
    pub fn generate_email_change_confirmation_email(
        username: &str,
        new_email: &str,
        token: &str,
    ) -> EmailMessage {
        let confirmation_url = format!(
            "{}/confirm-email-change?token={}",
            std::env::var("APP_BASE_URL")
                .unwrap_or_else(|_| "https://app.mockforge.dev".to_string()),
            token
        );
        let html = format!(
            r#"<p>Hi {},</p>
        <p>Someone asked to make <strong>{}</strong> the sign-in email of this MockForge Cloud account. Open the link to finish the change.</p>
        <p style="text-align: center;">
            <a href="{}" class="button">Confirm Email Change</a>
        </p>
        <p>Or copy and paste this link into your browser:</p>
        <div class="code">{}</div>
        <p>This link expires in {} and works once.</p>
        <p>If you didn't ask for this, you can safely ignore this email. Nothing changes until the link is opened.</p>"#,
            html_escape(username),
            html_escape(new_email),
            html_escape(&confirmation_url),
            html_escape(&confirmation_url),
            email_change_link_lifetime()
        );
        let text = format!(
            r#"Hi {},

Someone asked to make {} the sign-in email of this MockForge Cloud account. Open the link to finish the change:

{}

This link expires in {} and works once.

If you didn't ask for this, you can safely ignore this email. Nothing changes until the link is opened."#,
            username,
            new_email,
            confirmation_url,
            email_change_link_lifetime()
        );
        email_change_mail(
            new_email,
            "Confirm Your New Email Address - MockForge Cloud",
            "Confirm Your Email Change",
            &html,
            &text,
        )
    }

    /// Notice to the CURRENT address that a change away from it was requested
    /// (#1904). Carries no token: it informs whoever reads this inbox that
    /// someone who knows the account's password is moving the account.
    pub fn generate_email_change_requested_email(
        username: &str,
        current_email: &str,
        new_email: &str,
    ) -> EmailMessage {
        let html = format!(
            r#"<p>Hi {},</p>
        <div class="warning">
            <strong>Security Notice:</strong> A change of your MockForge Cloud account's email address to <strong>{}</strong> was requested.
        </div>
        <p>Your sign-in email is still this address. The change only goes through when the link sent to {} is confirmed.</p>
        <p>If you asked for this, you can ignore this email.</p>
        <p>If you did not, cancel the change under Email address in Account Settings and change your password: whoever asked for it knows your password.</p>"#,
            html_escape(username),
            html_escape(new_email),
            html_escape(new_email)
        );
        let text = format!(
            r#"Hi {},

Security Notice: A change of your MockForge Cloud account's email address to {} was requested.

Your sign-in email is still this address. The change only goes through when the link sent to {} is confirmed.

If you asked for this, you can ignore this email.

If you did not, cancel the change under Email address in Account Settings and change your password: whoever asked for it knows your password."#,
            username, new_email, new_email
        );
        email_change_mail(
            current_email,
            "[MockForge] Email change requested",
            "Email Change Requested",
            &html,
            &text,
        )
    }

    /// Notice to the address the account just left, that the change completed
    /// (#1904). Carries no token. This inbox no longer receives password resets
    /// for the account, so the mail says where they go now.
    pub fn generate_email_change_completed_email(
        username: &str,
        previous_email: &str,
        new_email: &str,
    ) -> EmailMessage {
        let html = format!(
            r#"<p>Hi {},</p>
        <div class="warning">
            <strong>Security Notice:</strong> The email address of your MockForge Cloud account was changed to <strong>{}</strong>.
        </div>
        <p>Sign-in, password resets and security notices now go to that address instead of this one.</p>
        <p>If you made this change, you can ignore this email.</p>
        <p>If you did not, someone with access to your account moved it: contact our support team.</p>"#,
            html_escape(username),
            html_escape(new_email)
        );
        let text = format!(
            r#"Hi {},

Security Notice: The email address of your MockForge Cloud account was changed to {}.

Sign-in, password resets and security notices now go to that address instead of this one.

If you made this change, you can ignore this email.

If you did not, someone with access to your account moved it: contact our support team."#,
            username, new_email
        );
        email_change_mail(
            previous_email,
            "[MockForge] Your email address was changed",
            "Email Address Changed",
            &html,
            &text,
        )
    }

    /// Generate deployment status notification email
    pub fn generate_deployment_status_email(
        username: &str,
        email: &str,
        deployment_name: &str,
        status: &str,
        deployment_url: Option<&str>,
        error_message: Option<&str>,
    ) -> EmailMessage {
        let (header_color, header_text, status_icon) = match status {
            "active" => ("#28a745", "Deployment Successful", "✅"),
            "failed" => ("#dc3545", "Deployment Failed", "❌"),
            "deploying" => ("#007bff", "Deployment In Progress", "⏳"),
            _ => ("#6c757d", "Deployment Status Update", "ℹ️"),
        };

        let deployment_link = deployment_url
            .map(|url| {
                format!(
                    r#"<p style="text-align: center;">
            <a href="{}" class="button">View Deployment</a>
        </p>"#,
                    url
                )
            })
            .unwrap_or_default();

        let error_section = error_message
            .map(|msg| {
                format!(
                    r#"<div class="warning">
            <strong>Error Details:</strong><br>
            <pre style="white-space: pre-wrap; font-size: 12px;">{}</pre>
        </div>"#,
                    msg
                )
            })
            .unwrap_or_default();

        let html_body = format!(
            r#"
<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <style>
        body {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif; line-height: 1.6; color: #333; max-width: 600px; margin: 0 auto; padding: 20px; }}
        .header {{ background: linear-gradient(135deg, {} 0%, {} 100%); color: white; padding: 40px 20px; text-align: center; border-radius: 8px 8px 0 0; }}
        .content {{ background: #ffffff; padding: 30px; border: 1px solid #e0e0e0; border-top: none; border-radius: 0 0 8px 8px; }}
        .button {{ display: inline-block; padding: 12px 24px; background: {}; color: white; text-decoration: none; border-radius: 6px; margin: 20px 0; }}
        .footer {{ text-align: center; color: #666; font-size: 12px; margin-top: 30px; padding-top: 20px; border-top: 1px solid #e0e0e0; }}
        .warning {{ background: #fff3cd; border-left: 4px solid #ffc107; padding: 15px; margin: 20px 0; }}
    </style>
</head>
<body>
    <div class="header">
        <h1>{} {}</h1>
    </div>
    <div class="content">
        <p>Hi {},</p>
        <p>Your hosted mock deployment "<strong>{}</strong>" status has been updated to <strong>{}</strong>.</p>
        {}
        {}
        <p>You can view and manage your deployments in the MockForge Cloud dashboard.</p>
        <p>Best regards,<br>The MockForge Team</p>
    </div>
    <div class="footer">
        <p>© {} MockForge. All rights reserved.</p>
        <p><a href="https://mockforge.dev/terms">Terms of Service</a> | <a href="https://mockforge.dev/privacy">Privacy Policy</a></p>
    </div>
</body>
</html>
"#,
            header_color,
            header_color,
            header_color,
            status_icon,
            header_text,
            username,
            deployment_name,
            status,
            deployment_link,
            error_section,
            chrono::Utc::now().year()
        );

        let text_body = format!(
            r#"
Deployment Status Update

Hi {},

Your hosted mock deployment "{}" status has been updated to {}.

{}

{}

You can view and manage your deployments in the MockForge Cloud dashboard.

Best regards,
The MockForge Team

© {} MockForge. All rights reserved.
Terms: https://mockforge.dev/terms
Privacy: https://mockforge.dev/privacy
"#,
            username,
            deployment_name,
            status,
            deployment_url
                .map(|url| format!("View deployment: {}", url))
                .unwrap_or_default(),
            error_message.map(|msg| format!("Error: {}", msg)).unwrap_or_default(),
            chrono::Utc::now().year()
        );

        EmailMessage {
            to: vec![email.to_string()],
            subject: format!("{} - Deployment '{}' is {}", status_icon, deployment_name, status),
            html_body,
            text_body,
            ..Default::default()
        }
    }
}

/// Escape text interpolated into an HTML email body.
pub(crate) fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// How the email-change mails word the lifetime of their link. Read from the
/// constant the server enforces, so the two cannot drift apart.
fn email_change_link_lifetime() -> String {
    use mockforge_registry_core::models::EMAIL_CHANGE_TOKEN_TTL_HOURS;
    match EMAIL_CHANGE_TOKEN_TTL_HOURS {
        1 => "1 hour".to_string(),
        hours => format!("{hours} hours"),
    }
}

/// Put the body of an email-change mail into the layout the other account
/// mails use. `heading` is one of this module's own literals, and `html` has
/// already been escaped by the caller.
fn email_change_mail(
    to: &str,
    subject: &str,
    heading: &str,
    html: &str,
    text: &str,
) -> EmailMessage {
    let year = chrono::Utc::now().year();
    let html_body = format!(
        r#"<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <style>
        body {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif; line-height: 1.6; color: #333; max-width: 600px; margin: 0 auto; padding: 20px; }}
        .header {{ background: linear-gradient(135deg, #667eea 0%, #764ba2 100%); color: white; padding: 40px 20px; text-align: center; border-radius: 8px 8px 0 0; }}
        .content {{ background: #ffffff; padding: 30px; border: 1px solid #e0e0e0; border-top: none; border-radius: 0 0 8px 8px; }}
        .button {{ display: inline-block; padding: 12px 24px; background: #667eea; color: white; text-decoration: none; border-radius: 6px; margin: 20px 0; }}
        .footer {{ text-align: center; color: #666; font-size: 12px; margin-top: 30px; padding-top: 20px; border-top: 1px solid #e0e0e0; }}
        .warning {{ background: #fff3cd; border-left: 4px solid #ffc107; padding: 15px; margin: 20px 0; }}
        .code {{ background: #f8f9fa; padding: 10px; border-radius: 4px; font-family: monospace; word-break: break-all; }}
    </style>
</head>
<body>
    <div class="header">
        <h1>{heading}</h1>
    </div>
    <div class="content">
        {html}
        <p>Best regards,<br>The MockForge Team</p>
    </div>
    <div class="footer">
        <p>© {year} MockForge. All rights reserved.</p>
        <p><a href="https://mockforge.dev/terms">Terms of Service</a> | <a href="https://mockforge.dev/privacy">Privacy Policy</a></p>
    </div>
</body>
</html>"#
    );
    EmailMessage {
        to: vec![to.to_string()],
        subject: subject.to_string(),
        html_body,
        text_body: format!(
            "\n{text}\n\nBest regards,\nThe MockForge Team\n\n© {year} MockForge. All rights reserved.\nTerms: https://mockforge.dev/terms\nPrivacy: https://mockforge.dev/privacy\n"
        ),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // These three tests change the same process-global URL. Running them in
    // parallel otherwise mixes the default and custom URL assertions.
    static APP_BASE_URL_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn email_message_default_is_empty() {
        let msg = EmailMessage::default();
        assert!(msg.to.is_empty());
        assert!(msg.cc.is_empty());
        assert!(msg.bcc.is_empty());
        assert!(msg.reply_to.is_none());
    }

    #[test]
    fn clean_addresses_trims_and_drops_blanks() {
        let input = vec![
            "  a@example.com ".to_string(),
            "".to_string(),
            "   ".to_string(),
            "b@example.com".to_string(),
        ];
        assert_eq!(clean_addresses(&input), vec!["a@example.com", "b@example.com"]);
    }

    #[test]
    fn clean_optional_collapses_blank_to_none() {
        assert_eq!(
            clean_optional(Some(" reply@example.com ")),
            Some("reply@example.com".to_string())
        );
        assert_eq!(clean_optional(Some("   ")), None);
        assert_eq!(clean_optional(None), None);
    }

    #[test]
    fn require_recipients_errors_on_empty() {
        assert!(require_recipients(&[]).is_err());
        assert!(require_recipients(&["   ".to_string()]).is_err());
        let ok = require_recipients(&[" x@example.com ".to_string()]).unwrap();
        assert_eq!(ok, vec!["x@example.com"]);
    }

    #[tokio::test]
    async fn disabled_provider_accepts_multi_recipient_message() {
        // The Disabled provider no-ops, but it must still handle a
        // multi-recipient / cc / bcc / reply-to message without panicking
        // on the new vector fields.
        let config = EmailConfig {
            provider: EmailProvider::Disabled,
            from_email: "test@example.com".to_string(),
            from_name: "Test".to_string(),
            api_key: None,
            smtp_host: None,
            smtp_port: None,
            smtp_username: None,
            smtp_password: None,
        };
        let service = EmailService::new(config).expect("create service");
        let message = EmailMessage {
            to: vec!["a@example.com".to_string(), "b@example.com".to_string()],
            cc: vec!["c@example.com".to_string()],
            bcc: vec!["d@example.com".to_string()],
            reply_to: Some("reply@example.com".to_string()),
            subject: "Test".to_string(),
            html_body: "<p>Test</p>".to_string(),
            text_body: "Test".to_string(),
        };
        assert!(service.send(message).await.is_ok());
    }

    #[tokio::test]
    async fn smtp_empty_recipients_is_error() {
        // A message with no `to` must fail fast rather than attempting a
        // send with an empty recipient list.
        let config = EmailConfig {
            provider: EmailProvider::Smtp,
            from_email: "test@example.com".to_string(),
            from_name: "Test".to_string(),
            api_key: None,
            smtp_host: Some("localhost".to_string()),
            smtp_port: Some(2525),
            smtp_username: None,
            smtp_password: None,
        };
        let service = EmailService::new(config).expect("create service");
        let message = EmailMessage {
            subject: "x".to_string(),
            ..Default::default()
        };
        let err = service.send(message).await.unwrap_err().to_string();
        assert!(err.contains("no recipient"), "unexpected error: {err}");
    }

    #[test]
    fn test_email_provider_from_str() {
        assert!(matches!(EmailProvider::from_str("postmark"), EmailProvider::Postmark));
        assert!(matches!(EmailProvider::from_str("POSTMARK"), EmailProvider::Postmark));
        assert!(matches!(EmailProvider::from_str("brevo"), EmailProvider::Brevo));
        assert!(matches!(EmailProvider::from_str("sendinblue"), EmailProvider::Brevo));
        assert!(matches!(EmailProvider::from_str("smtp"), EmailProvider::Smtp));
        assert!(matches!(EmailProvider::from_str("disabled"), EmailProvider::Disabled));
        assert!(matches!(EmailProvider::from_str("unknown"), EmailProvider::Disabled));
    }

    #[test]
    fn test_email_service_new() {
        let config = EmailConfig {
            provider: EmailProvider::Disabled,
            from_email: "test@example.com".to_string(),
            from_name: "Test".to_string(),
            api_key: None,
            smtp_host: None,
            smtp_port: None,
            smtp_username: None,
            smtp_password: None,
        };

        let service = EmailService::new(config.clone()).expect("Failed to create email service");
        assert!(matches!(service.config.provider, EmailProvider::Disabled));
        assert_eq!(service.config.from_email, "test@example.com");
        assert_eq!(service.config.from_name, "Test");
    }

    #[tokio::test]
    async fn test_send_email_disabled_provider() {
        let config = EmailConfig {
            provider: EmailProvider::Disabled,
            from_email: "test@example.com".to_string(),
            from_name: "Test".to_string(),
            api_key: None,
            smtp_host: None,
            smtp_port: None,
            smtp_username: None,
            smtp_password: None,
        };

        let service = EmailService::new(config).expect("Failed to create email service");
        let message = EmailMessage {
            to: vec!["recipient@example.com".to_string()],
            subject: "Test".to_string(),
            html_body: "<p>Test</p>".to_string(),
            text_body: "Test".to_string(),
            ..Default::default()
        };

        // Should succeed without error when disabled
        let result = service.send(message).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_send_email_smtp_missing_host() {
        let config = EmailConfig {
            provider: EmailProvider::Smtp,
            from_email: "test@example.com".to_string(),
            from_name: "Test".to_string(),
            api_key: None,
            smtp_host: None, // Missing SMTP host
            smtp_port: Some(587),
            smtp_username: Some("user".to_string()),
            smtp_password: Some("pass".to_string()),
        };

        let service = EmailService::new(config).expect("Failed to create email service");
        let message = EmailMessage {
            to: vec!["recipient@example.com".to_string()],
            subject: "Test".to_string(),
            html_body: "<p>Test</p>".to_string(),
            text_body: "Test".to_string(),
            ..Default::default()
        };

        // Should fail due to missing SMTP host
        let result = service.send(message).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("SMTP requires SMTP_HOST"));
    }

    #[tokio::test]
    async fn test_send_email_smtp_connection_error() {
        // Test that SMTP properly attempts connection (will fail with no server)
        let config = EmailConfig {
            provider: EmailProvider::Smtp,
            from_email: "test@example.com".to_string(),
            from_name: "Test".to_string(),
            api_key: None,
            smtp_host: Some("localhost".to_string()),
            smtp_port: Some(12345), // Non-existent port
            smtp_username: None,
            smtp_password: None,
        };

        let service = EmailService::new(config).expect("Failed to create email service");
        let message = EmailMessage {
            to: vec!["recipient@example.com".to_string()],
            subject: "Test".to_string(),
            html_body: "<p>Test</p>".to_string(),
            text_body: "Test".to_string(),
            ..Default::default()
        };

        // Should fail due to connection error (no SMTP server running)
        let result = service.send(message).await;
        assert!(result.is_err());
        // The error should indicate a connection/send failure
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("Failed to send email via SMTP") || err.contains("connection"),
            "Expected SMTP connection error, got: {}",
            err
        );
    }

    #[tokio::test]
    async fn test_send_email_postmark_missing_api_key() {
        let config = EmailConfig {
            provider: EmailProvider::Postmark,
            from_email: "test@example.com".to_string(),
            from_name: "Test".to_string(),
            api_key: None,
            smtp_host: None,
            smtp_port: None,
            smtp_username: None,
            smtp_password: None,
        };

        let service = EmailService::new(config).expect("Failed to create email service");
        let message = EmailMessage {
            to: vec!["recipient@example.com".to_string()],
            subject: "Test".to_string(),
            html_body: "<p>Test</p>".to_string(),
            text_body: "Test".to_string(),
            ..Default::default()
        };

        // Should fail due to missing API key
        let result = service.send(message).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("requires EMAIL_API_KEY"));
    }

    #[tokio::test]
    async fn test_send_email_brevo_missing_api_key() {
        let config = EmailConfig {
            provider: EmailProvider::Brevo,
            from_email: "test@example.com".to_string(),
            from_name: "Test".to_string(),
            api_key: None,
            smtp_host: None,
            smtp_port: None,
            smtp_username: None,
            smtp_password: None,
        };

        let service = EmailService::new(config).expect("Failed to create email service");
        let message = EmailMessage {
            to: vec!["recipient@example.com".to_string()],
            subject: "Test".to_string(),
            html_body: "<p>Test</p>".to_string(),
            text_body: "Test".to_string(),
            ..Default::default()
        };

        // Should fail due to missing API key
        let result = service.send(message).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("requires EMAIL_API_KEY"));
    }

    #[test]
    fn test_generate_welcome_email() {
        let email = EmailService::generate_welcome_email("testuser", "test@example.com");

        assert_eq!(email.to, vec!["test@example.com".to_string()]);
        assert!(email.subject.contains("Welcome to MockForge Cloud"));
        assert!(email.html_body.contains("testuser"));
        assert!(email.html_body.contains("Welcome to MockForge Cloud"));
        assert!(email.html_body.contains("https://app.mockforge.dev"));
        assert!(email.text_body.contains("testuser"));
        assert!(email.text_body.contains("Welcome to MockForge Cloud"));

        // Check for current year in both HTML and text
        let current_year = chrono::Utc::now().year();
        assert!(email.html_body.contains(&current_year.to_string()));
        assert!(email.text_body.contains(&current_year.to_string()));
    }

    #[test]
    fn test_generate_subscription_confirmation_with_amount() {
        let period_end = chrono::Utc::now() + chrono::Duration::days(30);
        let email = EmailService::generate_subscription_confirmation(
            "testuser",
            "test@example.com",
            "Pro",
            Some(29.99),
            Some(period_end),
        );

        assert_eq!(email.to, vec!["test@example.com".to_string()]);
        assert!(email.subject.contains("Subscription Confirmed"));
        assert!(email.subject.contains("Pro"));
        assert!(email.html_body.contains("testuser"));
        assert!(email.html_body.contains("Pro"));
        assert!(email.html_body.contains("$29.99"));
        assert!(email.html_body.contains("renews on"));
        assert!(email.text_body.contains("testuser"));
        assert!(email.text_body.contains("Pro"));
        assert!(email.text_body.contains("$29.99"));
    }

    #[test]
    fn test_generate_subscription_confirmation_without_amount() {
        let email = EmailService::generate_subscription_confirmation(
            "testuser",
            "test@example.com",
            "Free",
            None,
            None,
        );

        assert_eq!(email.to, vec!["test@example.com".to_string()]);
        assert!(email.subject.contains("Subscription Confirmed"));
        assert!(email.html_body.contains("testuser"));
        assert!(email.html_body.contains("Free"));
        assert!(email.html_body.contains("your plan"));
        assert!(email.html_body.contains("subscription is active"));
    }

    #[test]
    fn test_generate_payment_failed_with_retry() {
        let retry_date = chrono::Utc::now() + chrono::Duration::days(3);
        let email = EmailService::generate_payment_failed(
            "testuser",
            "test@example.com",
            "Pro",
            29.99,
            Some(retry_date),
        );

        assert_eq!(email.to, vec!["test@example.com".to_string()]);
        assert_eq!(email.subject, "Payment Failed - Action Required");
        assert!(email.html_body.contains("testuser"));
        assert!(email.html_body.contains("Pro"));
        assert!(email.html_body.contains("$29.99"));
        assert!(email.html_body.contains("automatically retry"));
        assert!(email.text_body.contains("testuser"));
        assert!(email.text_body.contains("$29.99"));
    }

    #[test]
    fn test_generate_payment_failed_without_retry() {
        let email = EmailService::generate_payment_failed(
            "testuser",
            "test@example.com",
            "Pro",
            29.99,
            None,
        );

        assert_eq!(email.to, vec!["test@example.com".to_string()]);
        assert!(email.html_body.contains("testuser"));
        assert!(email.html_body.contains("$29.99"));
        assert!(email.html_body.contains("update your payment method"));
    }

    #[test]
    fn test_generate_subscription_canceled_with_access() {
        let access_until = chrono::Utc::now() + chrono::Duration::days(15);
        let email = EmailService::generate_subscription_canceled(
            "testuser",
            "test@example.com",
            "Pro",
            Some(access_until),
        );

        assert_eq!(email.to, vec!["test@example.com".to_string()]);
        assert_eq!(email.subject, "Subscription Canceled");
        assert!(email.html_body.contains("testuser"));
        assert!(email.html_body.contains("Pro"));
        assert!(email.html_body.contains("continue to have access"));
        assert!(email.text_body.contains("testuser"));
        assert!(email.text_body.contains("Pro"));
    }

    #[test]
    fn test_generate_subscription_canceled_without_access() {
        let email = EmailService::generate_subscription_canceled(
            "testuser",
            "test@example.com",
            "Pro",
            None,
        );

        assert_eq!(email.to, vec!["test@example.com".to_string()]);
        assert!(email.html_body.contains("testuser"));
        assert!(email.html_body.contains("Pro"));
        assert!(email.html_body.contains("canceled"));
    }

    #[test]
    fn test_generate_trial_ending_with_date_and_amount() {
        use chrono::TimeZone;
        let trial_end = chrono::Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();
        let email = EmailService::generate_trial_ending(
            "testuser",
            "test@example.com",
            "Pro",
            Some(29.0),
            Some(trial_end),
        );

        assert_eq!(email.to, vec!["test@example.com".to_string()]);
        assert_eq!(email.subject, "Your MockForge Cloud Pro trial ends on November 03, 2026");
        for body in [&email.html_body, &email.text_body] {
            assert!(body.contains("testuser"));
            assert!(body.contains("trial ends on November 03, 2026"));
            assert!(body.contains("charged $29.00 per billing period"));
            assert!(body.contains("moves to the Free plan"));
            assert!(body.contains("app.mockforge.dev/billing"));
        }
    }

    #[test]
    fn test_generate_trial_ending_without_date_or_amount() {
        let email =
            EmailService::generate_trial_ending("testuser", "test@example.com", "Team", None, None);

        assert_eq!(email.subject, "Your MockForge Cloud Team trial ends in a few days");
        assert!(email.text_body.contains("charged the plan price"));
    }

    #[test]
    fn test_generate_trial_ending_escapes_username_in_html() {
        let email = EmailService::generate_trial_ending(
            "<a href=\"https://evil.example\">x</a>",
            "test@example.com",
            "Pro",
            None,
            None,
        );

        assert!(!email.html_body.contains("<a href=\"https://evil.example\">"));
        assert!(email.html_body.contains("&lt;a href=&quot;https://evil.example&quot;&gt;"));
    }

    #[test]
    fn test_generate_support_confirmation() {
        let email = EmailService::generate_support_confirmation(
            "testuser",
            "test@example.com",
            "TICKET-12345",
            "Help with API integration",
        );

        assert_eq!(email.to, vec!["test@example.com".to_string()]);
        assert!(email.subject.contains("Support Request Received"));
        assert!(email.subject.contains("TICKET-12345"));
        assert!(email.html_body.contains("testuser"));
        assert!(email.html_body.contains("TICKET-12345"));
        assert!(email.html_body.contains("Help with API integration"));
        assert!(email.text_body.contains("testuser"));
        assert!(email.text_body.contains("TICKET-12345"));
        assert!(email.text_body.contains("Help with API integration"));
    }

    #[test]
    fn test_generate_verification_email() {
        let _guard = APP_BASE_URL_TEST_LOCK.lock().unwrap();
        std::env::set_var("APP_BASE_URL", "https://test.mockforge.dev");

        let email = EmailService::generate_verification_email(
            "testuser",
            "test@example.com",
            "abc123token",
        );

        assert_eq!(email.to, vec!["test@example.com".to_string()]);
        assert!(email.subject.contains("Verify Your Email Address"));
        assert!(email.html_body.contains("testuser"));
        assert!(email
            .html_body
            .contains("https://test.mockforge.dev/verify-email?token=abc123token"));
        assert!(email.html_body.contains("24 hours"));
        assert!(email.text_body.contains("testuser"));
        assert!(email
            .text_body
            .contains("https://test.mockforge.dev/verify-email?token=abc123token"));

        std::env::remove_var("APP_BASE_URL");
    }

    #[test]
    fn test_generate_verification_email_default_url() {
        let _guard = APP_BASE_URL_TEST_LOCK.lock().unwrap();
        std::env::remove_var("APP_BASE_URL");

        let email = EmailService::generate_verification_email(
            "testuser",
            "test@example.com",
            "abc123token",
        );

        assert!(email
            .html_body
            .contains("https://app.mockforge.dev/verify-email?token=abc123token"));
    }

    #[test]
    fn test_generate_token_rotation_reminder() {
        let email = EmailService::generate_token_rotation_reminder(
            "testuser",
            "test@example.com",
            "Production API Key",
            120,
            "https://app.mockforge.dev/tokens/rotate/123",
        );

        assert_eq!(email.to, vec!["test@example.com".to_string()]);
        assert!(email.subject.contains("Action Required"));
        assert!(email.subject.contains("Production API Key"));
        assert!(email.html_body.contains("testuser"));
        assert!(email.html_body.contains("Production API Key"));
        assert!(email.html_body.contains("120 days"));
        assert!(email.html_body.contains("https://app.mockforge.dev/tokens/rotate/123"));
        assert!(email.text_body.contains("120 days"));
        assert!(email.text_body.contains("Production API Key"));
    }

    #[test]
    fn test_generate_password_reset_email() {
        let _guard = APP_BASE_URL_TEST_LOCK.lock().unwrap();
        std::env::set_var("APP_BASE_URL", "https://test.mockforge.dev");

        let email = EmailService::generate_password_reset_email(
            "testuser",
            "test@example.com",
            "reset123token",
        );

        assert_eq!(email.to, vec!["test@example.com".to_string()]);
        assert!(email.subject.contains("Reset Your Password"));
        assert!(email.html_body.contains("testuser"));
        assert!(email
            .html_body
            .contains("https://test.mockforge.dev/reset-password?token=reset123token"));
        assert!(email.html_body.contains("1 hour"));
        assert!(email.text_body.contains("testuser"));
        assert!(email
            .text_body
            .contains("https://test.mockforge.dev/reset-password?token=reset123token"));

        std::env::remove_var("APP_BASE_URL");
    }

    #[test]
    fn test_generate_email_change_confirmation_email() {
        let _guard = APP_BASE_URL_TEST_LOCK.lock().unwrap();
        std::env::set_var("APP_BASE_URL", "https://test.mockforge.dev");

        let email = EmailService::generate_email_change_confirmation_email(
            "testuser",
            "new@example.com",
            "change123token",
        );

        std::env::remove_var("APP_BASE_URL");

        let lifetime = email_change_link_lifetime();
        assert_eq!(email.to, vec!["new@example.com".to_string()]);
        assert!(email.subject.contains("Confirm Your New Email Address"));
        for body in [&email.html_body, &email.text_body] {
            assert!(body.contains("testuser"));
            assert!(body
                .contains("https://test.mockforge.dev/confirm-email-change?token=change123token"));
            assert!(body.contains(&format!("expires in {lifetime}")), "{body}");
            assert!(body.contains("works once"));
            assert!(body.contains("new@example.com"));
        }
        // The button and the copyable link are the same link.
        assert!(email.html_body.contains("<a href=\"https://test.mockforge.dev/confirm-email-change?token=change123token\" class=\"button\">"));
    }

    #[test]
    fn test_email_change_confirmation_email_default_url() {
        let _guard = APP_BASE_URL_TEST_LOCK.lock().unwrap();
        std::env::remove_var("APP_BASE_URL");

        let email = EmailService::generate_email_change_confirmation_email(
            "testuser",
            "new@example.com",
            "change123token",
        );

        assert!(email
            .html_body
            .contains("https://app.mockforge.dev/confirm-email-change?token=change123token"));
    }

    #[test]
    fn test_email_change_notices_go_to_the_old_inbox_and_carry_no_token() {
        let requested = EmailService::generate_email_change_requested_email(
            "testuser",
            "old@example.com",
            "new@example.com",
        );
        let completed = EmailService::generate_email_change_completed_email(
            "testuser",
            "old@example.com",
            "new@example.com",
        );

        assert!(requested.subject.contains("requested"));
        assert!(completed.subject.contains("changed"));
        for email in [&requested, &completed] {
            assert_eq!(email.to, vec!["old@example.com".to_string()]);
            assert!(email.cc.is_empty() && email.bcc.is_empty());
            for body in [&email.html_body, &email.text_body] {
                assert!(body.contains("testuser"));
                assert!(body.contains("new@example.com"));
                // Nothing in this inbox can complete the change.
                assert!(!body.contains("token"), "{body}");
                assert!(!body.contains("confirm-email-change"), "{body}");
                assert!(!body.contains("class=\"button\""), "{body}");
            }
        }
        // The two notices say different things: one can still be stopped.
        assert!(requested.text_body.contains("cancel the change"));
        assert!(completed.text_body.contains("was changed to"));
        assert_ne!(requested.text_body, completed.text_body);
    }

    #[test]
    fn test_email_change_mails_escape_what_they_were_given() {
        let name = "<a href=\"https://evil.example\">x</a>";
        let address = "b\"onmouseover=\"alert(1)@example.com";

        let confirmation =
            EmailService::generate_email_change_confirmation_email(name, address, "tok");
        let requested =
            EmailService::generate_email_change_requested_email(name, "old@example.com", address);
        let completed =
            EmailService::generate_email_change_completed_email(name, "old@example.com", address);

        for email in [&confirmation, &requested, &completed] {
            let html = &email.html_body;
            assert!(!html.contains("<a href=\"https://evil.example\">"), "{html}");
            assert!(!html.contains("\"onmouseover=\""), "{html}");
            assert!(html.contains("&lt;a href=&quot;https://evil.example&quot;&gt;"));
            assert!(html.contains("b&quot;onmouseover=&quot;alert(1)@example.com"));
            // The text bodies keep what was written.
            assert!(email.text_body.contains(name));
        }
        // A recipient is an address, not markup: it is not escaped.
        assert_eq!(confirmation.to, vec![address.to_string()]);
        // The notices go to the address the account is leaving, not to the
        // one that was asked for.
        assert_eq!(requested.to, vec!["old@example.com".to_string()]);
        assert_eq!(completed.to, vec!["old@example.com".to_string()]);
        // The link itself is untouched: the token has to survive the mail.
        assert!(confirmation.html_body.contains("/confirm-email-change?token=tok"));
    }

    #[test]
    fn test_generate_deployment_status_email_active() {
        let email = EmailService::generate_deployment_status_email(
            "testuser",
            "test@example.com",
            "my-api-mock",
            "active",
            Some("https://my-api-mock.mockforge.app"),
            None,
        );

        assert_eq!(email.to, vec!["test@example.com".to_string()]);
        assert!(email.subject.contains("✅"));
        assert!(email.subject.contains("my-api-mock"));
        assert!(email.subject.contains("active"));
        assert!(email.html_body.contains("testuser"));
        assert!(email.html_body.contains("my-api-mock"));
        assert!(email.html_body.contains("active"));
        assert!(email.html_body.contains("https://my-api-mock.mockforge.app"));
        assert!(!email.html_body.contains("Error Details"));
    }

    #[test]
    fn test_generate_deployment_status_email_failed() {
        let email = EmailService::generate_deployment_status_email(
            "testuser",
            "test@example.com",
            "my-api-mock",
            "failed",
            None,
            Some("Build failed: missing dependency"),
        );

        assert_eq!(email.to, vec!["test@example.com".to_string()]);
        assert!(email.subject.contains("❌"));
        assert!(email.subject.contains("my-api-mock"));
        assert!(email.subject.contains("failed"));
        assert!(email.html_body.contains("testuser"));
        assert!(email.html_body.contains("my-api-mock"));
        assert!(email.html_body.contains("failed"));
        assert!(email.html_body.contains("Error Details"));
        assert!(email.html_body.contains("Build failed: missing dependency"));
        assert!(email.text_body.contains("Build failed: missing dependency"));
    }

    #[test]
    fn test_generate_deployment_status_email_deploying() {
        let email = EmailService::generate_deployment_status_email(
            "testuser",
            "test@example.com",
            "my-api-mock",
            "deploying",
            Some("https://my-api-mock.mockforge.app"),
            None,
        );

        assert!(email.subject.contains("⏳"));
        assert!(email.subject.contains("deploying"));
        assert!(email.html_body.contains("my-api-mock"));
        assert!(email.html_body.contains("deploying"));
    }

    #[test]
    fn test_email_message_clone() {
        let message = EmailMessage {
            to: vec!["test@example.com".to_string()],
            subject: "Test".to_string(),
            html_body: "<p>Test</p>".to_string(),
            text_body: "Test".to_string(),
            ..Default::default()
        };

        let cloned = message.clone();
        assert_eq!(message.to, cloned.to);
        assert_eq!(message.subject, cloned.subject);
        assert_eq!(message.html_body, cloned.html_body);
        assert_eq!(message.text_body, cloned.text_body);
    }

    #[test]
    fn test_email_config_clone() {
        let config = EmailConfig {
            provider: EmailProvider::Postmark,
            from_email: "test@example.com".to_string(),
            from_name: "Test".to_string(),
            api_key: Some("key123".to_string()),
            smtp_host: Some("localhost".to_string()),
            smtp_port: Some(587),
            smtp_username: Some("user".to_string()),
            smtp_password: Some("pass".to_string()),
        };

        let cloned = config.clone();
        assert_eq!(config.from_email, cloned.from_email);
        assert_eq!(config.from_name, cloned.from_name);
        assert_eq!(config.api_key, cloned.api_key);
        assert_eq!(config.smtp_host, cloned.smtp_host);
    }

    #[test]
    fn test_email_templates_contain_required_links() {
        // Verify all email templates contain necessary links
        let welcome = EmailService::generate_welcome_email("user", "test@example.com");
        assert!(welcome.html_body.contains("mockforge.dev/terms"));
        assert!(welcome.html_body.contains("mockforge.dev/privacy"));
        assert!(welcome.text_body.contains("mockforge.dev/terms"));
        assert!(welcome.text_body.contains("mockforge.dev/privacy"));

        let subscription = EmailService::generate_subscription_confirmation(
            "user",
            "test@example.com",
            "Pro",
            Some(29.99),
            None,
        );
        assert!(subscription.html_body.contains("app.mockforge.dev/billing"));

        let payment_failed =
            EmailService::generate_payment_failed("user", "test@example.com", "Pro", 29.99, None);
        assert!(payment_failed.html_body.contains("app.mockforge.dev/billing"));

        let canceled =
            EmailService::generate_subscription_canceled("user", "test@example.com", "Pro", None);
        assert!(canceled.html_body.contains("app.mockforge.dev/billing"));
    }

    #[test]
    fn test_email_subject_lines() {
        // Verify subject lines are appropriate
        let welcome = EmailService::generate_welcome_email("user", "test@example.com");
        assert!(welcome.subject.len() < 100); // Reasonable length
        assert!(welcome.subject.contains("MockForge"));

        let verification =
            EmailService::generate_verification_email("user", "test@example.com", "token");
        assert!(verification.subject.contains("Verify"));

        let reset =
            EmailService::generate_password_reset_email("user", "test@example.com", "token");
        assert!(reset.subject.contains("Reset"));

        let support =
            EmailService::generate_support_confirmation("user", "test@example.com", "123", "Help");
        assert!(support.subject.contains("123"));
    }
}
