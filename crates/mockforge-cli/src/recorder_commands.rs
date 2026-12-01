//! Recorder commands: stub mapping conversion, and a scan of what a recording holds

use clap::Subcommand;
use mockforge_recorder::{
    models::Protocol, query::execute_query, Class, QueryFilter, RecorderDatabase, Scan,
    ScrubConfig, StubFormat, StubMappingConverter,
};
use serde_json::json;
use std::path::PathBuf;
use tracing::info;

#[derive(Subcommand)]
pub enum RecorderCommands {
    /// Convert recorded requests to stub mappings (fixtures)
    ///
    /// Examples:
    ///   mockforge recorder convert --recording-id abc123 --output fixtures/user-api.yaml
    ///   mockforge recorder convert --input recordings.db --output fixtures/ --format yaml
    #[command(verbatim_doc_comment)]
    Convert {
        /// Recording ID to convert (single conversion)
        #[arg(long)]
        recording_id: Option<String>,

        /// Input database file path (for batch conversion)
        #[arg(short, long)]
        input: Option<PathBuf>,

        /// Output file or directory path
        #[arg(short, long)]
        output: PathBuf,

        /// Output format (yaml or json)
        #[arg(short, long, default_value = "yaml")]
        format: String,

        /// Detect and replace dynamic values (UUIDs, timestamps) with template variables
        #[arg(long, default_value = "true")]
        detect_dynamic_values: bool,

        /// Deduplicate similar recordings (batch mode only)
        #[arg(long)]
        deduplicate: bool,

        /// Filter by protocol (http, grpc, websocket, graphql)
        #[arg(long)]
        protocol: Option<String>,

        /// Filter by HTTP method
        #[arg(long)]
        method: Option<String>,

        /// Filter by path pattern
        #[arg(long)]
        path: Option<String>,

        /// Limit number of recordings to convert (batch mode)
        #[arg(short, long, default_value = "100")]
        limit: usize,
    },

    /// Say what sensitive data a recording holds, and write the scrub rules that remove it
    ///
    /// Reads the headers, the query string and the text body of every
    /// exchange, and the answer's. A value is found by its shape, and a field
    /// by its name; one value is shown masked and none as it is. With
    /// --output, the rules that remove what was found are written as
    /// MOCKFORGE_CAPTURE_SCRUB takes them.
    ///
    /// Examples:
    ///   mockforge recorder scan --input recordings.db
    ///   mockforge recorder scan --input recordings.db --output scrub.json
    ///   mockforge recorder scan --input recordings.db --format json
    #[command(verbatim_doc_comment)]
    Scan {
        /// Recording database to scan, read only
        #[arg(short, long)]
        input: PathBuf,

        /// Write the rules that remove what was found here, as MOCKFORGE_CAPTURE_SCRUB takes them
        #[arg(short, long)]
        output: Option<PathBuf>,

        /// What to print: text (the report) or json (the report and the rules as one document)
        #[arg(long, default_value = "text")]
        format: String,

        /// Exit with 1 when anything is found
        #[arg(long)]
        strict: bool,

        /// Filter by protocol (http, grpc, websocket, graphql)
        #[arg(long)]
        protocol: Option<String>,

        /// Filter by HTTP method
        #[arg(long)]
        method: Option<String>,

        /// Filter by path pattern
        #[arg(long)]
        path: Option<String>,

        /// How many recordings to scan at the most, the latest first
        #[arg(short, long, default_value = "1000")]
        limit: usize,
    },
}

pub async fn handle_recorder_command(command: RecorderCommands) -> anyhow::Result<()> {
    match command {
        RecorderCommands::Convert {
            recording_id,
            input,
            output,
            format,
            detect_dynamic_values,
            deduplicate,
            protocol,
            method,
            path,
            limit,
        } => {
            handle_convert(
                recording_id,
                input,
                output,
                format,
                detect_dynamic_values,
                deduplicate,
                protocol,
                method,
                path,
                limit,
            )
            .await
        }
        RecorderCommands::Scan {
            input,
            output,
            format,
            strict,
            protocol,
            method,
            path,
            limit,
        } => handle_scan(input, output, format, strict, protocol, method, path, limit).await,
    }
}

/// A protocol as the argument names it.
fn protocol_named(name: &str) -> anyhow::Result<Protocol> {
    match name.to_lowercase().as_str() {
        "http" => Ok(Protocol::Http),
        "grpc" => Ok(Protocol::Grpc),
        "websocket" => Ok(Protocol::WebSocket),
        "graphql" => Ok(Protocol::GraphQL),
        other => Err(anyhow::anyhow!(
            "Invalid protocol: {other}. Must be one of: http, grpc, websocket, graphql"
        )),
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_scan(
    input: PathBuf,
    output: Option<PathBuf>,
    format: String,
    strict: bool,
    protocol: Option<String>,
    method: Option<String>,
    path: Option<String>,
    limit: usize,
) -> anyhow::Result<()> {
    let said = format.to_lowercase();
    if said != "text" && said != "json" {
        anyhow::bail!("Invalid format: {format}. Must be one of: text, json");
    }
    if !input.exists() {
        anyhow::bail!("Recording database not found: {}", input.display());
    }
    // Read only: a scan changes nothing, in a recording or anywhere else.
    let db = RecorderDatabase::open_read_only(&input).await?;
    let filter = QueryFilter {
        limit: Some(limit as i32),
        protocol: match &protocol {
            Some(name) => Some(protocol_named(name)?),
            None => None,
        },
        method,
        path,
        ..Default::default()
    };
    let found = execute_query(&db, filter).await?;
    let scan = Scan::of(&found.exchanges);
    let config = ScrubConfig {
        rules: scan.rules(),
        ..Default::default()
    };
    if let Some(output) = &output {
        let mut written = serde_json::to_string_pretty(&config)?;
        written.push('\n');
        tokio::fs::write(output, written).await?;
    }
    if said == "json" {
        let document = json!({
            "kind": "mockforge-recording-scan",
            "input": input.display().to_string(),
            "exchanges": scan.exchanges,
            "by_shape": scan.by_shape,
            "by_name": scan.by_name,
            "absent": scan.absent(),
            "rules": config.rules,
        });
        println!("{}", serde_json::to_string_pretty(&document)?);
    } else {
        print!("{}", report(&input, &scan, output.as_deref()));
    }
    if strict && !scan.is_empty() {
        std::process::exit(1);
    }
    Ok(())
}

/// The report of a scan as text: what was found, where, one value of each
/// masked, what was not found, where the rules were written, and what no rule
/// can find.
fn report(input: &std::path::Path, scan: &Scan, output: Option<&std::path::Path>) -> String {
    let mut said = String::new();
    said.push_str(&format!("{} · {} exchange(s) read\n", input.display(), scan.exchanges));
    if scan.by_shape.is_empty() {
        said.push_str("Nothing found by shape.\n");
    } else {
        said.push_str(&format!("{} class(es) found by shape:\n", scan.by_shape.len()));
        for found in &scan.by_shape {
            said.push_str(&format!(
                "  {:<14} {:>5} value(s) in {:>4} exchange(s)   e.g. {}\n",
                found.class.label(),
                found.values,
                found.exchanges,
                found.example
            ));
        }
    }
    said.push_str(&format!("Not found by shape: {}.\n", labels(scan.absent())));
    if scan.by_name.is_empty() {
        said.push_str("No field found by its name.\n");
    } else {
        said.push_str(&format!("{} field(s) found by name:\n", scan.by_name.len()));
        for found in &scan.by_name {
            said.push_str(&format!(
                "  {:<24} {:<9} {:>4} exchange(s)  {}\n",
                found.field,
                found.place.label(),
                found.exchanges,
                found.at.join(", ")
            ));
        }
    }
    let rules = scan.rules().len();
    if rules == 0 {
        said.push_str("No rule to write.\n");
    } else {
        match output {
            Some(output) => said.push_str(&format!(
                "{rules} rule(s) that remove all of it written to {}, as MOCKFORGE_CAPTURE_SCRUB takes them.\n",
                output.display()
            )),
            None => said.push_str(&format!(
                "{rules} rule(s) remove all of it: --output FILE writes them, as MOCKFORGE_CAPTURE_SCRUB takes them.\n"
            )),
        }
    }
    said.push_str(
        "No rule can find what is sensitive only by what it means: a name, an address, a diagnosis in free text. \
         Read a sample yourself.\n",
    );
    said
}

/// The classes as a line lists them, or `none`.
fn labels(classes: Vec<Class>) -> String {
    if classes.is_empty() {
        "none".to_string()
    } else {
        classes.iter().map(|class| class.label()).collect::<Vec<_>>().join(", ")
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_convert(
    recording_id: Option<String>,
    input: Option<PathBuf>,
    output: PathBuf,
    format: String,
    detect_dynamic_values: bool,
    deduplicate: bool,
    protocol: Option<String>,
    method: Option<String>,
    path: Option<String>,
    limit: usize,
) -> anyhow::Result<()> {
    let stub_format = match format.to_lowercase().as_str() {
        "json" => StubFormat::Json,
        _ => StubFormat::Yaml,
    };

    let converter = StubMappingConverter::new(detect_dynamic_values);

    if let Some(id) = recording_id {
        // Single recording conversion
        println!("🔄 Converting recording {} to stub mapping...", id);

        // Default database path if not provided
        let db_path = input.unwrap_or_else(|| PathBuf::from("./mockforge-recordings.db"));
        let db = RecorderDatabase::new(&db_path).await?;

        let exchange = db
            .get_exchange(&id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Recording {} not found", id))?;

        let stub = converter.convert(&exchange)?;
        let content = converter.to_string(&stub, stub_format)?;

        // Write to file
        tokio::fs::write(&output, content).await?;
        println!("✅ Stub mapping written to: {}", output.display());
    } else {
        // Batch conversion
        let db_path = input
            .ok_or_else(|| anyhow::anyhow!("Either --recording-id or --input must be specified"))?;

        println!("🔄 Converting recordings from database: {}", db_path.display());
        println!("📁 Output directory: {}", output.display());

        let db = RecorderDatabase::new(&db_path).await?;

        // Query recordings with filters
        let mut filter = QueryFilter {
            limit: Some(limit as i32),
            ..Default::default()
        };

        if let Some(ref proto) = protocol {
            filter.protocol = Some(protocol_named(proto)?);
        }
        if let Some(ref m) = method {
            filter.method = Some(m.clone());
        }
        if let Some(ref p) = path {
            filter.path = Some(p.clone());
        }
        let query_result = execute_query(&db, filter).await?;

        println!("📊 Found {} recordings to convert", query_result.total);

        // Create output directory if it doesn't exist
        if output.is_dir() || !output.exists() {
            tokio::fs::create_dir_all(&output).await?;
        }

        let mut converted = 0;
        let mut errors = 0;
        let mut seen_identifiers = std::collections::HashSet::new();

        for exchange in query_result.exchanges {
            let exchange_id = exchange.request.id.clone();

            match converter.convert(&exchange) {
                Ok(stub) => {
                    // Check deduplication
                    if deduplicate && seen_identifiers.contains(&stub.identifier) {
                        continue;
                    }
                    seen_identifiers.insert(stub.identifier.clone());

                    let content = converter.to_string(&stub, stub_format)?;

                    // Generate filename from identifier
                    let extension = match stub_format {
                        StubFormat::Yaml => "yaml",
                        StubFormat::Json => "json",
                    };
                    let filename = format!("{}.{}", stub.identifier, extension);
                    let file_path = if output.is_dir() {
                        output.join(&filename)
                    } else {
                        output.clone()
                    };

                    tokio::fs::write(&file_path, content).await?;
                    converted += 1;

                    if converted % 10 == 0 {
                        info!("Converted {} recordings...", converted);
                    }
                }
                Err(e) => {
                    eprintln!("⚠️  Failed to convert {}: {}", exchange_id, e);
                    errors += 1;
                }
            }
        }

        println!("\n✅ Conversion complete!");
        println!("   Converted: {}", converted);
        println!("   Errors: {}", errors);
        println!("   Output: {}", output.display());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_recorder_commands_convert_variant() {
        let cmd = RecorderCommands::Convert {
            recording_id: Some("abc123".to_string()),
            input: Some(PathBuf::from("input.db")),
            output: PathBuf::from("output/fixtures"),
            format: "yaml".to_string(),
            detect_dynamic_values: true,
            deduplicate: false,
            protocol: Some("http".to_string()),
            method: Some("GET".to_string()),
            path: Some("/api/users".to_string()),
            limit: 100,
        };

        // Verify the command can be constructed
        match cmd {
            RecorderCommands::Convert {
                recording_id,
                input,
                output,
                format,
                detect_dynamic_values,
                deduplicate,
                protocol,
                method,
                path,
                limit,
            } => {
                assert_eq!(recording_id, Some("abc123".to_string()));
                assert_eq!(input, Some(PathBuf::from("input.db")));
                assert_eq!(output, PathBuf::from("output/fixtures"));
                assert_eq!(format, "yaml");
                assert!(detect_dynamic_values);
                assert!(!deduplicate);
                assert_eq!(protocol, Some("http".to_string()));
                assert_eq!(method, Some("GET".to_string()));
                assert_eq!(path, Some("/api/users".to_string()));
                assert_eq!(limit, 100);
            }
            RecorderCommands::Scan { .. } => unreachable!("built a convert"),
        }
    }

    #[test]
    fn test_recorder_commands_convert_minimal() {
        let cmd = RecorderCommands::Convert {
            recording_id: None,
            input: None,
            output: PathBuf::from("output"),
            format: "json".to_string(),
            detect_dynamic_values: false,
            deduplicate: true,
            protocol: None,
            method: None,
            path: None,
            limit: 50,
        };

        match cmd {
            RecorderCommands::Convert {
                recording_id,
                input,
                format,
                detect_dynamic_values,
                deduplicate,
                protocol,
                method,
                path,
                limit,
                ..
            } => {
                assert!(recording_id.is_none());
                assert!(input.is_none());
                assert_eq!(format, "json");
                assert!(!detect_dynamic_values);
                assert!(deduplicate);
                assert!(protocol.is_none());
                assert!(method.is_none());
                assert!(path.is_none());
                assert_eq!(limit, 50);
            }
            RecorderCommands::Scan { .. } => unreachable!("built a convert"),
        }
    }

    #[test]
    fn test_format_parsing() {
        // Test format string conversion (mimics the logic in handle_convert)
        let formats = vec![
            ("json", "json"),
            ("JSON", "json"),
            ("Json", "json"),
            ("yaml", "yaml"),
            ("YAML", "yaml"),
            ("Yaml", "yaml"),
            ("other", "yaml"), // defaults to yaml
        ];

        for (input, expected) in formats {
            let result = match input.to_lowercase().as_str() {
                "json" => "json",
                _ => "yaml",
            };
            assert_eq!(result, expected, "Format '{}' should map to '{}'", input, expected);
        }
    }

    #[test]
    fn test_protocol_parsing() {
        // Test protocol string conversion (mimics the logic in handle_convert)
        let valid_protocols = vec![
            ("http", Protocol::Http),
            ("HTTP", Protocol::Http),
            ("grpc", Protocol::Grpc),
            ("GRPC", Protocol::Grpc),
            ("websocket", Protocol::WebSocket),
            ("WebSocket", Protocol::WebSocket),
            ("graphql", Protocol::GraphQL),
            ("GraphQL", Protocol::GraphQL),
        ];

        for (input, expected) in valid_protocols {
            let result = match input.to_lowercase().as_str() {
                "http" => Some(Protocol::Http),
                "grpc" => Some(Protocol::Grpc),
                "websocket" => Some(Protocol::WebSocket),
                "graphql" => Some(Protocol::GraphQL),
                _ => None,
            };
            assert_eq!(result, Some(expected), "Protocol '{}' should parse correctly", input);
        }
    }

    #[test]
    fn test_invalid_protocol_parsing() {
        let invalid_protocols = vec!["invalid", "tcp", "udp", "mqtt", "amqp"];

        for proto in invalid_protocols {
            let result = match proto.to_lowercase().as_str() {
                "http" => Some(Protocol::Http),
                "grpc" => Some(Protocol::Grpc),
                "websocket" => Some(Protocol::WebSocket),
                "graphql" => Some(Protocol::GraphQL),
                _ => None,
            };
            assert!(result.is_none(), "Protocol '{}' should be invalid", proto);
        }
    }

    #[test]
    fn test_output_path_handling() {
        // Test various output path scenarios
        let paths = vec![
            PathBuf::from("fixtures/"),
            PathBuf::from("./output"),
            PathBuf::from("/absolute/path"),
            PathBuf::from("relative/path/file.yaml"),
        ];

        for path in paths {
            // Just verify paths can be created
            let cmd = RecorderCommands::Convert {
                recording_id: None,
                input: None,
                output: path.clone(),
                format: "yaml".to_string(),
                detect_dynamic_values: true,
                deduplicate: false,
                protocol: None,
                method: None,
                path: None,
                limit: 100,
            };

            match cmd {
                RecorderCommands::Convert { output, .. } => {
                    assert_eq!(output, path);
                }
                RecorderCommands::Scan { .. } => unreachable!("built a convert"),
            }
        }
    }

    #[test]
    fn test_http_methods() {
        let methods = vec!["GET", "POST", "PUT", "DELETE", "PATCH", "OPTIONS", "HEAD"];

        for method in methods {
            let cmd = RecorderCommands::Convert {
                recording_id: None,
                input: None,
                output: PathBuf::from("output"),
                format: "yaml".to_string(),
                detect_dynamic_values: true,
                deduplicate: false,
                protocol: None,
                method: Some(method.to_string()),
                path: None,
                limit: 100,
            };

            match cmd {
                RecorderCommands::Convert { method: m, .. } => {
                    assert_eq!(m, Some(method.to_string()));
                }
                RecorderCommands::Scan { .. } => unreachable!("built a convert"),
            }
        }
    }

    #[test]
    fn test_path_filter_patterns() {
        let path_patterns = vec![
            "/api/users",
            "/api/users/*",
            "/api/v1/items/**",
            "/health",
            "/api/search?q=*",
        ];

        for pattern in path_patterns {
            let cmd = RecorderCommands::Convert {
                recording_id: None,
                input: None,
                output: PathBuf::from("output"),
                format: "yaml".to_string(),
                detect_dynamic_values: true,
                deduplicate: false,
                protocol: None,
                method: None,
                path: Some(pattern.to_string()),
                limit: 100,
            };

            match cmd {
                RecorderCommands::Convert { path, .. } => {
                    assert_eq!(path, Some(pattern.to_string()));
                }
                RecorderCommands::Scan { .. } => unreachable!("built a convert"),
            }
        }
    }

    #[test]
    fn test_limit_values() {
        let limits = vec![1, 10, 100, 1000, 10000];

        for limit_val in limits {
            let cmd = RecorderCommands::Convert {
                recording_id: None,
                input: None,
                output: PathBuf::from("output"),
                format: "yaml".to_string(),
                detect_dynamic_values: true,
                deduplicate: false,
                protocol: None,
                method: None,
                path: None,
                limit: limit_val,
            };

            match cmd {
                RecorderCommands::Convert { limit, .. } => {
                    assert_eq!(limit, limit_val);
                }
                RecorderCommands::Scan { .. } => unreachable!("built a convert"),
            }
        }
    }

    #[test]
    fn test_recording_id_formats() {
        // Test various recording ID formats
        let ids = vec![
            "abc123".to_string(),
            "uuid-like-id-12345".to_string(),
            "123456".to_string(),
            "rec_001".to_string(),
            "a".repeat(100), // long ID
        ];

        for id in ids {
            let cmd = RecorderCommands::Convert {
                recording_id: Some(id.clone()),
                input: None,
                output: PathBuf::from("output.yaml"),
                format: "yaml".to_string(),
                detect_dynamic_values: true,
                deduplicate: false,
                protocol: None,
                method: None,
                path: None,
                limit: 100,
            };

            match cmd {
                RecorderCommands::Convert { recording_id, .. } => {
                    assert_eq!(recording_id, Some(id));
                }
                RecorderCommands::Scan { .. } => unreachable!("built a convert"),
            }
        }
    }

    #[test]
    fn test_input_database_paths() {
        let db_paths = vec![
            PathBuf::from("recordings.db"),
            PathBuf::from("./data/mockforge-recordings.db"),
            PathBuf::from("/var/lib/mockforge/recordings.db"),
        ];

        for db_path in db_paths {
            let cmd = RecorderCommands::Convert {
                recording_id: None,
                input: Some(db_path.clone()),
                output: PathBuf::from("output"),
                format: "yaml".to_string(),
                detect_dynamic_values: true,
                deduplicate: false,
                protocol: None,
                method: None,
                path: None,
                limit: 100,
            };

            match cmd {
                RecorderCommands::Convert { input, .. } => {
                    assert_eq!(input, Some(db_path));
                }
                RecorderCommands::Scan { .. } => unreachable!("built a convert"),
            }
        }
    }

    #[test]
    fn a_scan_with_nothing_found_says_so() {
        let said = report(std::path::Path::new("recordings.db"), &Scan::default(), None);
        assert!(said.starts_with("recordings.db · 0 exchange(s) read\n"), "{said}");
        assert!(said.contains("Nothing found by shape.\n"), "{said}");
        assert!(
            said.contains(
                "Not found by shape: email, credit-card, ssn, phone, iban, ip-address, api-key.\n"
            ),
            "{said}"
        );
        assert!(said.contains("No field found by its name.\n"), "{said}");
        assert!(said.contains("No rule to write.\n"), "{said}");
        assert!(said.ends_with("Read a sample yourself.\n"), "{said}");
    }

    #[test]
    fn a_scan_names_what_it_found_masked_and_where_the_rules_went() {
        let scan = Scan {
            exchanges: 12,
            by_shape: vec![mockforge_recorder::ByShape {
                class: Class::Email,
                values: 30,
                exchanges: 9,
                example: "a***@***.com".to_string(),
            }],
            by_name: vec![mockforge_recorder::ByName {
                field: "password".to_string(),
                place: mockforge_recorder::Place::Parameter,
                exchanges: 3,
                at: vec!["POST /login (3)".to_string()],
            }],
        };
        let said = report(
            std::path::Path::new("recordings.db"),
            &scan,
            Some(std::path::Path::new("scrub.json")),
        );
        assert!(
            said.contains("recordings.db · 12 exchange(s) read\n1 class(es) found by shape:\n"),
            "{said}"
        );
        // Aligned as a table is: the class, the count, where, and one value masked.
        assert!(
            said.contains(
                "\n  email             30 value(s) in    9 exchange(s)   e.g. a***@***.com\n"
            ),
            "{said}"
        );
        assert!(
            said.contains(
                "Not found by shape: credit-card, ssn, phone, iban, ip-address, api-key.\n"
            ),
            "{said}"
        );
        assert!(said.contains("1 field(s) found by name:\n"), "{said}");
        assert!(
            said.contains(
                "\n  password                 parameter    3 exchange(s)  POST /login (3)\n"
            ),
            "{said}"
        );
        assert!(said.contains("2 rule(s) that remove all of it written to scrub.json"), "{said}");
    }

    #[test]
    fn a_protocol_is_named_as_the_argument_takes_it() {
        assert_eq!(protocol_named("HTTP").unwrap(), Protocol::Http);
        assert_eq!(protocol_named("GraphQL").unwrap(), Protocol::GraphQL);
        let said = protocol_named("ftp").unwrap_err().to_string();
        assert_eq!(said, "Invalid protocol: ftp. Must be one of: http, grpc, websocket, graphql");
    }
}
