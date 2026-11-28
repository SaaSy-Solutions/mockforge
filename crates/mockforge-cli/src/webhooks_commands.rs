//! `mockforge webhooks`: the judge of what became of the webhooks the mock
//! sent as a provider.
//!
//! `serve --webhooks FILE --webhook-log FILE` has the mock play the provider
//! of the file and write every sending down. `webhooks judge` reads that log
//! against the file, and with `--exchanges` the mock's exchange log of the
//! same run, and says of each event whether the application took it, and
//! whether it made the request the file names in time. A verdict is by what
//! reached the application and what reached the mock, as every verdict is.

use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};
use mockforge_contracts::range::exchange::read_exchanges;
use mockforge_contracts::webhooks::{judge, read_deliveries, Judgement, Outcome, Webhooks};

use crate::range_mock::read_file;

/// Every event was taken, and every request the file names came in time.
const EXIT_OK: i32 = 0;
/// An event was not taken, or a request the file names did not come in time.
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Format {
    /// Text a person reads
    Text,
    /// One JSON document
    Json,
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
    /// Print one JSON document instead of text
    #[arg(long, value_enum, default_value = "text")]
    pub format: Format,
}

pub(crate) fn handle_webhooks_command(args: WebhooksArgs) -> mockforge_core::Result<()> {
    let code = match args.command {
        WebhooksCommand::Judge(args) => judge_command(args),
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
        Format::Text => print!("{}", text(&judged)),
        Format::Json => println!(
            "{}",
            serde_json::to_string_pretty(&judged).map_err(|error| error.to_string())?
        ),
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
        text.push_str(&format!("  {:<11} {:<26} {}\n", label(event.outcome), event.id, event.why));
    }
    let mut last = format!(
        "{} of {} event(s) taken by the application",
        judged.taken(),
        judged.events.len()
    );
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
    text.push_str(&last);
    text.push('\n');
    text
}

/// What became of an event, as the text names it.
fn label(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Taken => "taken",
        Outcome::Refused => "refused",
        Outcome::Unreachable => "unreachable",
        Outcome::NeverSent => "never sent",
    }
}
