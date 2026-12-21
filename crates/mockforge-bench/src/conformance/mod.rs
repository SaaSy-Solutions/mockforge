//! OpenAPI 3.0.0 Conformance Testing
//!
//! Generates k6 scripts that exercise all OpenAPI 3.0.0 features against a target,
//! then reports per-feature pass/fail results.

pub mod capture_html;
pub mod crs;
pub mod custom;
pub mod executor;
pub mod generator;
pub mod har_to_custom;
pub mod load;
pub mod param_matrix;
pub mod per_endpoint_summary;
pub mod raw_http;
pub mod report;
pub mod report_html;
pub mod request_validator;
pub mod sarif;
pub mod schema_mutator;
pub mod schema_validator;
pub mod self_test;
pub mod spec;
pub mod spec_audit;
pub mod spec_driven;

pub use custom::CustomConformanceConfig;
pub use executor::{ConformanceProgress, NativeConformanceExecutor};
pub use generator::{ConformanceConfig, ConformanceGenerator};
pub use har_to_custom::{generate_custom_yaml_from_har, HarToCustomOptions};
pub use load::LoadPlan;
pub use report::{ConformanceReport, OwaspCoverageEntry};
pub use sarif::ConformanceSarifReport;
pub use schema_validator::SchemaValidatorGenerator;
pub use spec::ConformanceFeature;
pub use spec_driven::SpecDrivenConformanceGenerator;
