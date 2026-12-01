# Fuzz Testing for MockForge Core

This directory contains fuzz tests for critical parsing and processing functions in MockForge Core.

## Prerequisites

Install cargo-fuzz:
```bash
cargo install cargo-fuzz
```

## Running Fuzz Tests

### OpenAPI Parser Fuzzing
```bash
cd crates/mockforge-core
cargo +nightly fuzz run fuzz_openapi_parser
```

### Template Engine Fuzzing
```bash
cd crates/mockforge-core
cargo +nightly fuzz run fuzz_template_engine
```

### JSON Validator Fuzzing
```bash
cd crates/mockforge-core
cargo +nightly fuzz run fuzz_json_validator
```

## Running with Specific Options

### Time-limited fuzzing (1 hour)
```bash
cargo +nightly fuzz run fuzz_openapi_parser -- -max_total_time=3600
```

### Multiple jobs (parallel fuzzing)
```bash
cargo +nightly fuzz run fuzz_openapi_parser -- -jobs=4
```

### With corpus
```bash
cargo +nightly fuzz run fuzz_openapi_parser corpus/fuzz_openapi_parser
```

## Viewing Crashes

Crashes are saved in `fuzz/artifacts/<target_name>/`. To reproduce a crash:
```bash
cargo +nightly fuzz run fuzz_openapi_parser fuzz/artifacts/fuzz_openapi_parser/crash-<hash>
```

## Coverage

Generate coverage report:
```bash
cargo +nightly fuzz coverage fuzz_openapi_parser
```

## Continuous Fuzzing

`.github/workflows/fuzz.yml` runs every target of this directory through `scripts/ci/run_fuzzer.sh`, one GitHub-hosted job a target: every night at 03:17 UTC, and by hand with a `duration` in seconds (300 by default). The corpus each target starts from is the one in `corpus/`. The same runner can be run by hand:
The runner builds the target first, with a limit of its own (25 minutes unless a third argument says otherwise), and then fuzzes it for the seconds given. The step fails when the build is not done within its limit, when the fuzzer never started, or when it found something; a green step means the fuzzer ran for its time. Before, one `timeout` wrapped the build and the run together and its expiry counted as success, so a slow compile left the step green with nothing fuzzed.

## Targets

- **fuzz_openapi_parser**: Fuzzes the OpenAPI specification parser to find crashes, panics, or undefined behavior
- **fuzz_template_engine**: Fuzzes the Handlebars template rendering engine
- **fuzz_json_validator**: Fuzzes the JSON schema validation logic
- **fuzz_conditions**: Fuzzes the evaluation of a condition against a context
- **fuzz_graphql_query**: Fuzzes the GraphQL query and schema parsers
- **fuzz_openapi_import**: Fuzzes the import of an OpenAPI specification
- **fuzz_protobuf**: Fuzzes the decoding of a protobuf file descriptor set
- **fuzz_routing**: Fuzzes the routing of a path against a registry of routes
- **fuzz_schema_generation**: Fuzzes the making of a schema definition from a JSON schema

## Best Practices

1. Run fuzz tests regularly during development
2. Add interesting inputs to corpus directories
3. Monitor for panics, timeouts, and memory issues
4. Review and fix any discovered issues promptly
5. Consider OSS-Fuzz integration for continuous fuzzing
