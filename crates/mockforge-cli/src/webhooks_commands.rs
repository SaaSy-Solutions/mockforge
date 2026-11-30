//! `mockforge webhooks`: the judge of what became of the webhooks the mock
//! sent as a provider.
//!
//! `serve --webhooks FILE --webhook-log FILE` has the mock play the provider
//! of the file and write every sending down. `webhooks judge` reads that log
//! against the file, and with `--exchanges` the mock's exchange log of the
//! same run, and says of each event whether the application took it, and
//! whether it made the request the file names in time. A verdict is by what
//! reached the application and what reached the mock, as every verdict is,
//! and what became of an event is held to what the file expects of it: to be
//! taken, or, for an event the file has sent as a forger would, to be refused.
//! The judgement is text, one JSON document, JUnit XML for a test report, or
//! SARIF for GitHub's Security tab: a pipeline can be gated on a run.

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand, ValueEnum};
use mockforge_contracts::range::exchange::read_exchanges;
use mockforge_contracts::range::path_matches;
use mockforge_contracts::webhooks::{
    formats, judge, read_deliveries, starter, Expect, Judgement, Signing, Webhooks,
};

use crate::range_mock::read_file;

/// Every event was taken, and every request the file names came in time.
const EXIT_OK: i32 = 0;
/// An event did not end as the file expects, or a request the file names
/// did not come in time.
const EXIT_NOT_TAKEN: i32 = 1;
/// A file cannot be read, or is not one this version reads.
const EXIT_NOT_RUN: i32 = 2;

/// `mockforge webhooks`.
#[derive(Args, Debug)]
pub(crate) struct WebhooksArgs {
    #[command(subcommand)]
    pub command: WebhooksCommand,
}

#[derive(Subcommand, Debug)]
pub(crate) enum WebhooksCommand {
    /// Judge what became of the webhooks the mock sent: a delivery log
    /// against the file it was written for, and an exchange log beside it
    Judge(JudgeArgs),
    /// Check a file of webhooks before a run: each event can be sent as
    /// the file says, and every operation `on.when` and `reacts` names is
    /// one the API declares where `--spec` is given
    Check(CheckArgs),
    /// Begin with a file for a provider: two events whose bodies are the
    /// provider's documented examples
    Write(WriteArgs),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Format {
    /// Text a person reads
    Text,
    /// One JSON document
    Json,
}

/// The forms a judgement is given in. The two for other tools are the
/// document alone on the standard output: what the judge came to is said on
/// the error stream, so that a pipeline reads the one and shows the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum JudgeFormat {
    /// Text a person reads
    Text,
    /// One JSON document
    Json,
    /// JUnit XML, which a test report shows: a case for each event of the file
    Junit,
    /// SARIF 2.1.0, which GitHub's Security tab shows: a result for each event
    /// that did not end as the file expects
    Sarif,
}

/// `webhooks judge`.
#[derive(Args, Debug)]
pub(crate) struct JudgeArgs {
    /// The file of webhooks the delivery log was written for
    #[arg(long, value_name = "FILE")]
    pub webhooks: PathBuf,
    /// What `serve --webhook-log` wrote
    #[arg(long, value_name = "FILE")]
    pub deliveries: PathBuf,
    /// What `serve --exchange-log` wrote in the same run. With it the judge
    /// says whether the application made the request each event names
    #[arg(long, value_name = "FILE")]
    pub exchanges: Option<PathBuf>,
    /// The form of the judgement
    #[arg(long, value_enum, default_value = "text")]
    pub format: JudgeFormat,
}

pub(crate) fn handle_webhooks_command(args: WebhooksArgs) -> mockforge_core::Result<()> {
    let code = match args.command {
        WebhooksCommand::Judge(args) => judge_command(args),
        WebhooksCommand::Check(args) => check_command(args),
        WebhooksCommand::Write(args) => write_command(args),
    };
    match code {
        Ok(EXIT_OK) => Ok(()),
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::exit(EXIT_NOT_RUN);
        }
    }
}

fn judge_command(args: JudgeArgs) -> Result<i32, String> {
    let webhooks_path = args.webhooks.display().to_string();
    let webhooks = Webhooks::from_json(&read_file(&args.webhooks)?, &webhooks_path)
        .map_err(|error| error.to_string())?;
    let deliveries_path = args.deliveries.display().to_string();
    let deliveries = read_deliveries(&read_file(&args.deliveries)?, &deliveries_path)
        .map_err(|error| error.to_string())?;
    if deliveries.is_empty() {
        return Err(format!("{deliveries_path} holds no sending: nothing could be judged"));
    }
    let exchanges = match &args.exchanges {
        Some(path) => Some(
            read_exchanges(&read_file(path)?, &path.display().to_string())
                .map_err(|error| error.to_string())?,
        ),
        None => None,
    };
    let judged = judge(
        &webhooks,
        &deliveries_path,
        &deliveries,
        args.exchanges.as_ref().map(|path| path.display().to_string()).as_deref(),
        exchanges.as_deref(),
    );
    match args.format {
        JudgeFormat::Text => print!("{}", text(&judged)),
        JudgeFormat::Json => println!(
            "{}",
            serde_json::to_string_pretty(&judged).map_err(|error| error.to_string())?
        ),
        JudgeFormat::Junit => {
            println!("{}", formats::junit(&judged));
            eprintln!("{}", last_line(&judged));
        }
        JudgeFormat::Sarif => {
            println!(
                "{}",
                serde_json::to_string_pretty(&formats::sarif(&judged))
                    .map_err(|error| error.to_string())?
            );
            eprintln!("{}", last_line(&judged));
        }
    }
    Ok(if judged.kept() {
        EXIT_OK
    } else {
        EXIT_NOT_TAKEN
    })
}

/// A judgement as text a person reads.
pub(crate) fn text(judged: &Judgement) -> String {
    let mut text = format!("webhooks `{}`", judged.webhooks);
    if !judged.title.is_empty() {
        text.push_str(&format!(": {}", judged.title));
    }
    text.push('\n');
    text.push_str(&match &judged.log {
        Some(log) => format!("deliveries {}, with {log}\n", judged.deliveries),
        None => format!("deliveries {}\n", judged.deliveries),
    });
    text.push_str("events\n");
    for event in &judged.events {
        text.push_str(&format!("  {:<11} {:<26} {}\n", event.outcome.label(), event.id, event.why));
    }
    text.push_str(&last_line(judged));
    text.push('\n');
    text
}

/// The line a judgement ends with: how many events ended as the file
/// expects, and what is said of the rest.
pub(crate) fn last_line(judged: &Judgement) -> String {
    let mut last = format!(
        "{} of {} event(s) ended as the file expects: {} taken",
        judged.as_expected(),
        judged.events.len(),
        judged.taken()
    );
    if judged.refused() > 0 {
        last.push_str(&format!(", {} refused", judged.refused()));
    }
    if judged.named() > 0 {
        if judged.log.is_some() {
            last.push_str(&format!("; reacted: {} of {} named", judged.reacted(), judged.named()));
        } else {
            last.push_str("; no exchange log was given, so nothing is said of a reaction");
        }
    }
    if judged.replays > 0 {
        last.push_str(&format!("; {} replay(s) left out", judged.replays));
    }
    last
}

/// `webhooks check`.
#[derive(Args, Debug)]
pub(crate) struct CheckArgs {
    /// The file of webhooks
    #[arg(long, value_name = "FILE")]
    pub webhooks: PathBuf,
    /// The API the mock is to serve beside the webhooks, as OpenAPI. Every
    /// operation `on.when` and `reacts` names is checked against it
    #[arg(long, value_name = "FILE")]
    pub spec: Option<PathBuf>,
    /// Print one JSON document instead of text
    #[arg(long, value_enum, default_value = "text")]
    pub format: Format,
}

/// What became of one event under [`check_command`], as the JSON document
/// holds it.
#[derive(Clone, Debug, serde::Serialize)]
struct CheckedEvent {
    id: String,
    /// Whether the event's signature holds under the table's own check.
    signed: bool,
    /// How the file has the event signed: the provider's own way, or forged.
    signature: Signing,
    /// What the file expects the application to do with the event.
    expected: Expect,
    /// The header that carries the signature, as the provider writes it.
    header: Option<String>,
    /// Why the provider cannot sign it.
    why: Option<String>,
    /// Whether every operation the event names is declared by the spec:
    /// `None` where no spec was given, the problems where one was.
    declared: Option<Vec<String>>,
}

fn check_command(args: CheckArgs) -> Result<i32, String> {
    let webhooks_path = args.webhooks.display().to_string();
    let webhooks = Webhooks::from_json(&read_file(&args.webhooks)?, &webhooks_path)
        .map_err(|error| error.to_string())?;
    let spec = match &args.spec {
        Some(path) => Some(read_spec(path)?),
        None => None,
    };
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let mut events = Vec::new();
    for event in &webhooks.events {
        let (signed, header, why) =
            match mockforge_contracts::webhooks::signed(&webhooks, event, at) {
                Ok(sending) => {
                    let holds =
                        sending.is_signed_as_the_provider(&webhooks, event, at).unwrap_or(false);
                    (holds, Some(provider_header(&webhooks)), None)
                }
                Err(reason) => (false, Some(provider_header(&webhooks)), Some(reason.to_string())),
            };
        // An event sent with no signature has no header that carries one.
        let header = match event.signature {
            Signing::None => None,
            _ => header,
        };
        let declared = spec.as_ref().map(|spec| {
            let mut problems = Vec::new();
            if let Some(when) = &event.on.when {
                declared_operation(
                    spec,
                    &when.method,
                    &when.path,
                    when.answered,
                    "on.when",
                    &mut problems,
                );
            }
            if let Some(reacts) = &event.reacts {
                declared_operation(
                    spec,
                    &reacts.method,
                    &reacts.path,
                    None,
                    "reacts",
                    &mut problems,
                );
            }
            problems
        });
        events.push(CheckedEvent {
            id: event.id.clone(),
            signed,
            signature: event.signature,
            expected: event.expected(),
            header,
            why,
            declared: declared.clone(),
        });
    }
    // A forged event is sent as the file asks, so it can be sent.
    let good = events
        .iter()
        .filter(|event| {
            (event.signed || event.signature != Signing::AsProvider)
                && event.declared.as_ref().is_none_or(Vec::is_empty)
        })
        .count();
    let document = serde_json::json!({
        "kind": "mockforge-webhooks-check",
        "webhooks": webhooks.id,
        "provider": webhooks.provider,
        "to": webhooks.to,
        // Where the provider signs with a key pair, the key the application
        // checks with.
        "public_key": webhooks.public_key(),
        "spec": args.spec.as_ref().map(|path| path.display().to_string()),
        "events": events,
    });
    match args.format {
        Format::Text => print!("{}", check_text(&webhooks, &events, good)),
        Format::Json => println!(
            "{}",
            serde_json::to_string_pretty(&document).map_err(|error| error.to_string())?
        ),
    }
    Ok(if good == events.len() {
        EXIT_OK
    } else {
        EXIT_NOT_TAKEN
    })
}

/// The name of the header the provider signs with.
fn provider_header(webhooks: &Webhooks) -> String {
    mockforge_contracts::webhook_signatures::Provider::named(&webhooks.provider)
        .map(|provider| provider.header().to_string())
        .unwrap_or_default()
}

/// Whether the spec declares `method path`, answering `status` where one is
/// waited for; a problem is written for each way it does not.
fn declared_operation(
    spec: &serde_json::Value,
    method: &str,
    path: &str,
    status: Option<u16>,
    what: &str,
    problems: &mut Vec<String>,
) {
    let said = method.to_ascii_uppercase();
    let method = method.to_ascii_lowercase();
    // A path the spec declares with a parameter, `/v1/events/{id}`, is the
    // operation of every path it stands for.
    let Some((_, operation_of)) =
        spec.get("paths").and_then(serde_json::Value::as_object).and_then(|paths| {
            paths
                .iter()
                .find(|(declared, _)| declared.as_str() == path || path_matches(declared, path))
        })
    else {
        problems.push(format!("`{what}` names `{said} {path}`, which the spec does not declare"));
        return;
    };
    let Some(operation) = operation_of.get(&method) else {
        problems.push(format!(
            "`{what}` names `{said} {path}`, and the spec declares the path without it"
        ));
        return;
    };
    let Some(status) = status else { return };
    let Some(answers) = operation.get("responses").and_then(serde_json::Value::as_object) else {
        return;
    };
    if !answers.contains_key(&status.to_string()) {
        problems.push(format!(
            "`{what}` waits for {status}, which `{said} {path}` does not declare among its answers"
        ));
    }
}

/// What `webhooks check` found, as text a person reads.
fn check_text(webhooks: &Webhooks, events: &[CheckedEvent], good: usize) -> String {
    let mut text = format!("webhooks `{}`", webhooks.id);
    if !webhooks.title.is_empty() {
        text.push_str(&format!(": {}", webhooks.title));
    }
    text.push('\n');
    text.push_str(&format!("provider  {}, to {}\n", webhooks.provider, webhooks.to));
    if let Some(key) = webhooks.public_key() {
        text.push_str(&format!("public key  {key}\n"));
    }
    text.push_str("events\n");
    for event in events {
        let forged = event.signature != Signing::AsProvider;
        let said = if let Some(why) = &event.why {
            format!("cannot be signed: {why}")
        } else if forged {
            match event.signature {
                Signing::None => "sent with no signature, as the file asks",
                Signing::AnotherSecret => {
                    "signed with a secret that is not the file's, as the file asks"
                }
                Signing::Stale => "signed for an hour before, as the file asks",
                Signing::AsProvider => unreachable!("not forged"),
            }
            .to_string()
        } else if !event.signed {
            "its signature does not hold under the table's own check".to_string()
        } else {
            format!("`{}` holds", event.header.as_deref().unwrap_or("the signature"))
        };
        let mut line = format!(
            "  {:<10} {:<26} {said}",
            match (forged, event.signed) {
                (true, _) => "forged",
                (false, true) => "signed",
                (false, false) => "unsigned",
            },
            event.id
        );
        if event.expected == Expect::Refused {
            line.push_str("; the file expects it refused");
        }
        if let Some(problems) = &event.declared {
            if problems.is_empty() {
                line.push_str("; every operation it names is declared");
            } else {
                line.push_str("; ");
                line.push_str(&problems.join("; "));
            }
        }
        text.push_str(&line);
        text.push('\n');
    }
    let forged = events.iter().filter(|event| event.signature != Signing::AsProvider).count();
    let mut last = if forged > 0 {
        format!(
            "{good} of {} event(s) can be sent as the file asks, {forged} of them forged",
            events.len()
        )
    } else {
        format!(
            "{good} of {} event(s) can be sent as `{}` signs them",
            events.len(),
            webhooks.provider
        )
    };
    if events.iter().any(|event| event.declared.is_some()) {
        last.push_str(", with every operation named declared by the spec");
    }
    text.push_str(&last);
    text.push('\n');
    text
}

/// An OpenAPI document, from JSON or YAML.
fn read_spec(path: &Path) -> Result<serde_json::Value, String> {
    let text = read_file(path)?;
    serde_json::from_str(&text).or_else(|_| {
        serde_yaml::from_str(&text)
            .map_err(|error| format!("{}: not JSON or YAML: {error}", path.display()))
    })
}

/// `webhooks write`.
#[derive(Args, Debug)]
pub(crate) struct WriteArgs {
    /// The provider to begin with, as the table of signatures names it:
    /// `stripe`, `github`, `lemon-squeezy`
    pub provider: String,
    /// Where to write the file. `<provider>.webhooks.json` in the working
    /// directory when absent. A file that is there is not replaced
    #[arg(long, value_name = "FILE")]
    pub output: Option<PathBuf>,
}

fn write_command(args: WriteArgs) -> Result<i32, String> {
    // The file is one the mock can send from, or the command says why not.
    let text = starter(&args.provider).ok_or_else(|| {
        let known: Vec<&str> = mockforge_contracts::webhook_signatures::Provider::ALL
            .iter()
            .filter(|provider| starter(provider.id()).is_some())
            .map(|provider| provider.id())
            .collect();
        format!(
            "`{}` is no provider a file can be begun for; the providers are {}",
            args.provider,
            known.join(", ")
        )
    })?;
    let path = args
        .output
        .unwrap_or_else(|| PathBuf::from(format!("{}.webhooks.json", args.provider)));
    if path.exists() {
        return Err(format!("{} is there already; give `--output` another file", path.display()));
    }
    let webhooks = Webhooks::from_json(text, &path.display().to_string())
        .map_err(|error| error.to_string())?;
    std::fs::write(&path, text).map_err(|error| format!("{}: {error}", path.display()))?;
    println!("wrote {}", path.display());
    println!("  provider  {}, to {}", webhooks.provider, webhooks.to);
    println!(
        "  events    {}",
        webhooks
            .events
            .iter()
            .map(|event| event.id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!(
        "next: set `to` to the application's endpoint, then serve it with `mockforge serve --spec provider.json --webhooks {} --webhook-log deliveries.jsonl`",
        path.display()
    );
    Ok(EXIT_OK)
}
