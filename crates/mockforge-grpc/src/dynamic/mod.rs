//! Dynamic gRPC service discovery and registration
//!
//! This module provides functionality to dynamically discover and register
//! gRPC services from proto files, making the gRPC mock system flexible
//! for different applications and developers.

pub mod http_bridge;
pub mod passthrough;
pub mod proto_parser;
pub mod router;
pub mod service_generator;

use crate::reflection::{MockReflectionProxy, ProxyConfig};
use proto_parser::ProtoParser;
use service_generator::DynamicGrpcService;
use std::collections::HashMap;
use std::sync::Arc;
use tonic::transport::Server;
use tonic_reflection::server::Builder as ReflectionBuilder;
use tracing::*;

/// TLS configuration for gRPC server
#[derive(Debug, Clone)]
pub struct GrpcTlsConfig {
    /// Path to the TLS certificate file (PEM format)
    pub cert_path: String,
    /// Path to the TLS private key file (PEM format)
    pub key_path: String,
    /// Optional path to CA certificate for client certificate verification (mTLS)
    pub client_ca_path: Option<String>,
}

impl GrpcTlsConfig {
    /// Create a new TLS configuration
    pub fn new(cert_path: impl Into<String>, key_path: impl Into<String>) -> Self {
        Self {
            cert_path: cert_path.into(),
            key_path: key_path.into(),
            client_ca_path: None,
        }
    }

    /// Create TLS configuration with mutual TLS (client certificate verification)
    pub fn with_mtls(
        cert_path: impl Into<String>,
        key_path: impl Into<String>,
        client_ca_path: impl Into<String>,
    ) -> Self {
        Self {
            cert_path: cert_path.into(),
            key_path: key_path.into(),
            client_ca_path: Some(client_ca_path.into()),
        }
    }

    /// Create TLS configuration from environment variables
    ///
    /// Uses:
    /// - GRPC_TLS_CERT: Path to certificate file
    /// - GRPC_TLS_KEY: Path to private key file
    /// - GRPC_TLS_CLIENT_CA: Optional path to client CA for mTLS
    pub fn from_env() -> Option<Self> {
        let cert_path = std::env::var("GRPC_TLS_CERT").ok()?;
        let key_path = std::env::var("GRPC_TLS_KEY").ok()?;
        let client_ca_path = std::env::var("GRPC_TLS_CLIENT_CA").ok();

        Some(Self {
            cert_path,
            key_path,
            client_ca_path,
        })
    }
}

/// Configuration for dynamic gRPC service discovery
#[derive(Debug, Clone)]
pub struct DynamicGrpcConfig {
    /// Directory containing proto files
    pub proto_dir: String,
    /// Whether to enable reflection
    pub enable_reflection: bool,
    /// Services to exclude from discovery
    pub excluded_services: Vec<String>,
    /// HTTP bridge configuration
    pub http_bridge: Option<http_bridge::HttpBridgeConfig>,
    /// TLS configuration (None for plaintext)
    pub tls: Option<GrpcTlsConfig>,
    /// Per-method response overrides. Populated by callers translating from
    /// `mockforge_core::config::GrpcConfig`.
    pub overrides: Vec<mockforge_core::config::GrpcOverride>,
    /// The real service that calls to methods which are not mocked are sent
    /// to, such as `http://localhost:50051`. With none, those calls are
    /// answered with `UNIMPLEMENTED`.
    pub passthrough: Option<String>,
}

impl Default for DynamicGrpcConfig {
    fn default() -> Self {
        Self {
            proto_dir: "proto".to_string(),
            enable_reflection: false,
            excluded_services: Vec::new(),
            overrides: Vec::new(),
            passthrough: None,
            http_bridge: Some(http_bridge::HttpBridgeConfig {
                enabled: true,
                ..Default::default()
            }),
            // Check for TLS configuration from environment
            tls: GrpcTlsConfig::from_env(),
        }
    }
}

impl DynamicGrpcConfig {
    /// The configuration of the server `mockforge serve` starts, from the
    /// `grpc` section of the configuration file.
    ///
    /// The directory of the proto files, the overrides, TLS and the passthrough
    /// target are the ones of the file. Without `proto_dir` there the directory
    /// is `proto`, and without `tls` there TLS comes from `GRPC_TLS_CERT`,
    /// `GRPC_TLS_KEY` and `GRPC_TLS_CLIENT_CA` in the environment, as by
    /// [`Self::default`].
    pub fn from_config(grpc: &mockforge_core::config::GrpcConfig) -> Self {
        Self {
            proto_dir: grpc.proto_dir.clone().unwrap_or_else(|| Self::default().proto_dir),
            overrides: grpc.overrides.clone(),
            passthrough: grpc.passthrough.clone(),
            tls: grpc
                .tls
                .as_ref()
                .map(|tls| GrpcTlsConfig::new(tls.cert_path.clone(), tls.key_path.clone()))
                .or_else(GrpcTlsConfig::from_env),
            ..Self::default()
        }
    }
}

/// A registry of discovered gRPC services
#[derive(Clone)]
pub struct ServiceRegistry {
    /// Map of service names to their implementations
    services: HashMap<String, Arc<DynamicGrpcService>>,
    /// Descriptor pool containing parsed proto definitions
    descriptor_pool: prost_reflect::DescriptorPool,
    /// Per-method override rules from config; the router checks these before
    /// falling through to smart-mock generation.
    overrides: Arc<Vec<mockforge_core::config::GrpcOverride>>,
}

impl Default for ServiceRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ServiceRegistry {
    /// Get the descriptor pool
    pub fn descriptor_pool(&self) -> &prost_reflect::DescriptorPool {
        &self.descriptor_pool
    }

    /// Create a new service registry
    pub fn new() -> Self {
        Self {
            services: HashMap::new(),
            descriptor_pool: prost_reflect::DescriptorPool::new(),
            overrides: Arc::new(Vec::new()),
        }
    }

    /// Create a service registry with a descriptor pool
    pub fn with_descriptor_pool(descriptor_pool: prost_reflect::DescriptorPool) -> Self {
        Self {
            services: HashMap::new(),
            descriptor_pool,
            overrides: Arc::new(Vec::new()),
        }
    }

    /// Replace the override list with `overrides`. Typically called once at
    /// server start with the rules from `GrpcConfig::overrides`.
    pub fn set_overrides(&mut self, overrides: Vec<mockforge_core::config::GrpcOverride>) {
        self.overrides = Arc::new(overrides);
    }

    /// Get the configured override list.
    pub fn overrides(&self) -> &[mockforge_core::config::GrpcOverride] {
        self.overrides.as_ref()
    }

    /// Whether the proto files hold this method of this service, so that a
    /// mock answers it.
    pub fn is_mocked(&self, service_name: &str, method_name: &str) -> bool {
        self.get(service_name).is_some_and(|service| {
            service.service().methods.iter().any(|method| method.name == method_name)
        })
    }

    /// Set the descriptor pool (useful when building registry incrementally)
    pub fn set_descriptor_pool(&mut self, pool: prost_reflect::DescriptorPool) {
        self.descriptor_pool = pool;
    }

    /// Register a service implementation
    pub fn register(&mut self, name: String, service: DynamicGrpcService) {
        self.services.insert(name, Arc::new(service));
    }

    /// Get a service by name
    pub fn get(&self, name: &str) -> Option<&Arc<DynamicGrpcService>> {
        self.services.get(name)
    }

    /// List all registered service names
    pub fn service_names(&self) -> Vec<String> {
        self.services.keys().cloned().collect()
    }
}

/// Discover and register services from proto files
pub async fn discover_services(
    config: &DynamicGrpcConfig,
) -> Result<ServiceRegistry, Box<dyn std::error::Error + Send + Sync>> {
    use std::time::Instant;

    let discovery_start = Instant::now();
    info!("Discovering gRPC services from proto directory: {}", config.proto_dir);

    // Parse proto files
    let parse_start = Instant::now();
    let mut parser = ProtoParser::new();
    parser.parse_directory(&config.proto_dir).await?;
    let parse_duration = parse_start.elapsed();
    info!("Proto file parsing completed (took {:?})", parse_duration);

    // Create registry with the descriptor pool from the parser
    let registry_start = Instant::now();
    let mut registry = ServiceRegistry::new();
    // Extract services from parser and move descriptor pool
    let services = parser.services().clone();
    let descriptor_pool = parser.into_pool();

    registry.set_descriptor_pool(descriptor_pool);
    if !config.overrides.is_empty() {
        info!("Loaded {} gRPC method override rule(s) from config", config.overrides.len());
        registry.set_overrides(config.overrides.clone());
    }
    let registry_duration = registry_start.elapsed();
    debug!("Registry creation completed (took {:?})", registry_duration);

    // Create dynamic services from parsed proto definitions
    let service_reg_start = Instant::now();
    for (service_name, proto_service) in services {
        // Skip excluded services
        if config.excluded_services.contains(&service_name) {
            info!("Skipping excluded service: {}", service_name);
            continue;
        }

        // Create dynamic service
        let dynamic_service = DynamicGrpcService::new(proto_service.clone(), None);
        registry.register(service_name.clone(), dynamic_service);

        debug!("Registered service: {}", service_name);
    }
    let service_reg_duration = service_reg_start.elapsed();
    info!(
        "Service registration completed for {} services (took {:?})",
        registry.service_names().len(),
        service_reg_duration
    );

    let total_discovery_duration = discovery_start.elapsed();
    info!("Service discovery completed (total time: {:?})", total_discovery_duration);
    Ok(registry)
}

/// Start a dynamic gRPC server on the configured bind port
///
/// The listener is bound on every interface (`0.0.0.0`). A caller that binds
/// its own, on the address of its configuration, hands it to
/// [`start_dynamic_server_with_listener`], as `mockforge serve` does.
pub async fn start_dynamic_server(
    port: u16,
    config: DynamicGrpcConfig,
    latency_profile: Option<mockforge_foundation::latency::LatencyProfile>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let listener =
        tokio::net::TcpListener::bind(mockforge_core::wildcard_socket_addr(port)).await?;
    start_dynamic_server_with_listener(listener, config, latency_profile).await
}

/// Start a dynamic server using a listener already reserved by its owner.
///
/// The listener remains bound throughout discovery and TLS setup. This lets
/// embedded callers use port zero without a release-and-rebind window.
pub async fn start_dynamic_server_with_listener(
    listener: tokio::net::TcpListener,
    config: DynamicGrpcConfig,
    latency_profile: Option<mockforge_foundation::latency::LatencyProfile>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use std::time::Instant;

    let startup_start = Instant::now();

    #[cfg(feature = "data-faker")]
    mockforge_data::provider::register_core_faker_provider();

    let _latency_injector = latency_profile.map(|profile| {
        mockforge_foundation::latency::LatencyInjector::new(profile, Default::default())
    });

    // Discover services
    let registry = discover_services(&config).await?;
    let registry_arc = Arc::new(registry);

    // Connect, lazily, to the real service that takes what is not mocked
    let passthrough = match config.passthrough.as_deref().map(str::trim) {
        Some(target) if !target.is_empty() => {
            let passthrough = passthrough::Passthrough::new(target)
                .map_err(Box::<dyn std::error::Error + Send + Sync>::from)?;
            info!(
                target = passthrough.target(),
                "Calls to methods that are not mocked go to this passthrough target"
            );
            Some(Arc::new(passthrough))
        }
        _ => None,
    };

    // Use shared server utilities for consistent address creation
    let addr = listener.local_addr()?;
    info!(
        "Dynamic server listening on {} with {} services",
        addr,
        registry_arc.service_names().len()
    );

    // Create proxy configuration
    let proxy_config = ProxyConfig::default();

    // Create mock reflection proxy
    let reflection_start = Instant::now();
    let mock_proxy = MockReflectionProxy::new(proxy_config, registry_arc.clone()).await?;
    let reflection_duration = reflection_start.elapsed();
    info!("gRPC reflection proxy created (took {:?})", reflection_duration);

    let total_startup_duration = startup_start.elapsed();
    info!("gRPC server startup completed (total time: {:?})", total_startup_duration);

    // Start HTTP server (bridge) if enabled
    // Currently, just start the gRPC server directly
    // HTTP bridge functionality is disabled
    start_grpc_only_server(listener, &config, registry_arc.clone(), mock_proxy, passthrough)
        .await?;

    // HTTP bridge is disabled, no server handle to wait for

    Ok(())
}

/// Start a gRPC-only server (for backward compatibility)
pub async fn start_dynamic_grpc_server(
    port: u16,
    config: DynamicGrpcConfig,
    latency_profile: Option<mockforge_foundation::latency::LatencyProfile>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // Disable HTTP bridge
    let mut grpc_only_config = config;
    grpc_only_config.http_bridge = None;

    start_dynamic_server(port, grpc_only_config, latency_profile).await
}

/// Start the gRPC-only server implementation
async fn start_grpc_only_server(
    listener: tokio::net::TcpListener,
    config: &DynamicGrpcConfig,
    registry_arc: Arc<ServiceRegistry>,
    _mock_proxy: MockReflectionProxy,
    passthrough: Option<Arc<passthrough::Passthrough>>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use tonic::transport::{Certificate, Identity, ServerTlsConfig};

    // Create server builder with optional TLS
    let mut server_builder = if let Some(tls_config) = &config.tls {
        info!("Configuring gRPC server with TLS");

        // Read certificate and key files
        let cert = tokio::fs::read(&tls_config.cert_path).await.map_err(|e| {
            error!("Failed to read TLS certificate from {}: {}", tls_config.cert_path, e);
            Box::<dyn std::error::Error + Send + Sync>::from(format!(
                "Failed to read TLS certificate: {}",
                e
            ))
        })?;

        let key = tokio::fs::read(&tls_config.key_path).await.map_err(|e| {
            error!("Failed to read TLS key from {}: {}", tls_config.key_path, e);
            Box::<dyn std::error::Error + Send + Sync>::from(format!(
                "Failed to read TLS key: {}",
                e
            ))
        })?;

        let identity = Identity::from_pem(cert, key);

        let mut tls = ServerTlsConfig::new().identity(identity);

        // Add client CA for mTLS if configured
        if let Some(client_ca_path) = &tls_config.client_ca_path {
            info!("Configuring mutual TLS (mTLS) with client certificate verification");
            let client_ca = tokio::fs::read(client_ca_path).await.map_err(|e| {
                error!("Failed to read client CA from {}: {}", client_ca_path, e);
                Box::<dyn std::error::Error + Send + Sync>::from(format!(
                    "Failed to read client CA: {}",
                    e
                ))
            })?;
            tls = tls.client_ca_root(Certificate::from_pem(client_ca));
        }

        Server::builder().tls_config(tls).map_err(|e| {
            error!("Failed to configure TLS: {}", e);
            Box::<dyn std::error::Error + Send + Sync>::from(format!(
                "Failed to configure TLS: {}",
                e
            ))
        })?
    } else {
        info!("gRPC server running in plaintext mode (no TLS configured)");
        Server::builder()
    };

    use std::net::SocketAddr;

    let grpc_addr: SocketAddr = listener.local_addr()?;

    // Log discovered services
    info!(
        "Starting gRPC server on {} with {} discovered services",
        grpc_addr,
        registry_arc.service_names().len()
    );
    for service_name in registry_arc.service_names() {
        info!("  - Dynamic service: {}", service_name);
    }

    // Build the built-in Greeter service
    use crate::generated::greeter_server::{Greeter, GreeterServer};
    use crate::generated::{HelloReply, HelloRequest};
    use tonic::{Request, Response, Status};

    #[derive(Debug, Default)]
    struct MockGreeterService;

    use futures::StreamExt;
    use std::pin::Pin;
    use tokio_stream::wrappers::ReceiverStream;

    #[tonic::async_trait]
    impl Greeter for MockGreeterService {
        type SayHelloStreamStream =
            Pin<Box<dyn futures::Stream<Item = Result<HelloReply, Status>> + Send>>;
        type ChatStream = Pin<Box<dyn futures::Stream<Item = Result<HelloReply, Status>> + Send>>;

        async fn say_hello(
            &self,
            request: Request<HelloRequest>,
        ) -> Result<Response<HelloReply>, Status> {
            info!("gRPC say_hello request: {:?}", request);
            let req = request.into_inner();
            let reply = HelloReply {
                message: format!("Hello {}! This is a mock response from MockForge", req.name),
                metadata: None,
                items: vec![],
            };
            Ok(Response::new(reply))
        }

        async fn say_hello_stream(
            &self,
            request: Request<HelloRequest>,
        ) -> Result<Response<Self::SayHelloStreamStream>, Status> {
            info!("gRPC say_hello_stream request: {:?}", request);
            let name = request.into_inner().name;
            let (tx, rx) = tokio::sync::mpsc::channel(128);
            tokio::spawn(async move {
                for i in 1..=5 {
                    let reply = HelloReply {
                        message: format!(
                            "Hello {}! Stream message {} of 5 from MockForge",
                            name, i
                        ),
                        metadata: None,
                        items: vec![],
                    };
                    if tx.send(Ok(reply)).await.is_err() {
                        break;
                    }
                    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
                }
            });
            let stream = ReceiverStream::new(rx);
            Ok(Response::new(Box::pin(stream) as Self::SayHelloStreamStream))
        }

        async fn say_hello_client_stream(
            &self,
            request: Request<tonic::Streaming<HelloRequest>>,
        ) -> Result<Response<HelloReply>, Status> {
            info!("gRPC say_hello_client_stream started");
            let mut stream = request.into_inner();
            let mut names = Vec::new();
            let mut count = 0;
            while let Some(req) = stream.next().await {
                match req {
                    Ok(hello_request) => {
                        names.push(hello_request.name);
                        count += 1;
                    }
                    Err(e) => {
                        error!("Error receiving client stream message: {}", e);
                        return Err(Status::internal(format!("Stream error: {}", e)));
                    }
                }
            }
            let message = if names.is_empty() {
                "Hello! No names received in the stream.".to_string()
            } else {
                format!(
                    "Hello {}! Received {} messages from MockForge client stream.",
                    names.join(", "),
                    count
                )
            };
            Ok(Response::new(HelloReply {
                message,
                metadata: None,
                items: vec![],
            }))
        }

        async fn chat(
            &self,
            request: Request<tonic::Streaming<HelloRequest>>,
        ) -> Result<Response<Self::ChatStream>, Status> {
            info!("gRPC chat (bidirectional streaming) started");
            let mut stream = request.into_inner();
            let (tx, rx) = tokio::sync::mpsc::channel(128);
            tokio::spawn(async move {
                let mut message_count = 0;
                while let Some(req) = stream.next().await {
                    match req {
                        Ok(hello_request) => {
                            message_count += 1;
                            let reply = HelloReply {
                                message: format!(
                                    "Chat response {}: Hello {}! from MockForge",
                                    message_count, hello_request.name
                                ),
                                metadata: None,
                                items: vec![],
                            };
                            if tx.send(Ok(reply)).await.is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            error!("Chat stream error: {}", e);
                            let _ = tx
                                .send(Err(Status::internal(format!("Stream error: {}", e))))
                                .await;
                            break;
                        }
                    }
                }
                info!("Chat session ended after {} messages", message_count);
            });
            let output_stream = ReceiverStream::new(rx);
            Ok(Response::new(Box::pin(output_stream) as Self::ChatStream))
        }
    }

    // Build tonic Routes with built-in services
    let mut routes_builder = tonic::service::RoutesBuilder::default();
    routes_builder.add_service(GreeterServer::new(MockGreeterService));
    info!("Registered built-in Greeter service");

    // Add reflection service if enabled
    if config.enable_reflection {
        let encoded_fd_set = registry_arc.descriptor_pool().encode_to_vec();
        let reflection_service = ReflectionBuilder::configure()
            .register_encoded_file_descriptor_set(&encoded_fd_set)
            .build_v1()
            .map_err(|e| {
                error!("Failed to build reflection service: {}", e);
                Box::<dyn std::error::Error + Send + Sync>::from(format!(
                    "Failed to build reflection service: {}",
                    e
                ))
            })?;
        routes_builder.add_service(reflection_service);
        info!("gRPC reflection service enabled");
    }

    // Convert to axum router and add dynamic service fallback
    let registry_for_fallback = registry_arc.clone();
    let passthrough_for_fallback = passthrough;
    let axum_router =
        routes_builder
            .routes()
            .into_axum_router()
            .fallback(move |req: axum::extract::Request| {
                let registry = registry_for_fallback.clone();
                let passthrough = passthrough_for_fallback.clone();
                async move {
                    let path = req.uri().path().to_string();
                    if let Some((service_name, method_name)) = router::parse_grpc_path(&path) {
                        // A method the proto files do not hold goes to the real service, when one is configured.
                        if let Some(passthrough) = passthrough
                            .as_ref()
                            .filter(|_| !registry.is_mocked(service_name, method_name))
                        {
                            debug!(
                                "gRPC passthrough: {}/{} is not mocked",
                                service_name, method_name
                            );
                            return passthrough.forward(req, service_name, method_name).await;
                        }

                        // Collect the request body (limit to 4MB)
                        let body = axum::body::to_bytes(req.into_body(), 4 * 1024 * 1024)
                            .await
                            .unwrap_or_default();

                        return match router::handle_dynamic_grpc_request(
                            &registry,
                            service_name,
                            method_name,
                            body,
                        )
                        .await
                        {
                            Ok(response) => response,
                            Err(status) => router::create_grpc_error_response(status),
                        };
                    }
                    router::create_grpc_error_response(Status::unimplemented("Unknown path"))
                }
            });

    // Convert back to tonic Routes and serve with the configured server
    let routes = tonic::service::Routes::from(axum_router);
    server_builder
        .add_routes(routes)
        .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
        .await?;

    info!("gRPC server stopped");
    Ok(())
}

// start_combined_server removed - was a stub that was never implemented

#[cfg(test)]
mod tests {
    use super::DynamicGrpcConfig;
    use mockforge_core::config::{GrpcConfig, GrpcOverride, GrpcOverrideResponse, TlsConfig};
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[test]
    fn test_module_compiles() {
        // Verify this module's types and imports are valid
    }

    /// The `grpc` section of the configuration file gives the server its
    /// directory of proto files, its overrides, its TLS and its passthrough
    /// target. `mockforge serve` passed none of them before.
    #[test]
    fn the_configuration_file_gives_the_directory_the_overrides_tls_and_the_target() {
        let grpc = GrpcConfig {
            proto_dir: Some("my-protos".to_string()),
            overrides: vec![GrpcOverride {
                service: "Greeter".to_string(),
                method: "SayHello".to_string(),
                r#match: HashMap::new(),
                response: GrpcOverrideResponse::default(),
            }],
            tls: Some(TlsConfig {
                cert_path: "server.crt".to_string(),
                key_path: "server.key".to_string(),
            }),
            passthrough: Some("http://localhost:50052".to_string()),
            ..Default::default()
        };

        let config = DynamicGrpcConfig::from_config(&grpc);
        assert_eq!(config.proto_dir, "my-protos");
        assert_eq!(config.overrides.len(), 1);
        assert_eq!(config.passthrough.as_deref(), Some("http://localhost:50052"));
        let tls = config.tls.expect("the TLS of the file");
        assert_eq!((tls.cert_path.as_str(), tls.key_path.as_str()), ("server.crt", "server.key"));
        assert_eq!(tls.client_ca_path, None);
    }

    /// Without a directory or TLS in the file the defaults hold: `proto`, and
    /// the `GRPC_TLS_*` variables of the environment. TLS in the file wins
    /// over them.
    #[test]
    fn without_them_in_the_file_the_defaults_hold_and_the_file_wins_over_the_environment() {
        // Only this test sets GRPC_TLS_CERT and GRPC_TLS_KEY.
        static ENV: Mutex<()> = Mutex::new(());
        let _held = ENV.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

        let bare = DynamicGrpcConfig::from_config(&GrpcConfig::default());
        assert_eq!(bare.proto_dir, "proto");
        assert!(bare.overrides.is_empty());
        assert_eq!(bare.passthrough, None);
        assert!(bare.tls.is_none());

        std::env::set_var("GRPC_TLS_CERT", "env.crt");
        std::env::set_var("GRPC_TLS_KEY", "env.key");
        let from_env = DynamicGrpcConfig::from_config(&GrpcConfig::default());
        let tls = from_env.tls.expect("TLS from the environment");

        let grpc = GrpcConfig {
            tls: Some(TlsConfig {
                cert_path: "file.crt".to_string(),
                key_path: "file.key".to_string(),
            }),
            ..Default::default()
        };
        let from_file = DynamicGrpcConfig::from_config(&grpc);
        std::env::remove_var("GRPC_TLS_CERT");
        std::env::remove_var("GRPC_TLS_KEY");

        assert_eq!((tls.cert_path.as_str(), tls.key_path.as_str()), ("env.crt", "env.key"));
        assert_eq!(tls.client_ca_path, None);
        let tls = from_file.tls.expect("the TLS of the file");
        assert_eq!((tls.cert_path.as_str(), tls.key_path.as_str()), ("file.crt", "file.key"));
    }
}
