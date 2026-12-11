//! gRPC contract implementation for protocol-agnostic contract drift detection
//!
//! This module provides a `GrpcContract` struct that implements the `ProtocolContract` trait
//! for gRPC services, enabling drift detection and analysis for protobuf-based APIs.

use crate::contract_drift::protocol_contracts::{
    ContractError, ContractOperation, ContractRequest, OperationType, ProtocolContract,
    ValidationError, ValidationResult,
};
use mockforge_foundation::contract_diff_types::{
    ContractDiffResult, Mismatch, MismatchSeverity, MismatchType,
};
use mockforge_foundation::protocol::Protocol;
use prost::Message as _;
use prost_reflect::{DescriptorPool, MessageDescriptor, MethodDescriptor, ServiceDescriptor};
use prost_types::{FileDescriptorProto, FileDescriptorSet};
use std::collections::HashMap;
use std::sync::Arc;

/// Decode a file descriptor set, refusing the sets that would end the process
/// that is handed the bytes.
///
/// `prost-reflect` 0.16.5, its newest release, reports some malformed sets by
/// taking a file out of the list of files with an index the set itself
/// names, and panics when the index is past the list (#1820). A panic would
/// end the process that was handed the bytes; the bytes are what is wrong, so
/// they are refused as any other set that cannot be read is.
///
/// The same library follows the public imports of a set without keeping track
/// of the files it has seen, so a ring of them, a file that imports itself
/// publicly or two that import each other, is followed until the stack
/// overflows (#1834). Nothing can catch that, so the ring is looked for in the
/// set before the library reads it.
///
/// This is the one place the workspace decodes a descriptor set from bytes.
pub fn decode_descriptor_set(bytes: &[u8]) -> Result<DescriptorPool, String> {
    refuse_ring_of_public_imports(bytes)?;
    let decode = || {
        let mut pool = DescriptorPool::new();
        pool.decode_file_descriptor_set(bytes).map(|()| pool)
    };
    // The message a panic prints is said by the error instead.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let answered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(decode));
    std::panic::set_hook(hook);
    match answered {
        Ok(Ok(pool)) => Ok(pool),
        Ok(Err(error)) => Err(error.to_string()),
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str));
            Err(match message {
                Some(message) => format!("the library that reads it panicked: {message}"),
                None => "the library that reads it panicked".to_string(),
            })
        }
    }
}

/// Refuse a descriptor set whose public imports form a ring.
///
/// `protoc` refuses a set with a ring of imports of any kind, so no set it
/// wrote is refused here. A set that cannot be read at all is left to the
/// library, which refuses it in its own words.
fn refuse_ring_of_public_imports(bytes: &[u8]) -> Result<(), String> {
    let Ok(set) = FileDescriptorSet::decode(bytes) else {
        return Ok(());
    };
    let Some(ring) = public_import_ring(&set.file) else {
        return Ok(());
    };
    let names: Vec<&str> = ring.iter().map(|name| named(name)).collect();
    Err(format!(
        "the descriptor set has a ring of public imports: {}",
        names.join(" -> ")
    ))
}

/// A file without a name is shown as the empty string it has.
fn named(name: &str) -> &str {
    if name.is_empty() {
        "\"\""
    } else {
        name
    }
}

/// The names along a ring of public imports in the files of a descriptor set,
/// the first name repeated at the end, or `None` when the public imports form
/// no ring.
///
/// Files that share a name are one file here: the pool keeps one file per
/// name, and which one it keeps is not said.
fn public_import_ring(files: &[FileDescriptorProto]) -> Option<Vec<&str>> {
    let mut file_of_name: HashMap<&str, usize> = HashMap::with_capacity(files.len());
    for (index, file) in files.iter().enumerate() {
        file_of_name.entry(file.name.as_deref().unwrap_or("")).or_insert(index);
    }
    let mut public_imports: Vec<Vec<usize>> = vec![Vec::new(); files.len()];
    for (index, file) in files.iter().enumerate() {
        for position in &file.public_dependency {
            if let Ok(position) = usize::try_from(*position) {
                if let Some(imported) = file.dependency.get(position) {
                    if let Some(&imported) = file_of_name.get(imported.as_str()) {
                        public_imports[index].push(imported);
                    }
                }
            }
        }
    }

    // Depth first, with a stack rather than by calling itself: a set may hold
    // more files than the stack has room for calls. 0 is not seen, 1 is on the
    // path and 2 is left behind.
    let mut seen = vec![0u8; files.len()];
    let mut path: Vec<usize> = Vec::new();
    for start in 0..files.len() {
        if seen[start] != 0 {
            continue;
        }
        seen[start] = 1;
        path.push(start);
        let mut stack = vec![(start, 0)];
        while let Some((file, next_import)) = stack.last_mut().map(|top| (top.0, &mut top.1)) {
            let Some(&imported) = public_imports[file].get(*next_import) else {
                stack.pop();
                path.pop();
                seen[file] = 2;
                continue;
            };
            *next_import += 1;
            match seen[imported] {
                0 => {
                    seen[imported] = 1;
                    path.push(imported);
                    stack.push((imported, 0));
                }
                1 => {
                    // The ring is the part of the path from the first visit of the file.
                    let from = path.iter().position(|&visited| visited == imported)?;
                    path.push(imported);
                    let ring: Vec<&str> = path[from..]
                        .iter()
                        .map(|&file| files[file].name.as_deref().unwrap_or(""))
                        .collect();
                    return Some(ring);
                }
                _ => {}
            }
        }
    }
    None
}

/// gRPC contract implementation
///
/// Wraps a protobuf descriptor pool and provides contract drift detection
/// capabilities for gRPC services and methods.
pub struct GrpcContract {
    /// Unique identifier for this contract
    contract_id: String,
    /// Contract version
    version: String,
    /// Descriptor pool containing the proto definitions
    #[allow(dead_code)]
    descriptor_pool: Arc<DescriptorPool>,
    /// Map of service names to service descriptors
    services: HashMap<String, ServiceDescriptor>,
    /// Map of operation IDs (service.method) to method descriptors
    methods: HashMap<String, MethodDescriptor>,
    /// Cached contract operations for quick lookup
    operations_cache: HashMap<String, ContractOperation>,
    /// Contract metadata
    metadata: HashMap<String, String>,
}

impl GrpcContract {
    /// Create a new gRPC contract from a descriptor pool
    pub fn new(
        contract_id: String,
        version: String,
        descriptor_pool: Arc<DescriptorPool>,
    ) -> Result<Self, ContractError> {
        let mut services = HashMap::new();
        let mut methods = HashMap::new();

        let mut operations_cache = HashMap::new();

        // Extract all services and methods from the descriptor pool
        for service in descriptor_pool.services() {
            let service_name = service.full_name().to_string();
            services.insert(service_name.clone(), service.clone());

            // Extract methods from this service
            for method in service.methods() {
                let method_name = method.name().to_string();
                let operation_id = format!("{}.{}", service_name, method_name);
                methods.insert(operation_id.clone(), method.clone());

                // Cache the contract operation
                let operation = ContractOperation {
                    id: operation_id.clone(),
                    name: method_name.clone(),
                    operation_type: OperationType::GrpcMethod {
                        service: service_name.clone(),
                        method: method_name,
                    },
                    input_schema: Some(serde_json::json!({
                        "type": method.input().full_name(),
                        "streaming": method.is_client_streaming(),
                    })),
                    output_schema: Some(serde_json::json!({
                        "type": method.output().full_name(),
                        "streaming": method.is_server_streaming(),
                    })),
                    metadata: HashMap::new(),
                };
                operations_cache.insert(operation_id, operation);
            }
        }

        Ok(Self {
            contract_id,
            version,
            descriptor_pool,
            services,
            methods,
            operations_cache,
            metadata: HashMap::new(),
        })
    }

    /// Create a gRPC contract from a proto file path
    pub async fn from_proto_file(
        contract_id: String,
        version: String,
        proto_file: &str,
    ) -> Result<Self, ContractError> {
        let proto_path = std::path::PathBuf::from(proto_file);
        let parent = proto_path.parent().ok_or_else(|| {
            ContractError::Other(format!(
                "Could not determine parent directory for proto file: {}",
                proto_file
            ))
        })?;

        let descriptor_file = tempfile::Builder::new()
            .prefix("mockforge-grpc-")
            .suffix(".desc")
            .tempfile()
            .map_err(|e| ContractError::Other(format!("Failed to create temp file: {}", e)))?;
        let descriptor_path = descriptor_file.path().to_path_buf();

        let output = std::process::Command::new("protoc")
            .arg("--include_imports")
            .arg(format!("--descriptor_set_out={}", descriptor_path.to_string_lossy()))
            .arg(format!("--proto_path={}", parent.to_string_lossy()))
            .arg(proto_path.to_string_lossy().to_string())
            .output()
            .map_err(|e| {
                ContractError::Other(format!(
                    "Failed to execute protoc. Is it installed and in PATH? {}",
                    e
                ))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(ContractError::Other(format!(
                "protoc failed for {}: {}",
                proto_file, stderr
            )));
        }

        let descriptor_bytes = std::fs::read(&descriptor_path).map_err(|e| {
            ContractError::Other(format!(
                "Failed to read generated descriptor set for {}: {}",
                proto_file, e
            ))
        })?;

        Self::from_descriptor_set(contract_id, version, &descriptor_bytes)
    }

    /// Create a gRPC contract from a compiled descriptor set (FileDescriptorSet bytes)
    pub fn from_descriptor_set(
        contract_id: String,
        version: String,
        descriptor_bytes: &[u8],
    ) -> Result<Self, ContractError> {
        let descriptor_pool = decode_descriptor_set(descriptor_bytes).map_err(|e| {
            ContractError::InvalidFormat(format!("Failed to decode descriptor set: {}", e))
        })?;

        Self::new(contract_id, version, Arc::new(descriptor_pool))
    }

    /// Compare two gRPC contracts and detect differences
    fn diff_services(&self, other: &GrpcContract) -> Result<ContractDiffResult, ContractError> {
        let mut mismatches = Vec::new();
        let all_services: std::collections::HashSet<String> =
            self.services.keys().chain(other.services.keys()).cloned().collect();

        // Check for removed services (breaking change)
        for service_name in &all_services {
            if self.services.contains_key(service_name)
                && !other.services.contains_key(service_name)
            {
                let mut context = HashMap::new();
                context.insert("is_additive".to_string(), serde_json::json!(false));
                context.insert("is_breaking".to_string(), serde_json::json!(true));
                context.insert("change_category".to_string(), serde_json::json!("service_removed"));
                context.insert("service".to_string(), serde_json::json!(service_name));

                mismatches.push(Mismatch {
                    mismatch_type: MismatchType::EndpointNotFound,
                    path: service_name.clone(),
                    method: None,
                    expected: Some(format!("Service {} should exist", service_name)),
                    actual: Some("Service removed".to_string()),
                    description: format!("Service {} was removed", service_name),
                    severity: MismatchSeverity::Critical,
                    confidence: 1.0,
                    context,
                });
            }
        }

        // Check for added services (non-breaking, additive)
        for service_name in &all_services {
            if !self.services.contains_key(service_name)
                && other.services.contains_key(service_name)
            {
                let mut context = HashMap::new();
                context.insert("is_additive".to_string(), serde_json::json!(true));
                context.insert("is_breaking".to_string(), serde_json::json!(false));
                context.insert("change_category".to_string(), serde_json::json!("service_added"));
                context.insert("service".to_string(), serde_json::json!(service_name));

                mismatches.push(Mismatch {
                    mismatch_type: MismatchType::UnexpectedField,
                    path: service_name.clone(),
                    method: None,
                    expected: None,
                    actual: Some(format!("New service {}", service_name)),
                    description: format!("New service {} was added", service_name),
                    severity: MismatchSeverity::Low,
                    confidence: 1.0,
                    context,
                });
            }
        }

        // Compare methods in common services
        for service_name in &all_services {
            if let (Some(old_service), Some(new_service)) =
                (self.services.get(service_name), other.services.get(service_name))
            {
                let method_diff = self.diff_methods(old_service, new_service)?;
                mismatches.extend(method_diff);
            }
        }

        let matches = mismatches.is_empty();
        let confidence = if matches { 1.0 } else { 0.8 };

        Ok(ContractDiffResult {
            matches,
            confidence,
            mismatches,
            recommendations: Vec::new(),
            corrections: Vec::new(),
            metadata: mockforge_foundation::contract_diff_types::DiffMetadata {
                analyzed_at: chrono::Utc::now(),
                request_source: "grpc_contract_diff".to_string(),
                contract_version: Some(self.version.clone()),
                contract_format: "protobuf".to_string(),
                endpoint_path: "".to_string(),
                http_method: "".to_string(),
                request_count: 1,
                llm_provider: None,
                llm_model: None,
            },
        })
    }

    /// Compare methods between two service descriptors
    fn diff_methods(
        &self,
        old_service: &ServiceDescriptor,
        new_service: &ServiceDescriptor,
    ) -> Result<Vec<Mismatch>, ContractError> {
        let mut mismatches = Vec::new();
        let service_name = old_service.full_name().to_string();

        // Collect all method names
        let old_methods: std::collections::HashSet<String> =
            old_service.methods().map(|m| m.name().to_string()).collect();
        let new_methods: std::collections::HashSet<String> =
            new_service.methods().map(|m| m.name().to_string()).collect();

        // Check for removed methods (breaking change)
        for method_name in &old_methods {
            if !new_methods.contains(method_name) {
                let path = format!("{}.{}", service_name, method_name);
                let mut context = HashMap::new();
                context.insert("is_additive".to_string(), serde_json::json!(false));
                context.insert("is_breaking".to_string(), serde_json::json!(true));
                context.insert("change_category".to_string(), serde_json::json!("method_removed"));
                context.insert("service".to_string(), serde_json::json!(service_name));
                context.insert("method".to_string(), serde_json::json!(method_name));

                mismatches.push(Mismatch {
                    mismatch_type: MismatchType::EndpointNotFound,
                    path: path.clone(),
                    method: Some(method_name.clone()),
                    expected: Some(format!("Method {}.{} should exist", service_name, method_name)),
                    actual: Some("Method removed".to_string()),
                    description: format!("Method {}.{} was removed", service_name, method_name),
                    severity: MismatchSeverity::Critical,
                    confidence: 1.0,
                    context,
                });
            }
        }

        // Check for added methods (non-breaking, additive)
        for method_name in &new_methods {
            if !old_methods.contains(method_name) {
                let path = format!("{}.{}", service_name, method_name);
                let mut context = HashMap::new();
                context.insert("is_additive".to_string(), serde_json::json!(true));
                context.insert("is_breaking".to_string(), serde_json::json!(false));
                context.insert("change_category".to_string(), serde_json::json!("method_added"));
                context.insert("service".to_string(), serde_json::json!(service_name));
                context.insert("method".to_string(), serde_json::json!(method_name));

                mismatches.push(Mismatch {
                    mismatch_type: MismatchType::UnexpectedField,
                    path: path.clone(),
                    method: Some(method_name.clone()),
                    expected: None,
                    actual: Some(format!("New method {}.{}", service_name, method_name)),
                    description: format!("New method {}.{} was added", service_name, method_name),
                    severity: MismatchSeverity::Low,
                    confidence: 1.0,
                    context,
                });
            }
        }

        // Compare method signatures for methods that exist in both
        for method_name in old_methods.intersection(&new_methods) {
            let old_method = old_service
                .methods()
                .find(|m| m.name() == method_name)
                .ok_or_else(|| ContractError::OperationNotFound(method_name.clone()))?;
            let new_method = new_service
                .methods()
                .find(|m| m.name() == method_name)
                .ok_or_else(|| ContractError::OperationNotFound(method_name.clone()))?;

            // Compare method signatures (input/output types, streaming flags)
            let method_mismatches =
                Self::diff_method_signatures(&old_method, &new_method, &service_name)?;
            mismatches.extend(method_mismatches);

            // Compare message fields if message types are the same
            // This helps detect field-level changes even when message type names match
            let old_input = old_method.input();
            let new_input = new_method.input();
            if old_input.full_name() == new_input.full_name() {
                let input_field_mismatches = Self::diff_message_fields(
                    &old_input,
                    &new_input,
                    &format!("{}.{}.input", service_name, method_name),
                    &service_name,
                    Some(method_name),
                )?;
                mismatches.extend(input_field_mismatches);
            }

            let old_output = old_method.output();
            let new_output = new_method.output();
            if old_output.full_name() == new_output.full_name() {
                let output_field_mismatches = Self::diff_message_fields(
                    &old_output,
                    &new_output,
                    &format!("{}.{}.output", service_name, method_name),
                    &service_name,
                    Some(method_name),
                )?;
                mismatches.extend(output_field_mismatches);
            }
        }

        Ok(mismatches)
    }

    /// Compare method signatures (input/output types, streaming flags)
    fn diff_method_signatures(
        old_method: &MethodDescriptor,
        new_method: &MethodDescriptor,
        service_name: &str,
    ) -> Result<Vec<Mismatch>, ContractError> {
        let mut mismatches = Vec::new();
        let method_name = old_method.name();
        let path = format!("{}.{}", service_name, method_name);

        // Check input type changes (breaking change)
        if old_method.input().full_name() != new_method.input().full_name() {
            let mut context = HashMap::new();
            context.insert("is_additive".to_string(), serde_json::json!(false));
            context.insert("is_breaking".to_string(), serde_json::json!(true));
            context.insert("change_category".to_string(), serde_json::json!("input_type_changed"));
            context.insert("service".to_string(), serde_json::json!(service_name));
            context.insert("method".to_string(), serde_json::json!(method_name));
            context
                .insert("old_type".to_string(), serde_json::json!(old_method.input().full_name()));
            context
                .insert("new_type".to_string(), serde_json::json!(new_method.input().full_name()));

            mismatches.push(Mismatch {
                mismatch_type: MismatchType::TypeMismatch,
                path: format!("{}.input", path),
                method: Some(method_name.to_string()),
                expected: Some(old_method.input().full_name().to_string()),
                actual: Some(new_method.input().full_name().to_string()),
                description: format!(
                    "Input type changed from {} to {}",
                    old_method.input().full_name(),
                    new_method.input().full_name()
                ),
                severity: MismatchSeverity::High,
                confidence: 1.0,
                context,
            });
        }

        // Check output type changes (breaking change)
        if old_method.output().full_name() != new_method.output().full_name() {
            let mut context = HashMap::new();
            context.insert("is_additive".to_string(), serde_json::json!(false));
            context.insert("is_breaking".to_string(), serde_json::json!(true));
            context.insert("change_category".to_string(), serde_json::json!("output_type_changed"));
            context.insert("service".to_string(), serde_json::json!(service_name));
            context.insert("method".to_string(), serde_json::json!(method_name));
            context
                .insert("old_type".to_string(), serde_json::json!(old_method.output().full_name()));
            context
                .insert("new_type".to_string(), serde_json::json!(new_method.output().full_name()));

            mismatches.push(Mismatch {
                mismatch_type: MismatchType::TypeMismatch,
                path: format!("{}.output", path),
                method: Some(method_name.to_string()),
                expected: Some(old_method.output().full_name().to_string()),
                actual: Some(new_method.output().full_name().to_string()),
                description: format!(
                    "Output type changed from {} to {}",
                    old_method.output().full_name(),
                    new_method.output().full_name()
                ),
                severity: MismatchSeverity::High,
                confidence: 1.0,
                context,
            });
        }

        // Check streaming flag changes (breaking change)
        if old_method.is_client_streaming() != new_method.is_client_streaming() {
            let mut context = HashMap::new();
            context.insert("is_additive".to_string(), serde_json::json!(false));
            context.insert("is_breaking".to_string(), serde_json::json!(true));
            context.insert(
                "change_category".to_string(),
                serde_json::json!("streaming_config_changed"),
            );
            context.insert("service".to_string(), serde_json::json!(service_name));
            context.insert("method".to_string(), serde_json::json!(method_name));
            context.insert("streaming_type".to_string(), serde_json::json!("client"));
            context.insert(
                "old_value".to_string(),
                serde_json::json!(old_method.is_client_streaming()),
            );
            context.insert(
                "new_value".to_string(),
                serde_json::json!(new_method.is_client_streaming()),
            );

            mismatches.push(Mismatch {
                mismatch_type: MismatchType::SchemaMismatch,
                path: path.clone(),
                method: Some(method_name.to_string()),
                expected: Some(format!("Client streaming: {}", old_method.is_client_streaming())),
                actual: Some(format!("Client streaming: {}", new_method.is_client_streaming())),
                description: format!(
                    "Client streaming flag changed for {}.{}",
                    service_name, method_name
                ),
                severity: MismatchSeverity::Critical,
                confidence: 1.0,
                context,
            });
        }

        if old_method.is_server_streaming() != new_method.is_server_streaming() {
            let mut context = HashMap::new();
            context.insert("is_additive".to_string(), serde_json::json!(false));
            context.insert("is_breaking".to_string(), serde_json::json!(true));
            context.insert(
                "change_category".to_string(),
                serde_json::json!("streaming_config_changed"),
            );
            context.insert("service".to_string(), serde_json::json!(service_name));
            context.insert("method".to_string(), serde_json::json!(method_name));
            context.insert("streaming_type".to_string(), serde_json::json!("server"));
            context.insert(
                "old_value".to_string(),
                serde_json::json!(old_method.is_server_streaming()),
            );
            context.insert(
                "new_value".to_string(),
                serde_json::json!(new_method.is_server_streaming()),
            );

            mismatches.push(Mismatch {
                mismatch_type: MismatchType::SchemaMismatch,
                path: path.clone(),
                method: Some(method_name.to_string()),
                expected: Some(format!("Server streaming: {}", old_method.is_server_streaming())),
                actual: Some(format!("Server streaming: {}", new_method.is_server_streaming())),
                description: format!(
                    "Server streaming flag changed for {}.{}",
                    service_name, method_name
                ),
                severity: MismatchSeverity::Critical,
                confidence: 1.0,
                context,
            });
        }

        Ok(mismatches)
    }

    /// Compare message fields between two message descriptors
    ///
    /// Detects:
    /// - Field removals (breaking)
    /// - Field additions (additive if optional, breaking if required)
    /// - Field type changes (breaking)
    /// - Field number changes (breaking)
    fn diff_message_fields(
        old_message: &MessageDescriptor,
        new_message: &MessageDescriptor,
        path_prefix: &str,
        service_name: &str,
        method_name: Option<&str>,
    ) -> Result<Vec<Mismatch>, ContractError> {
        let mut mismatches = Vec::new();

        // Collect field information
        let old_fields: HashMap<u32, prost_reflect::FieldDescriptor> =
            old_message.fields().map(|f| (f.number(), f)).collect();
        let new_fields: HashMap<u32, prost_reflect::FieldDescriptor> =
            new_message.fields().map(|f| (f.number(), f)).collect();

        // Check for removed fields (breaking change)
        for (field_number, old_field) in &old_fields {
            if !new_fields.contains_key(field_number) {
                let field_path = format!("{}.field_{}", path_prefix, field_number);
                let mut context = HashMap::new();
                context.insert("is_additive".to_string(), serde_json::json!(false));
                context.insert("is_breaking".to_string(), serde_json::json!(true));
                context.insert("change_category".to_string(), serde_json::json!("field_removed"));
                context.insert("service".to_string(), serde_json::json!(service_name));
                if let Some(method) = method_name {
                    context.insert("method".to_string(), serde_json::json!(method));
                }
                context.insert("field_number".to_string(), serde_json::json!(*field_number));
                context.insert("field_name".to_string(), serde_json::json!(old_field.name()));
                context.insert(
                    "field_type".to_string(),
                    serde_json::json!(format!("{:?}", old_field.kind())),
                );

                mismatches.push(Mismatch {
                    mismatch_type: MismatchType::EndpointNotFound,
                    path: field_path.clone(),
                    method: method_name.map(|s| s.to_string()),
                    expected: Some(format!(
                        "Field {} ({}) should exist",
                        old_field.name(),
                        field_number
                    )),
                    actual: Some("Field removed".to_string()),
                    description: format!(
                        "Field {} (number {}) was removed from message {}",
                        old_field.name(),
                        field_number,
                        old_message.full_name()
                    ),
                    severity: MismatchSeverity::High,
                    confidence: 1.0,
                    context,
                });
            }
        }

        // Check for added fields
        for (field_number, new_field) in &new_fields {
            if !old_fields.contains_key(field_number) {
                let field_path = format!("{}.field_{}", path_prefix, field_number);
                let mut context = HashMap::new();
                // In proto3, all fields are optional by default, so new fields are additive
                // In proto2, if the field is required, it's breaking
                let is_required = new_field.cardinality() == prost_reflect::Cardinality::Required;
                context.insert("is_additive".to_string(), serde_json::json!(!is_required));
                context.insert("is_breaking".to_string(), serde_json::json!(is_required));
                context.insert(
                    "change_category".to_string(),
                    serde_json::json!(if is_required {
                        "required_field_added"
                    } else {
                        "field_added"
                    }),
                );
                context.insert("service".to_string(), serde_json::json!(service_name));
                if let Some(method) = method_name {
                    context.insert("method".to_string(), serde_json::json!(method));
                }
                context.insert("field_number".to_string(), serde_json::json!(*field_number));
                context.insert("field_name".to_string(), serde_json::json!(new_field.name()));
                context.insert(
                    "field_type".to_string(),
                    serde_json::json!(format!("{:?}", new_field.kind())),
                );
                context.insert("is_required".to_string(), serde_json::json!(is_required));

                mismatches.push(Mismatch {
                    mismatch_type: if is_required {
                        MismatchType::MissingRequiredField
                    } else {
                        MismatchType::UnexpectedField
                    },
                    path: field_path.clone(),
                    method: method_name.map(|s| s.to_string()),
                    expected: None,
                    actual: Some(format!(
                        "New field {} (number {})",
                        new_field.name(),
                        field_number
                    )),
                    description: format!(
                        "New field {} (number {}) was added to message {} ({})",
                        new_field.name(),
                        field_number,
                        new_message.full_name(),
                        if is_required {
                            "required - breaking"
                        } else {
                            "optional - additive"
                        }
                    ),
                    severity: if is_required {
                        MismatchSeverity::High
                    } else {
                        MismatchSeverity::Low
                    },
                    confidence: 1.0,
                    context,
                });
            }
        }

        // Check for field type changes (same field number, different type)
        for (field_number, old_field) in &old_fields {
            if let Some(new_field) = new_fields.get(field_number) {
                // Check if field name changed (breaking)
                if old_field.name() != new_field.name() {
                    let field_path = format!("{}.field_{}", path_prefix, field_number);
                    let mut context = HashMap::new();
                    context.insert("is_additive".to_string(), serde_json::json!(false));
                    context.insert("is_breaking".to_string(), serde_json::json!(true));
                    context.insert(
                        "change_category".to_string(),
                        serde_json::json!("field_name_changed"),
                    );
                    context.insert("service".to_string(), serde_json::json!(service_name));
                    if let Some(method) = method_name {
                        context.insert("method".to_string(), serde_json::json!(method));
                    }
                    context.insert("field_number".to_string(), serde_json::json!(*field_number));
                    context.insert("old_name".to_string(), serde_json::json!(old_field.name()));
                    context.insert("new_name".to_string(), serde_json::json!(new_field.name()));

                    mismatches.push(Mismatch {
                        mismatch_type: MismatchType::SchemaMismatch,
                        path: field_path.clone(),
                        method: method_name.map(|s| s.to_string()),
                        expected: Some(format!("Field name: {}", old_field.name())),
                        actual: Some(format!("Field name: {}", new_field.name())),
                        description: format!(
                            "Field name changed from {} to {} (field number {})",
                            old_field.name(),
                            new_field.name(),
                            field_number
                        ),
                        severity: MismatchSeverity::High,
                        confidence: 1.0,
                        context,
                    });
                }

                // Check if field type changed (breaking)
                if old_field.kind() != new_field.kind() {
                    let field_path = format!("{}.field_{}", path_prefix, field_number);
                    let mut context = HashMap::new();
                    context.insert("is_additive".to_string(), serde_json::json!(false));
                    context.insert("is_breaking".to_string(), serde_json::json!(true));
                    context.insert(
                        "change_category".to_string(),
                        serde_json::json!("field_type_changed"),
                    );
                    context.insert("service".to_string(), serde_json::json!(service_name));
                    if let Some(method) = method_name {
                        context.insert("method".to_string(), serde_json::json!(method));
                    }
                    context.insert("field_number".to_string(), serde_json::json!(*field_number));
                    context.insert("field_name".to_string(), serde_json::json!(old_field.name()));
                    context.insert(
                        "old_type".to_string(),
                        serde_json::json!(format!("{:?}", old_field.kind())),
                    );
                    context.insert(
                        "new_type".to_string(),
                        serde_json::json!(format!("{:?}", new_field.kind())),
                    );

                    mismatches.push(Mismatch {
                        mismatch_type: MismatchType::TypeMismatch,
                        path: field_path.clone(),
                        method: method_name.map(|s| s.to_string()),
                        expected: Some(format!("Field type: {:?}", old_field.kind())),
                        actual: Some(format!("Field type: {:?}", new_field.kind())),
                        description: format!(
                            "Field {} type changed from {:?} to {:?}",
                            old_field.name(),
                            old_field.kind(),
                            new_field.kind()
                        ),
                        severity: MismatchSeverity::High,
                        confidence: 1.0,
                        context,
                    });
                }

                // Check if cardinality changed (e.g., optional to required - breaking)
                if old_field.cardinality() != new_field.cardinality() {
                    let old_cardinality = old_field.cardinality();
                    let new_cardinality = new_field.cardinality();
                    let is_breaking = matches!(
                        (old_cardinality, new_cardinality),
                        (
                            prost_reflect::Cardinality::Optional
                                | prost_reflect::Cardinality::Repeated,
                            prost_reflect::Cardinality::Required
                        )
                    );

                    let field_path = format!("{}.field_{}", path_prefix, field_number);
                    let mut context = HashMap::new();
                    context.insert("is_additive".to_string(), serde_json::json!(!is_breaking));
                    context.insert("is_breaking".to_string(), serde_json::json!(is_breaking));
                    context.insert(
                        "change_category".to_string(),
                        serde_json::json!("field_cardinality_changed"),
                    );
                    context.insert("service".to_string(), serde_json::json!(service_name));
                    if let Some(method) = method_name {
                        context.insert("method".to_string(), serde_json::json!(method));
                    }
                    context.insert("field_number".to_string(), serde_json::json!(*field_number));
                    context.insert("field_name".to_string(), serde_json::json!(old_field.name()));
                    context.insert(
                        "old_cardinality".to_string(),
                        serde_json::json!(format!("{:?}", old_cardinality)),
                    );
                    context.insert(
                        "new_cardinality".to_string(),
                        serde_json::json!(format!("{:?}", new_cardinality)),
                    );

                    mismatches.push(Mismatch {
                        mismatch_type: if is_breaking {
                            MismatchType::MissingRequiredField
                        } else {
                            MismatchType::SchemaMismatch
                        },
                        path: field_path.clone(),
                        method: method_name.map(|s| s.to_string()),
                        expected: Some(format!("Cardinality: {:?}", old_cardinality)),
                        actual: Some(format!("Cardinality: {:?}", new_cardinality)),
                        description: format!(
                            "Field {} cardinality changed from {:?} to {:?} ({})",
                            old_field.name(),
                            old_cardinality,
                            new_cardinality,
                            if is_breaking {
                                "breaking"
                            } else {
                                "non-breaking"
                            }
                        ),
                        severity: if is_breaking {
                            MismatchSeverity::High
                        } else {
                            MismatchSeverity::Medium
                        },
                        confidence: 1.0,
                        context,
                    });
                }
            }
        }

        Ok(mismatches)
    }
}

#[async_trait::async_trait]
impl ProtocolContract for GrpcContract {
    fn protocol(&self) -> Protocol {
        Protocol::Grpc
    }

    fn contract_id(&self) -> &str {
        &self.contract_id
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn operations(&self) -> Vec<ContractOperation> {
        self.operations_cache.values().cloned().collect()
    }

    fn get_operation(&self, operation_id: &str) -> Option<&ContractOperation> {
        self.operations_cache.get(operation_id)
    }

    async fn diff(
        &self,
        other: &dyn ProtocolContract,
    ) -> Result<ContractDiffResult, ContractError> {
        // Ensure the other contract is also a gRPC contract
        if other.protocol() != Protocol::Grpc {
            return Err(ContractError::UnsupportedProtocol(other.protocol()));
        }

        // Try to downcast to GrpcContract
        // Since we can't use downcast_ref on trait objects, we'll need to use a different approach
        // For now, we'll require that contracts of the same protocol can be compared
        // In a full implementation, we might use a type-erased approach or require
        // contracts to provide a way to access their internal representation

        // This is a limitation of the current design - we need a way to compare
        // contracts of the same protocol type
        Err(ContractError::Other(
            "Direct comparison of GrpcContract instances requires type information. \
             Use GrpcContract::diff_services() for comparing two GrpcContract instances."
                .to_string(),
        ))
    }

    async fn validate(
        &self,
        operation_id: &str,
        request: &ContractRequest,
    ) -> Result<ValidationResult, ContractError> {
        // Check if the operation exists
        let Some(method) = self.methods.get(operation_id) else {
            return Ok(ValidationResult {
                valid: false,
                errors: vec![ValidationError {
                    message: format!("Method {} not found in contract", operation_id),
                    path: Some(operation_id.to_string()),
                    code: Some("METHOD_NOT_FOUND".to_string()),
                }],
                warnings: Vec::new(),
            });
        };

        // Get the input message descriptor for this method
        let input_message = method.input();
        let message_name = input_message.full_name().to_string();
        let field_count = input_message.fields().count();

        // Validate the payload against the protobuf schema
        let mut errors = Vec::new();
        let mut warnings = Vec::new();

        // Try to deserialize the payload as a protobuf message
        // For gRPC, the payload should be a serialized protobuf message
        if request.payload.is_empty() {
            // Empty payload might be valid for methods with no input
            if field_count > 0 {
                // Check if all fields are optional (proto3 has no required fields by default)
                // But we can still validate that the message structure is correct
                warnings.push("Empty payload provided for method with input message".to_string());
            }
        } else {
            // Attempt to deserialize the payload
            // Convert Vec<u8> to bytes::Bytes for prost_reflect
            use bytes::Bytes;
            let payload_bytes = Bytes::from(request.payload.clone());

            // Clone the input_message descriptor since decode takes ownership
            let input_message_clone = input_message;
            match prost_reflect::DynamicMessage::decode(input_message_clone, payload_bytes) {
                Ok(_message) => {
                    // Validate required fields (proto2) or check field presence
                    // In proto3, all fields are optional, but we can still validate types
                    // prost_reflect handles type validation during deserialization
                    // If we got here, the message structure is valid
                    // Field validation is handled by prost_reflect during deserialization
                    // If deserialization succeeded, the types are correct

                    // Check for unknown fields (fields not in the schema)
                    // This is handled by prost_reflect during deserialization
                    // If deserialization succeeded, the message structure is valid
                }
                Err(e) => {
                    // Deserialization failed - this is a validation error
                    errors.push(ValidationError {
                        message: format!(
                            "Failed to deserialize protobuf message: {}. Expected message type: {}",
                            e, message_name
                        ),
                        path: Some(operation_id.to_string()),
                        code: Some("DESERIALIZATION_ERROR".to_string()),
                    });
                }
            }
        }

        // Validate streaming configuration
        if method.is_client_streaming() && !request.metadata.contains_key("streaming") {
            warnings.push(
                "Method is client-streaming but request doesn't indicate streaming".to_string(),
            );
        }

        Ok(ValidationResult {
            valid: errors.is_empty(),
            errors,
            warnings,
        })
    }

    fn get_schema(&self, operation_id: &str) -> Option<serde_json::Value> {
        self.methods.get(operation_id).map(|method| {
            serde_json::json!({
                "input": {
                    "type": method.input().full_name(),
                    "streaming": method.is_client_streaming(),
                },
                "output": {
                    "type": method.output().full_name(),
                    "streaming": method.is_server_streaming(),
                },
            })
        })
    }

    fn to_json(&self) -> Result<serde_json::Value, ContractError> {
        let operations: Vec<serde_json::Value> = self
            .operations()
            .iter()
            .map(|op| {
                serde_json::json!({
                    "id": op.id,
                    "name": op.name,
                    "type": op.operation_type,
                    "input_schema": op.input_schema,
                    "output_schema": op.output_schema,
                })
            })
            .collect();

        Ok(serde_json::json!({
            "contract_id": self.contract_id,
            "version": self.version,
            "protocol": "grpc",
            "services": self.services.keys().collect::<Vec<_>>(),
            "operations": operations,
            "metadata": self.metadata,
        }))
    }
}

/// Helper function to compare two GrpcContract instances
pub fn diff_grpc_contracts(
    old_contract: &GrpcContract,
    new_contract: &GrpcContract,
) -> Result<ContractDiffResult, ContractError> {
    old_contract.diff_services(new_contract)
}

#[cfg(test)]
mod tests {
    use prost::Message as _;
    use prost_types::{FileDescriptorProto, FileDescriptorSet};

    use super::decode_descriptor_set;

    #[test]
    fn test_grpc_contract_creation() {
        // This test would require a sample descriptor set
        // For now, we'll just test that the structure compiles
        // In a full implementation, we'd create a test proto file and compile it
    }

    #[test]
    fn a_descriptor_set_the_library_panics_on_is_refused() {
        use super::GrpcContract;

        // Found by fuzz_protobuf on 2026-12-01 (#1820): prost-reflect reports
        // this set by taking the second file of a set of one.
        const SET: [u8; 16] = [
            0x0a, 0x02, 0x3a, 0x00, 0x0a, 0x0a, 0x88, 0x61, 0x88, 0xda, 0xbb, 0x01, 0x62, 0x00,
            0x3a, 0x00,
        ];
        let refused =
            GrpcContract::from_descriptor_set("orders".to_string(), "1".to_string(), &SET)
                .map(|_| ())
                .unwrap_err();
        assert!(refused.to_string().contains("panicked"), "{refused}");
    }

    /// A descriptor set of files that by name, imports and the positions of the
    /// imports that are public.
    fn descriptor_set(files: &[(&str, &[&str], &[i32])]) -> Vec<u8> {
        let set = FileDescriptorSet {
            file: files
                .iter()
                .map(|(name, imports, public)| FileDescriptorProto {
                    name: Some((*name).to_string()),
                    dependency: imports.iter().map(|imported| (*imported).to_string()).collect(),
                    public_dependency: public.to_vec(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        set.encode_to_vec()
    }

    fn refusal(set: &[u8]) -> String {
        // The pool does not print, so the error is read without `unwrap_err`.
        match decode_descriptor_set(set) {
            Ok(_) => panic!("the set was decoded"),
            Err(refused) => refused,
        }
    }

    #[test]
    fn a_file_that_imports_itself_publicly_is_refused() {
        // Found by fuzz_protobuf on 2026-12-11 (#1834): the file imports itself
        // publicly, which the library follows until the stack overflows.
        const SET: [u8; 110] = [
            0x0a, 0x58, 0x58, 0x5c, 0x58, 0x58, 0x58, 0x58, 0x58, 0x58, 0x58, 0x58, 0x58, 0x58,
            0x58, 0x58, 0x58, 0x58, 0x58, 0x58, 0x50, 0x58, 0x58, 0x58, 0x50, 0x58, 0x58, 0x58,
            0x58, 0x58, 0x50, 0x58, 0x0a, 0x04, 0x2a, 0x02, 0x12, 0x12, 0x1a, 0x04, 0x2a, 0x02,
            0x12, 0x12, 0x1a, 0x04, 0x2a, 0x02, 0x58, 0x58, 0x58, 0x58, 0x58, 0x58, 0x58, 0x58,
            0x68, 0x68, 0x68, 0x68, 0x68, 0x48, 0x50, 0x00, 0x80, 0x68, 0x68, 0x58, 0x58, 0x58,
            0x58, 0x58, 0x68, 0x68, 0x68, 0x68, 0x68, 0x68, 0x95, 0x5d, 0x68, 0x68, 0x68, 0x68,
            0x68, 0x68, 0x70, 0x68, 0x68, 0x68, 0x58, 0x58, 0x58, 0x58, 0x50, 0x58, 0x58, 0x58,
            0x68, 0x68, 0x68, 0x60, 0x95, 0x68, 0x68, 0x68, 0x68, 0x68, 0x68, 0x08,
        ];
        assert!(refusal(&SET).contains("ring of public imports"), "{}", refusal(&SET));

        let set = descriptor_set(&[("a.proto", &["a.proto"], &[0])]);
        assert_eq!(
            refusal(&set),
            "the descriptor set has a ring of public imports: a.proto -> a.proto"
        );
    }

    #[test]
    fn files_that_import_each_other_publicly_are_refused() {
        let set = descriptor_set(&[
            ("a.proto", &["b.proto"], &[0]),
            ("b.proto", &["a.proto"], &[0]),
        ]);
        assert_eq!(
            refusal(&set),
            "the descriptor set has a ring of public imports: a.proto -> b.proto -> a.proto"
        );

        // The ring is found whichever file the set lists first.
        let set = descriptor_set(&[
            ("c.proto", &["a.proto"], &[]),
            ("a.proto", &["b.proto"], &[0]),
            ("b.proto", &["a.proto"], &[0]),
        ]);
        assert_eq!(
            refusal(&set),
            "the descriptor set has a ring of public imports: a.proto -> b.proto -> a.proto"
        );

        let set = descriptor_set(&[("", &[""], &[0])]);
        assert_eq!(refusal(&set), "the descriptor set has a ring of public imports: \"\" -> \"\"");
    }

    #[test]
    fn imports_that_form_no_ring_of_public_ones_are_decoded() {
        // A file that imports itself, but not publicly.
        let set = descriptor_set(&[("a.proto", &["a.proto"], &[])]);
        assert_eq!(decode_descriptor_set(&set).unwrap().files().count(), 1);

        // Two files that import each other, only one of them publicly.
        let set = descriptor_set(&[
            ("a.proto", &["b.proto"], &[]),
            ("b.proto", &["a.proto"], &[0]),
        ]);
        assert_eq!(decode_descriptor_set(&set).unwrap().files().count(), 2);

        // Public imports in a line.
        let set = descriptor_set(&[
            ("c.proto", &[], &[]),
            ("b.proto", &["c.proto"], &[0]),
            ("a.proto", &["b.proto", "c.proto"], &[0, 1]),
        ]);
        let pool = decode_descriptor_set(&set).unwrap();
        assert_eq!(pool.files().count(), 3);
        assert_eq!(pool.get_file_by_name("a.proto").unwrap().public_dependencies().count(), 2);

        // An import that is public by a position out of range is left to the library.
        let set = descriptor_set(&[("a.proto", &[], &[3])]);
        assert!(refusal(&set).contains("import index"), "{}", refusal(&set));
    }
}
