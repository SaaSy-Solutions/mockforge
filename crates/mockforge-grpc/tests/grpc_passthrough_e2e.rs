//! End-to-end, over the wire: calls to methods that are not mocked go to a real gRPC service (#1875).
//!
//! The real service answers under the name `real.Greeter`, which no proto file of MockForge holds.
//! The built-in Greeter of the mock is no use here: it owns its path, so a call to it never reaches
//! the fallback that passes through.

use futures::{Stream, StreamExt};
use mockforge_grpc::dynamic::DynamicGrpcConfig;
use mockforge_grpc::generated::{HelloReply, HelloRequest};
use std::pin::Pin;
use std::str::FromStr as _;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tonic::server::{
    ClientStreamingService, ServerStreamingService, StreamingService, UnaryService,
};
use tonic::transport::{Endpoint, Server};
use tonic::{Request, Response, Status, Streaming};
use tonic_prost::ProstCodec;

const SERVICE: &str = "real.Greeter";
/// The pause the real service leaves between the messages of a stream
const STREAM_GAP: Duration = Duration::from_millis(250);

type ReplyStream = Pin<Box<dyn Stream<Item = Result<HelloReply, Status>> + Send>>;
type Client = tonic::client::Grpc<tonic::transport::Channel>;

fn reply(text: &str) -> HelloReply {
    HelloReply {
        message: text.to_string(),
        ..Default::default()
    }
}

fn named(name: &str) -> HelloRequest {
    HelloRequest {
        name: name.to_string(),
        ..Default::default()
    }
}

/// The metadata a request carries under `name`, or `none`.
fn metadata(request: &Request<HelloRequest>, name: &str) -> String {
    request
        .metadata()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("none")
        .to_string()
}

fn path(method: &str) -> http::uri::PathAndQuery {
    http::uri::PathAndQuery::from_str(&format!("/{SERVICE}/{method}")).expect("a valid path")
}

/// The codec of a client of the service, which encodes requests and decodes answers.
fn codec() -> ProstCodec<HelloRequest, HelloReply> {
    ProstCodec::default()
}

/// The codec of the service, which decodes requests and encodes answers.
fn server_codec() -> ProstCodec<HelloReply, HelloRequest> {
    ProstCodec::default()
}

fn proto_dir() -> String {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("proto")
        .to_string_lossy()
        .into_owned()
}

/// What the real service answers, written so that nothing of it can be mistaken for a mock.
#[derive(Debug, Default)]
struct Real;

impl Real {
    async fn say_hello(
        &self,
        request: Request<HelloRequest>,
    ) -> Result<Response<HelloReply>, Status> {
        let tenant = metadata(&request, "x-tenant");
        let name = request.into_inner().name;
        if name == "missing" {
            // The status of this answer travels in its metadata headers, with no message after them.
            return Err(Status::not_found(format!("no one is called {name}")));
        }
        let mut response = Response::new(reply(&format!("real: {name} (tenant {tenant})")));
        response
            .metadata_mut()
            .insert("x-served-by", "real".parse().expect("a valid header value"));
        Ok(response)
    }

    async fn say_hello_stream(
        &self,
        request: Request<HelloRequest>,
    ) -> Result<Response<ReplyStream>, Status> {
        let name = request.into_inner().name;
        let messages =
            (1..=3).map(move |index| Ok(reply(&format!("real stream {index} of 3 for {name}"))));
        // A pause between the messages, so that a test can tell a stream that arrives while it is
        // open from one that was buffered whole.
        let stream =
            tokio_stream::StreamExt::then(tokio_stream::iter(messages), |message| async move {
                tokio::time::sleep(STREAM_GAP).await;
                message
            });
        Ok(Response::new(Box::pin(stream)))
    }

    async fn say_hello_client_stream(
        &self,
        request: Request<Streaming<HelloRequest>>,
    ) -> Result<Response<HelloReply>, Status> {
        let mut names = Vec::new();
        let mut stream = request.into_inner();
        while let Some(request) = stream.next().await {
            names.push(request?.name);
        }
        Ok(Response::new(reply(&format!(
            "real: {} names: {}",
            names.len(),
            names.join(", ")
        ))))
    }

    async fn chat(
        &self,
        request: Request<Streaming<HelloRequest>>,
    ) -> Result<Response<ReplyStream>, Status> {
        let echoes = request
            .into_inner()
            .map(|request| Ok(reply(&format!("real echo {}", request?.name))));
        Ok(Response::new(Box::pin(echoes)))
    }
}

/// The handlers of the real service, in the shape `tonic::server::Grpc` calls them.
struct SayHello(Arc<Real>);

impl UnaryService<HelloRequest> for SayHello {
    type Response = HelloReply;
    type Future = tonic::codegen::BoxFuture<Response<HelloReply>, Status>;

    fn call(&mut self, request: Request<HelloRequest>) -> Self::Future {
        let real = Arc::clone(&self.0);
        Box::pin(async move { real.say_hello(request).await })
    }
}

struct SayHelloStream(Arc<Real>);

impl ServerStreamingService<HelloRequest> for SayHelloStream {
    type Response = HelloReply;
    type ResponseStream = ReplyStream;
    type Future = tonic::codegen::BoxFuture<Response<ReplyStream>, Status>;

    fn call(&mut self, request: Request<HelloRequest>) -> Self::Future {
        let real = Arc::clone(&self.0);
        Box::pin(async move { real.say_hello_stream(request).await })
    }
}

struct SayHelloClientStream(Arc<Real>);

impl ClientStreamingService<HelloRequest> for SayHelloClientStream {
    type Response = HelloReply;
    type Future = tonic::codegen::BoxFuture<Response<HelloReply>, Status>;

    fn call(&mut self, request: Request<Streaming<HelloRequest>>) -> Self::Future {
        let real = Arc::clone(&self.0);
        Box::pin(async move { real.say_hello_client_stream(request).await })
    }
}

struct Chat(Arc<Real>);

impl StreamingService<HelloRequest> for Chat {
    type Response = HelloReply;
    type ResponseStream = ReplyStream;
    type Future = tonic::codegen::BoxFuture<Response<ReplyStream>, Status>;

    fn call(&mut self, request: Request<Streaming<HelloRequest>>) -> Self::Future {
        let real = Arc::clone(&self.0);
        Box::pin(async move { real.chat(request).await })
    }
}

/// The real service on the wire, routed by path as the code `tonic` generates routes it.
#[derive(Clone)]
struct RealServer {
    inner: Arc<Real>,
}

impl tonic::server::NamedService for RealServer {
    const NAME: &'static str = SERVICE;
}

impl tonic::codegen::Service<http::Request<tonic::body::Body>> for RealServer {
    type Response = http::Response<tonic::body::Body>;
    type Error = std::convert::Infallible;
    type Future = tonic::codegen::BoxFuture<Self::Response, Self::Error>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: http::Request<tonic::body::Body>) -> Self::Future {
        let real = Arc::clone(&self.inner);
        match req.uri().path() {
            "/real.Greeter/SayHello" => Box::pin(async move {
                let mut grpc = tonic::server::Grpc::new(server_codec());
                Ok(grpc.unary(SayHello(real), req).await)
            }),
            "/real.Greeter/SayHelloStream" => Box::pin(async move {
                let mut grpc = tonic::server::Grpc::new(server_codec());
                Ok(grpc.server_streaming(SayHelloStream(real), req).await)
            }),
            "/real.Greeter/SayHelloClientStream" => Box::pin(async move {
                let mut grpc = tonic::server::Grpc::new(server_codec());
                Ok(grpc.client_streaming(SayHelloClientStream(real), req).await)
            }),
            "/real.Greeter/Chat" => Box::pin(async move {
                let mut grpc = tonic::server::Grpc::new(server_codec());
                Ok(grpc.streaming(Chat(real), req).await)
            }),
            _ => Box::pin(async move {
                Ok(http::Response::builder()
                    .status(200)
                    .header("grpc-status", tonic::Code::Unimplemented as i32)
                    .body(tonic::body::Body::empty())
                    .expect("a response with a status and no message"))
            }),
        }
    }
}

/// Start the real service on a free port, and return where it listens.
async fn spawn_real() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let port = listener.local_addr().expect("the address").port();
    tokio::spawn(async move {
        Server::builder()
            .add_service(RealServer {
                inner: Arc::new(Real),
            })
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
            .await
            .expect("the real service serves");
    });
    format!("http://127.0.0.1:{port}")
}

/// Poll until something accepts TCP connections on the port, or panic after `max`.
async fn wait_for_port(port: u16, max: Duration) {
    let deadline = tokio::time::Instant::now() + max;
    while tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err() {
        assert!(tokio::time::Instant::now() < deadline, "nothing listens on 127.0.0.1:{port}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Start MockForge on a free port with the given passthrough target, and return where it listens.
///
/// The request log is made first: it is one for the whole process, and a call that is logged before
/// anything has made it is dropped.
async fn spawn_mock(passthrough: Option<String>) -> String {
    mockforge_core::init_global_logger(1000);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let port = listener.local_addr().expect("the address").port();
    let config = DynamicGrpcConfig {
        proto_dir: proto_dir(),
        enable_reflection: false,
        excluded_services: Vec::new(),
        overrides: Vec::new(),
        passthrough,
        http_bridge: None,
        tls: None,
    };
    tokio::spawn(async move {
        mockforge_grpc::start_with_listener(listener, None, config)
            .await
            .expect("MockForge serves");
    });
    wait_for_port(port, Duration::from_secs(10)).await;
    format!("http://127.0.0.1:{port}")
}

async fn connect(url: &str) -> Client {
    let channel = Endpoint::from_shared(url.to_string())
        .expect("a valid address")
        .connect()
        .await
        .expect("MockForge accepts the connection");
    let mut grpc = tonic::client::Grpc::new(channel);
    grpc.ready().await.expect("the client is ready");
    grpc
}

async fn say_hello(
    client: &mut Client,
    name: &str,
    tenant: &str,
) -> Result<Response<HelloReply>, Status> {
    let mut request = Request::new(named(name));
    request
        .metadata_mut()
        .insert("x-tenant", tenant.parse().expect("a valid header value"));
    client.ready().await.map_err(|error| Status::unavailable(error.to_string()))?;
    client.unary(request, path("SayHello"), codec()).await
}

/// The entries the request log holds for calls to `method` that went to `target`, once one has arrived.
async fn logged(
    method: &str,
    target: &str,
) -> Vec<mockforge_core::request_logger::RequestLogEntry> {
    let logger = mockforge_core::init_global_logger(1000);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let entries: Vec<_> = logger
            .get_recent_logs(None)
            .await
            .into_iter()
            .filter(|entry| {
                entry.server_type == "gRPC"
                    && entry.method == format!("{SERVICE}/{method}")
                    && entry
                        .metadata
                        .get("passthrough_target")
                        .is_some_and(|logged| logged == target)
            })
            .collect();
        if !entries.is_empty() || tokio::time::Instant::now() >= deadline {
            return entries;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unary_call_to_a_method_that_is_not_mocked_gets_the_real_answer() {
    let real = spawn_real().await;
    let mock = spawn_mock(Some(real.clone())).await;
    let mut client = connect(&mock).await;

    let response = say_hello(&mut client, "ada", "acme").await.expect("the real service answers");
    assert_eq!(response.get_ref().message, "real: ada (tenant acme)");
    assert_eq!(response.metadata().get("x-served-by").unwrap(), "real");

    // An error of the real service, whose status travels without a message, comes back as it was sent.
    let refused = say_hello(&mut client, "missing", "acme")
        .await
        .expect_err("the real service refuses");
    assert_eq!(refused.code(), tonic::Code::NotFound);
    assert_eq!(refused.message(), "no one is called missing");

    // Both forwarded calls are in the request log, marked as proxied, with the target they went to.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let (answered, refused) = loop {
        let entries = logged("SayHello", &real).await;
        if let (Some(answered), Some(refused)) = (
            entries.iter().find(|entry| entry.status_code == 0),
            entries.iter().find(|entry| entry.status_code == 5),
        ) {
            break (answered.clone(), refused.clone());
        }
        assert!(tokio::time::Instant::now() < deadline, "the calls were not logged: {entries:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(answered.metadata.get("proxied").unwrap(), "true");
    assert_eq!(answered.path, "/real.Greeter/SayHello");
    assert!(answered.response_size_bytes > 0, "the answer was counted: {answered:?}");
    assert!(answered.error_message.is_none());
    assert_eq!(refused.metadata.get("proxied").unwrap(), "true");
    assert_eq!(refused.error_message.as_deref(), Some("no one is called missing"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_stream_arrives_while_it_is_open() {
    let real = spawn_real().await;
    let mock = spawn_mock(Some(real.clone())).await;
    let mut client = connect(&mock).await;

    let started = Instant::now();
    client.ready().await.expect("the client is ready");
    let response = client
        .server_streaming(Request::new(named("grace")), path("SayHelloStream"), codec())
        .await
        .expect("the real service answers");
    let mut arrived = Vec::new();
    let mut messages = Vec::new();
    let mut stream = response.into_inner();
    while let Some(reply) = stream.next().await {
        arrived.push(started.elapsed());
        messages.push(reply.expect("a message").message);
    }
    assert_eq!(
        messages,
        [
            "real stream 1 of 3 for grace",
            "real stream 2 of 3 for grace",
            "real stream 3 of 3 for grace"
        ]
    );
    // Each message was written after a pause: nothing buffered the stream and
    // sent it as one block. The pause is measured between arrivals, and a
    // message that is a millisecond quicker than the one before shortens it,
    // so half the pause is the bound.
    assert!(
        arrived[1] - arrived[0] >= STREAM_GAP / 2 && arrived[2] - arrived[1] >= STREAM_GAP / 2,
        "the messages came at {arrived:?}"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let entries = logged("SayHelloStream", &real).await;
        if let Some(entry) = entries
            .iter()
            .find(|entry| entry.status_code == 0 && entry.response_size_bytes > 0)
        {
            assert_eq!(entry.metadata.get("proxied").unwrap(), "true");
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "the stream was not logged: {entries:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_the_client_gives_up_on_is_logged_as_cancelled() {
    let real = spawn_real().await;
    let mock = spawn_mock(Some(real.clone())).await;
    let mut client = connect(&mock).await;

    client.ready().await.expect("the client is ready");
    let response = client
        .server_streaming(Request::new(named("frank")), path("SayHelloStream"), codec())
        .await
        .expect("the real service answers");
    let mut stream = response.into_inner();
    stream.next().await.expect("a first message").expect("a message");
    // The client walks away while the real service is still sending.
    drop(stream);
    drop(client);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let entries = logged("SayHelloStream", &real).await;
        if let Some(entry) = entries.iter().find(|entry| entry.status_code == 1) {
            assert_eq!(entry.metadata.get("proxied").unwrap(), "true");
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the call was not logged as cancelled: {entries:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_stream_and_a_bidi_stream_go_through_as_well() {
    let real = spawn_real().await;
    let mock = spawn_mock(Some(real)).await;
    let mut client = connect(&mock).await;

    let outbound = tokio_stream::iter(["a", "b", "c"].map(named));
    client.ready().await.expect("the client is ready");
    let response = client
        .client_streaming(Request::new(outbound), path("SayHelloClientStream"), codec())
        .await
        .expect("the real service answers");
    assert_eq!(response.get_ref().message, "real: 3 names: a, b, c");

    let outbound = tokio_stream::iter(["one", "two"].map(named));
    client.ready().await.expect("the client is ready");
    let response = client
        .streaming(Request::new(outbound), path("Chat"), codec())
        .await
        .expect("the real service answers");
    let echoes: Vec<String> = response
        .into_inner()
        .map(|reply| reply.expect("an echo").message)
        .collect()
        .await;
    assert_eq!(echoes, ["real echo one", "real echo two"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_target_the_call_is_unimplemented_as_before() {
    let mock = spawn_mock(None).await;
    let mut client = connect(&mock).await;

    let refused = say_hello(&mut client, "ada", "acme").await.expect_err("no mock, no target");
    assert_eq!(refused.code(), tonic::Code::Unimplemented);
    assert_eq!(refused.message(), "Service 'real.Greeter' not found");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_target_that_cannot_be_reached_answers_unavailable() {
    // A port nothing listens on: the listener is dropped once it has chosen one.
    let port = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a free port")
        .local_addr()
        .expect("the address")
        .port();
    let mock = spawn_mock(Some(format!("http://127.0.0.1:{port}"))).await;
    let mut client = connect(&mock).await;

    let refused = say_hello(&mut client, "ada", "acme")
        .await
        .expect_err("nothing answers on the port");
    assert_eq!(refused.code(), tonic::Code::Unavailable);
    let target = format!("http://127.0.0.1:{port}");
    assert!(
        refused
            .message()
            .contains(&format!("passthrough target '{target}' could not be reached")),
        "{}",
        refused.message()
    );
    // The call that could not be forwarded is logged too, with the status it got.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let entries = logged("SayHello", &target).await;
        if entries
            .iter()
            .any(|entry| entry.status_code == 14 && entry.error_message.is_some())
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "the call was not logged: {entries:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_method_that_is_mocked_is_answered_by_the_mock_with_a_target_set() {
    let real = spawn_real().await;
    let mock = spawn_mock(Some(real)).await;
    let mut client = connect(&mock).await;

    // The Greeter of the proto files is mocked, so its call is answered by MockForge.
    client.ready().await.expect("the client is ready");
    let response = client
        .unary(
            Request::new(named("ada")),
            http::uri::PathAndQuery::from_static("/mockforge.greeter.Greeter/SayHello"),
            codec(),
        )
        .await
        .expect("the mock answers");
    assert_eq!(response.get_ref().message, "Hello ada! This is a mock response from MockForge");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_method_is_mocked_when_the_proto_files_hold_it() {
    let registry = mockforge_grpc::dynamic::discover_services(&DynamicGrpcConfig {
        proto_dir: proto_dir(),
        ..Default::default()
    })
    .await
    .expect("the proto files parse");

    assert!(registry.is_mocked("mockforge.greeter.Greeter", "SayHello"));
    assert!(registry.is_mocked("mockforge.greeter.Greeter", "Chat"));
    // A method the proto files do not hold, and a service they do not hold.
    assert!(!registry.is_mocked("mockforge.greeter.Greeter", "GetUser"));
    assert!(!registry.is_mocked("real.Greeter", "SayHello"));
}
