//! Support contact handlers

use axum::{extract::State, http::HeaderMap, Json};
use serde::{Deserialize, Serialize};

use crate::{
    email::{html_escape, EmailMessage, EmailService},
    error::{ApiError, ApiResult},
    middleware::OptionalAuthUser,
    AppState,
};

/// The most the subject of a contact request may hold, in characters.
const SUBJECT_MAX_CHARS: usize = 200;

/// The most the category or the priority may hold, in characters. The form
/// sends one of a few words for each.
const KIND_MAX_CHARS: usize = 40;

/// The most the message of a contact request may hold, in characters. It is
/// put into two emails, and the time a mail library takes over a text grows
/// faster than the text (RUSTSEC-2026-0666).
const MESSAGE_MAX_CHARS: usize = 20_000;

#[derive(Debug, Deserialize)]
pub struct ContactRequest {
    pub subject: String,
    pub category: String, // "technical" | "billing" | "feature" | "bug" | "other"
    pub message: String,
    pub priority: String, // "low" | "normal" | "high" | "urgent"
}

#[derive(Debug, Serialize)]
pub struct ContactResponse {
    pub success: bool,
    pub message: String,
    pub ticket_id: Option<String>, // For future ticket system integration
}

/// Submit a support contact request
/// Can be called by authenticated or anonymous users
pub async fn submit_contact(
    State(state): State<AppState>,
    _headers: HeaderMap,
    OptionalAuthUser(user_id): OptionalAuthUser,
    Json(request): Json<ContactRequest>,
) -> ApiResult<Json<ContactResponse>> {
    // Validate input
    check(&request).map_err(ApiError::InvalidRequest)?;

    // Get user info if authenticated
    let (user_email, username, org_name, plan) = if let Some(user_id) = user_id {
        if let Some(user) = state.store.find_user_by_id(user_id).await? {
            // Try to get org context for plan info
            let orgs = state.store.list_organizations_by_user(user_id).await?;
            let org = orgs.first();

            (
                Some(user.email.clone()),
                Some(user.username.clone()),
                org.map(|o| o.name.clone()),
                org.map(|o| o.plan().to_string()),
            )
        } else {
            (None, None, None, None)
        }
    } else {
        (None, None, None, None)
    };

    // Generate ticket ID (simple format for now)
    let uuid_str = uuid::Uuid::new_v4().to_string();
    let ticket_suffix = uuid_str.split('-').next().unwrap_or(&uuid_str[..8]);
    let ticket_id = format!("SUP-{}", ticket_suffix);

    // Send email to support team
    let email_service = match EmailService::from_env() {
        Ok(svc) => svc,
        Err(e) => {
            tracing::warn!("Failed to create email service: {}", e);
            // Still return success - we don't want to fail the support request
            // just because email isn't configured
            return Ok(Json(ContactResponse {
                success: true,
                message: "Support request received. We'll respond within your plan's SLA."
                    .to_string(),
                ticket_id: Some(ticket_id),
            }));
        }
    };

    let email_msg = support_request_email(
        &ticket_id,
        &request,
        username.as_deref().zip(user_email.as_deref()),
        org_name.as_deref().zip(plan.as_deref()),
        std::env::var("SUPPORT_EMAIL").unwrap_or_else(|_| "support@mockforge.dev".to_string()),
    );

    // Send email (non-blocking)
    let ticket_id_clone = ticket_id.clone();
    let subject_clone = request.subject.clone();
    let user_email_clone = user_email.clone();
    let username_clone = username.clone();
    tokio::spawn(async move {
        if let Err(e) = email_service.send(email_msg).await {
            tracing::warn!("Failed to send support request email: {}", e);
        }

        // Send confirmation email to user if authenticated
        if let (Some(email), Some(name)) = (user_email_clone, username_clone) {
            let confirmation_email = EmailService::generate_support_confirmation(
                &name,
                &email,
                &ticket_id_clone,
                &subject_clone,
            );
            if let Err(e) = email_service.send(confirmation_email).await {
                tracing::warn!("Failed to send support confirmation email: {}", e);
            }
        }
    });

    tracing::info!(
        "Support request submitted: ticket_id={}, category={}, priority={}",
        ticket_id,
        request.category,
        request.priority
    );

    Ok(Json(ContactResponse {
        success: true,
        message: "Support request submitted successfully. We'll respond within your plan's SLA."
            .to_string(),
        ticket_id: Some(ticket_id),
    }))
}

/// The email the support team gets for a contact request.
///
/// What the form was given is put into the HTML body escaped, and into the
/// text body and the subject as it was written. `user` is the name and the
/// email of the signed-in user who sent the request, and `org` the name and
/// the plan of that user's organization.
fn support_request_email(
    ticket_id: &str,
    request: &ContactRequest,
    user: Option<(&str, &str)>,
    org: Option<(&str, &str)>,
    support_email: String,
) -> EmailMessage {
    let (username, user_email) = match user {
        Some((name, email)) => (Some(name), Some(email)),
        None => (None, None),
    };
    let (org_name, plan) = match org {
        Some((name, plan)) => (Some(name), Some(plan)),
        None => (None, None),
    };

    let user_info = if let (Some(email), Some(name)) = (user_email.as_ref(), username.as_ref()) {
        format!("User: {} ({})\n", name, email)
    } else {
        "User: Anonymous\n".to_string()
    };

    let org_info = if let (Some(org), Some(plan_str)) = (org_name.as_ref(), plan.as_ref()) {
        format!("Organization: {} ({})\n", org, plan_str)
    } else {
        String::new()
    };

    let html_body = format!(
        r#"
<!DOCTYPE html>
<html>
<head>
    <meta charset="utf-8">
    <style>
        body {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif; line-height: 1.6; color: #333; max-width: 600px; margin: 0 auto; padding: 20px; }}
        .header {{ background: #667eea; color: white; padding: 20px; border-radius: 8px 8px 0 0; }}
        .content {{ background: #ffffff; padding: 20px; border: 1px solid #e0e0e0; border-top: none; border-radius: 0 0 8px 8px; }}
        .info-box {{ background: #f8f9fa; border-left: 4px solid #667eea; padding: 15px; margin: 15px 0; }}
        .priority {{ display: inline-block; padding: 4px 8px; border-radius: 4px; font-size: 12px; font-weight: bold; }}
        .priority-urgent {{ background: #e74c3c; color: white; }}
        .priority-high {{ background: #f39c12; color: white; }}
        .priority-normal {{ background: #3498db; color: white; }}
        .priority-low {{ background: #95a5a6; color: white; }}
    </style>
</head>
<body>
    <div class="header">
        <h1>Support Request: {}</h1>
        <p>Ticket ID: {}</p>
    </div>
    <div class="content">
        <div class="info-box">
            <p><strong>Category:</strong> {}</p>
            <p><strong>Priority:</strong> <span class="priority priority-{}">{}</span></p>
            <p><strong>{}</strong></p>
            <p><strong>{}</strong></p>
        </div>
        <h2>Message</h2>
        <div style="white-space: pre-wrap; background: #f8f9fa; padding: 15px; border-radius: 4px; margin: 15px 0;">
{}
        </div>
        <p style="font-size: 12px; color: #666; margin-top: 20px;">
            This support request was submitted through the MockForge Cloud support form.
        </p>
    </div>
</body>
</html>
"#,
        html_escape(&request.subject),
        ticket_id,
        html_escape(&request.category),
        html_escape(&request.priority),
        html_escape(&request.priority),
        html_escape(user_info.trim()),
        html_escape(org_info.trim()),
        html_escape(&request.message)
    );

    let text_body = format!(
        r#"
Support Request: {}
Ticket ID: {}

Category: {}
Priority: {}

{}{}
Message:
{}

---
This support request was submitted through the MockForge Cloud support form.
"#,
        request.subject,
        ticket_id,
        request.category,
        request.priority,
        user_info,
        org_info,
        request.message
    );

    EmailMessage {
        to: vec![support_email],
        subject: format!("[{ticket_id}] {}", request.subject),
        html_body,
        text_body,
        ..Default::default()
    }
}

/// What is wrong with a contact request, if anything.
///
/// The request is put into two emails, one of them as HTML, and its category
/// and priority into the log. So no field is without a bound, and the three
/// fields that are one word are one line.
fn check(request: &ContactRequest) -> Result<(), String> {
    if request.subject.trim().is_empty() {
        return Err("Subject is required".to_string());
    }
    if request.message.trim().is_empty() {
        return Err("Message is required".to_string());
    }

    let one_line = |field: &str, value: &str, max: usize| {
        if value.chars().count() > max {
            Err(format!("{field} must be {max} characters or fewer"))
        } else if value.chars().any(char::is_control) {
            Err(format!("{field} must be one line"))
        } else {
            Ok(())
        }
    };
    one_line("Subject", &request.subject, SUBJECT_MAX_CHARS)?;
    one_line("Category", &request.category, KIND_MAX_CHARS)?;
    one_line("Priority", &request.priority, KIND_MAX_CHARS)?;
    if request.message.chars().count() > MESSAGE_MAX_CHARS {
        return Err(format!("Message must be {MESSAGE_MAX_CHARS} characters or fewer"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{check, support_request_email, ContactRequest};

    fn request(subject: &str, category: &str, message: &str, priority: &str) -> ContactRequest {
        ContactRequest {
            subject: subject.to_string(),
            category: category.to_string(),
            message: message.to_string(),
            priority: priority.to_string(),
        }
    }

    #[test]
    fn a_request_within_the_bounds_is_taken() {
        let subject = "é".repeat(super::SUBJECT_MAX_CHARS);
        let message = "é".repeat(super::MESSAGE_MAX_CHARS);
        assert_eq!(check(&request(&subject, "technical", &message, "normal")), Ok(()));
    }

    #[test]
    fn the_empty_fields_are_still_refused_as_before() {
        let empty_subject = check(&request("  ", "technical", "It does not start.", "normal"));
        assert_eq!(empty_subject, Err("Subject is required".to_string()));
        let empty_message = check(&request("It does not start", "technical", " ", "normal"));
        assert_eq!(empty_message, Err("Message is required".to_string()));
    }

    #[test]
    fn a_field_past_its_bound_is_refused() {
        let long = |count| "é".repeat(count + 1);
        let subject = check(&request(&long(super::SUBJECT_MAX_CHARS), "t", "m", "n"));
        assert_eq!(subject, Err("Subject must be 200 characters or fewer".to_string()));
        let category = check(&request("s", &long(super::KIND_MAX_CHARS), "m", "n"));
        assert_eq!(category, Err("Category must be 40 characters or fewer".to_string()));
        let priority = check(&request("s", "t", "m", &long(super::KIND_MAX_CHARS)));
        assert_eq!(priority, Err("Priority must be 40 characters or fewer".to_string()));
        let message = check(&request("s", "t", &long(super::MESSAGE_MAX_CHARS), "n"));
        assert_eq!(message, Err("Message must be 20000 characters or fewer".to_string()));
    }

    #[test]
    fn a_field_that_is_more_than_one_line_is_refused() {
        // A line break in the subject would end up in the subject of the email.
        for subject in ["A question\r\nBcc: someone@example.com", "A\tquestion"] {
            let refused = check(&request(subject, "technical", "m", "normal")).unwrap_err();
            assert_eq!(refused, "Subject must be one line", "{subject:?}");
        }
        let category = check(&request("s", "technical\nanother", "m", "normal")).unwrap_err();
        assert_eq!(category, "Category must be one line");
        let priority = check(&request("s", "technical", "m", "high\nlow")).unwrap_err();
        assert_eq!(priority, "Priority must be one line");

        // A message of several lines is what the form is for.
        assert_eq!(
            check(&request("s", "technical", "First line\r\nSecond line", "normal")),
            Ok(())
        );
    }

    #[test]
    fn what_the_form_was_given_is_escaped_in_the_html_and_kept_in_the_text() {
        let email = support_request_email(
            "SUP-1",
            &request(
                "<b>subject</b>",
                "<i>category</i>",
                "<script>alert(1)</script> & more",
                "\"urgent\"",
            ),
            Some(("Ann <ann@example.com>", "a&b@example.com")),
            Some(("Acme <Ops>", "pro")),
            "support@example.com".to_string(),
        );
        assert_eq!(email.to, vec!["support@example.com".to_string()]);
        assert_eq!(email.subject, "[SUP-1] <b>subject</b>");
        assert!(!email.html_body.contains("<script>"), "{}", email.html_body);
        assert!(email.html_body.contains("&lt;script&gt;alert(1)&lt;/script&gt; &amp; more"));
        assert!(email.html_body.contains("Support Request: &lt;b&gt;subject&lt;/b&gt;"));
        assert!(email
            .html_body
            .contains("<strong>Category:</strong> &lt;i&gt;category&lt;/i&gt;"));
        assert!(email.html_body.contains("priority-&quot;urgent&quot;"));
        assert!(email.html_body.contains("Acme &lt;Ops&gt; (pro)"));
        assert!(email.text_body.contains("<script>alert(1)</script> & more"));
        assert!(email.text_body.contains("Acme <Ops> (pro)"));
    }

    #[test]
    fn a_request_from_a_signed_out_user_says_so() {
        let email = support_request_email(
            "SUP-2",
            &request("s", "technical", "m", "normal"),
            None,
            None,
            "support@example.com".to_string(),
        );
        assert!(email.text_body.contains("User: Anonymous"));
        assert!(!email.text_body.contains("Organization:"));
    }
}
