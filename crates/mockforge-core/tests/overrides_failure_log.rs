//! A rule that fails on every response is logged once a minute, not once a
//! response (#1972).
//!
//! A test binary of its own: the capture is a thread-local subscriber, and
//! whether an event at a call site reaches any subscriber is decided once for
//! the whole process, by every subscriber registered in it. Alone here, the
//! process has none but this test's.

use mockforge_core::{
    ConditionContext, OverrideMode, OverrideRule, Overrides, PatchOp, SharedOverrides,
};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tracing::{span, Event, Level, Metadata, Subscriber};

/// Counts the `WARN` events that report a rule that was skipped
struct SkippedWarnings(Arc<AtomicUsize>);

struct IsSkipped<'a>(&'a AtomicUsize);

impl tracing::field::Visit for IsSkipped<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" && format!("{value:?}").contains("could not be applied") {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Subscriber for SkippedWarnings {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, event: &Event<'_>) {
        if *event.metadata().level() == Level::WARN {
            event.record(&mut IsSkipped(&self.0));
        }
    }
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

/// A rule that can never apply: it replaces a field the response does not have
fn failing(name: &str) -> OverrideRule {
    OverrideRule {
        name: Some(name.to_string()),
        enabled: true,
        targets: vec!["operation:op".to_string()],
        mode: OverrideMode::Replace,
        patch: vec![PatchOp::Replace {
            path: "/absent".to_string(),
            value: json!(1),
        }],
        when: None,
        post_templating: false,
    }
}

/// Two rules fail on every response, and the rules are still applied around
/// them. Fifty responses make a hundred failures, and two lines at `WARN`:
/// one for each rule. Before the fix they made a hundred, one per failure.
#[test]
fn a_rule_that_fails_on_every_response_is_logged_once_a_minute() {
    let mut rules = vec![failing("first"), failing("second")];
    rules.push(OverrideRule {
        name: None,
        enabled: true,
        targets: vec!["*".to_string()],
        mode: OverrideMode::Replace,
        patch: vec![PatchOp::Add {
            path: "/extra".to_string(),
            value: json!(true),
        }],
        when: None,
        post_templating: false,
    });
    let shared = SharedOverrides::new(Overrides::new(rules).unwrap());
    let warnings = Arc::new(AtomicUsize::new(0));
    let _logging = tracing::subscriber::set_default(SkippedWarnings(Arc::clone(&warnings)));

    for _ in 0..50 {
        let mut body = json!({"other": "original"});
        shared.apply_with_context("op", &[], "/x", &mut body, &ConditionContext::new());
        assert_eq!(body, json!({"other": "original", "extra": true}));
    }
    assert_eq!(warnings.load(Ordering::Relaxed), 2, "one line for each failing rule");
}
