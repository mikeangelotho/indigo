mod llm;

use anyhow::{bail, Context, Result};
use axum::{extract::State, http::StatusCode, routing::get, Json, Router};
use clap::Parser;
use indigo_common::inference::{
    inference_service_client::InferenceServiceClient,
    inference_service_server::{InferenceService, InferenceServiceServer},
    *,
};
use llm::{GenerationEvent, InferenceEngine, MAX_REQUEST_BYTES};
use prost::Message;
use serde_json::json;
use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    pin::Pin,
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    sync::watch,
};
use tokio_stream::{wrappers::TcpListenerStream, Stream};
use tonic::{
    transport::{Endpoint, Server},
    Request, Response, Status,
};

/// Host a GGUF model or bridge a current OpenAI-compatible engine into an Indigo GPU pool.
#[derive(Parser, Debug)]
#[command(author, version, about)]
struct Args {
    /// Hugging Face model repository (optional when using a local file)
    #[arg(long)]
    model_repo: Option<String>,
    /// Local GGUF path or filename in --model-repo
    #[arg(long)]
    model_file: Option<String>,
    #[arg(long, default_value = "./models")]
    model_cache: PathBuf,
    /// API base URL of a running llama-server/vLLM/other OpenAI-compatible engine
    #[arg(long, conflicts_with = "llama_server")]
    backend_url: Option<String>,
    /// Model ID understood by the upstream engine; otherwise discovered from /v1/models
    #[arg(long)]
    backend_model: Option<String>,
    /// Start and manage this llama-server executable instead of loading the embedded backend
    #[arg(long)]
    llama_server: Option<PathBuf>,
    /// llama-server port (defaults to gRPC port + 200)
    #[arg(long)]
    backend_port: Option<u16>,
    /// Comma-separated llama.cpp RPC GPU peers; requires --llama-server built with RPC support
    #[arg(long, requires = "llama_server")]
    rpc_servers: Option<String>,
    /// Seconds allowed for managed llama-server model loading
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(1..))]
    startup_timeout: u64,
    #[arg(long, default_value = "127.0.0.1")]
    set_hub_ip: String,
    /// Full hub gRPC URL; overrides --set-hub-ip and supports a custom hub port
    #[arg(long)]
    hub_url: Option<String>,
    #[arg(long, default_value = "127.0.0.1")]
    set_node_ip: IpAddr,
    /// Reachable address advertised to the hub (required for wildcard binds)
    #[arg(long)]
    advertise_ip: Option<String>,
    #[arg(long, default_value_t = 50050, value_parser = clap::value_parser!(u16).range(1..))]
    port: u16,
    /// Health HTTP port (defaults to gRPC port + 100)
    #[arg(long)]
    http_port: Option<u16>,
    #[arg(long)]
    node_id: Option<String>,
    /// Public model name advertised to the hub; defaults to the model/backend ID
    #[arg(long)]
    model_name: Option<String>,
    /// Number of layers to offload; build embedded nodes with --features cuda/vulkan/metal
    #[arg(long, default_value_t = 99)]
    gpu_layers: u32,
    #[arg(long, default_value_t = 8192, value_parser = clap::value_parser!(u32).range(128..=1_048_576))]
    n_ctx: u32,
    #[arg(long, default_value_t = 512, value_parser = clap::value_parser!(u32).range(1..=8192))]
    n_batch: u32,
    #[arg(long, value_parser = clap::value_parser!(i32).range(1..=1024))]
    threads: Option<i32>,
    /// Admission limit for external engines (the embedded backend always uses one context)
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=128))]
    max_concurrent: u32,
    /// Legacy length-prefixed protobuf transport; logs always go to stderr
    #[arg(long)]
    stdio: bool,
    /// Multimodal projector; supported by managed llama-server
    #[arg(long, requires = "llama_server")]
    mmproj: Option<PathBuf>,
}

#[derive(Debug, Clone)]
struct MyInferenceService {
    engine: Arc<InferenceEngine>,
    node_id: String,
    model_name: String,
}

fn generation_response(event: GenerationEvent) -> InferenceResponse {
    InferenceResponse {
        token: event.token,
        chat_response_json: event.chat_response_json,
        finish_reason: event.finish_reason,
        ..Default::default()
    }
}
fn error_response(error: impl ToString) -> InferenceResponse {
    InferenceResponse {
        status: 2,
        error_message: error.to_string(),
        ..Default::default()
    }
}
fn success_response(finish_reason: String) -> InferenceResponse {
    InferenceResponse {
        status: 1,
        finish_reason,
        ..Default::default()
    }
}
fn harness_owned() -> Status {
    Status::unimplemented(
        "Indigo nodes provide inference. Configure and execute tools in your client agent harness.",
    )
}

fn backend_http_status(error: &anyhow::Error) -> Option<Status> {
    let backend = error.downcast_ref::<llm::BackendHttpError>()?;
    let code = match backend.status {
        400 | 422 => tonic::Code::InvalidArgument,
        401 => tonic::Code::Unauthenticated,
        403 => tonic::Code::PermissionDenied,
        404 | 410 => tonic::Code::NotFound,
        408 | 504 => tonic::Code::DeadlineExceeded,
        409 => tonic::Code::Aborted,
        413 | 429 => tonic::Code::ResourceExhausted,
        502 | 503 => tonic::Code::Unavailable,
        _ => tonic::Code::Internal,
    };
    Some(Status::new(code, error.to_string()))
}

#[tonic::async_trait]
impl InferenceService for MyInferenceService {
    type RunInferenceStream = Pin<Box<dyn Stream<Item = Result<InferenceResponse, Status>> + Send>>;

    async fn run_inference(
        &self,
        request: Request<InferenceRequest>,
    ) -> Result<Response<Self::RunInferenceStream>, Status> {
        let request = request.into_inner();
        if !request.model_name.is_empty() && request.model_name != self.model_name {
            return Err(Status::invalid_argument(format!(
                "This node serves '{}', not '{}'",
                self.model_name, request.model_name
            )));
        }
        self.engine
            .validate_request(&request)
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        let permit = self
            .engine
            .try_acquire()
            .map_err(|error| Status::resource_exhausted(error.to_string()))?;
        let engine = self.engine.clone();
        let output = async_stream::stream! {
            let _permit = permit;
            let mut rx = engine.generate_stream(request);
            let mut finish_reason = String::new();
            while let Some(result) = rx.recv().await {
                match result {
                    Ok(event) => {
                        if !event.finish_reason.is_empty() { finish_reason.clone_from(&event.finish_reason); }
                        if !event.token.is_empty() || !event.chat_response_json.is_empty() { yield Ok(generation_response(event)); }
                    },
                    Err(error) => {
                        if let Some(status) = backend_http_status(&error) { yield Err(status); }
                        else { yield Ok(error_response(error)); }
                        return;
                    }
                }
            }
            yield Ok(success_response(finish_reason));
        };
        Ok(Response::new(Box::pin(output)))
    }

    async fn ping(&self, _: Request<PingRequest>) -> Result<Response<PingResponse>, Status> {
        Ok(Response::new(PingResponse {
            active: self.engine.ready().await,
        }))
    }
    async fn register_node(
        &self,
        _: Request<NodeRegistration>,
    ) -> Result<Response<RegistrationResponse>, Status> {
        Err(Status::unimplemented("Register nodes with the hub"))
    }
    async fn get_node_tools(
        &self,
        _: Request<NodeToolsRequest>,
    ) -> Result<Response<NodeToolsResponse>, Status> {
        Ok(Response::new(NodeToolsResponse {
            tools: vec![],
            node_id: self.node_id.clone(),
            model_name: self.model_name.clone(),
        }))
    }
    async fn list_tools(
        &self,
        _: Request<ToolListRequest>,
    ) -> Result<Response<ToolListResponse>, Status> {
        Ok(Response::new(ToolListResponse { tools: vec![] }))
    }
    async fn register_tool(
        &self,
        _: Request<ToolRegistryRequest>,
    ) -> Result<Response<ToolRegistryResponse>, Status> {
        Err(harness_owned())
    }
    async fn unregister_tool(
        &self,
        _: Request<ToolUnregisterRequest>,
    ) -> Result<Response<ToolRegistryResponse>, Status> {
        Err(harness_owned())
    }
    async fn update_tool(
        &self,
        _: Request<ToolUpdateRequest>,
    ) -> Result<Response<ToolRegistryResponse>, Status> {
        Err(harness_owned())
    }
    async fn execute_tool(
        &self,
        _: Request<ToolExecutionRequest>,
    ) -> Result<Response<ToolExecutionResponse>, Status> {
        Err(harness_owned())
    }
    async fn execute_mcp_tool(
        &self,
        _: Request<McpToolExecutionRequest>,
    ) -> Result<Response<McpToolExecutionResponse>, Status> {
        Err(harness_owned())
    }
    async fn handle_mcp(&self, _: Request<McpRequest>) -> Result<Response<McpResponse>, Status> {
        Err(Status::unimplemented(
            "Use the hub's /v1/chat/completions endpoint from your MCP-enabled harness",
        ))
    }
}

async fn run_stdio(engine: Arc<InferenceEngine>) -> Result<()> {
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    eprintln!("Indigo node ready for length-prefixed protobuf on stdin");
    loop {
        let mut prefix = [0; 4];
        match stdin.read_exact(&mut prefix).await {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(error) => return Err(error.into()),
        }
        let length = u32::from_be_bytes(prefix) as usize;
        if length == 0 || length > MAX_REQUEST_BYTES {
            bail!("Invalid stdin frame length {length}; maximum is 16 MiB");
        }
        let mut bytes = vec![0; length];
        stdin.read_exact(&mut bytes).await?;
        let request = InferenceRequest::decode(bytes.as_slice())?;
        if let Err(error) = engine.validate_request(&request) {
            write_frame(&mut stdout, error_response(error)).await?;
            continue;
        }
        let _permit = engine.try_acquire()?;
        let mut rx = engine.generate_stream(request);
        let mut failed = false;
        let mut finish_reason = String::new();
        while let Some(result) = rx.recv().await {
            let response = match result {
                Ok(event) => {
                    if !event.finish_reason.is_empty() {
                        finish_reason.clone_from(&event.finish_reason);
                    }
                    if event.token.is_empty() && event.chat_response_json.is_empty() {
                        continue;
                    }
                    generation_response(event)
                }
                Err(error) => {
                    failed = true;
                    error_response(error)
                }
            };
            write_frame(&mut stdout, response).await?;
            if failed {
                break;
            }
        }
        if !failed {
            write_frame(&mut stdout, success_response(finish_reason)).await?;
        }
    }
}

async fn write_frame(stdout: &mut tokio::io::Stdout, response: InferenceResponse) -> Result<()> {
    let bytes = response.encode_to_vec();
    stdout
        .write_all(&u32::try_from(bytes.len())?.to_be_bytes())
        .await?;
    stdout.write_all(&bytes).await?;
    stdout.flush().await?;
    Ok(())
}

fn host_authority(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

async fn start_llama_server(args: &Args) -> Result<(Child, String)> {
    let path = args
        .llama_server
        .as_ref()
        .context("Missing llama-server path")?;
    let port = args
        .backend_port
        .or_else(|| args.port.checked_add(200))
        .context("Choose --backend-port when gRPC port exceeds 65335")?;
    if port == 0
        || port == args.port
        || Some(port) == args.http_port
        || args.http_port.is_none() && Some(port) == args.port.checked_add(100)
    {
        bail!("Backend port must be nonzero and distinct from the node ports");
    }
    // Refuse an occupied port before launch: otherwise an unrelated server's
    // health response could be mistaken for this owned child's readiness.
    let port_probe = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| {
            format!("Managed backend port {port} is already in use; choose --backend-port")
        })?;
    drop(port_probe);
    let mut command = Command::new(path);
    command.args([
        "--host",
        "127.0.0.1",
        "--port",
        &port.to_string(),
        "--ctx-size",
        &args.n_ctx.to_string(),
        "--batch-size",
        &args.n_batch.to_string(),
        "--gpu-layers",
        &args.gpu_layers.to_string(),
        "--parallel",
        &args.max_concurrent.to_string(),
        "--jinja",
    ]);
    if let Some(repo) = &args.model_repo {
        command.args(["--hf-repo", repo]);
        if let Some(file) = &args.model_file {
            command.args(["--hf-file", file]);
        }
    } else if let Some(file) = &args.model_file {
        command.args(["--model", file]);
    } else {
        bail!("Managed llama-server requires --model-file or --model-repo");
    }
    if let Some(model) = &args.backend_model {
        command.args(["--alias", model]);
    }
    if let Some(projector) = &args.mmproj {
        command.arg("--mmproj").arg(projector);
    }
    if let Some(threads) = args.threads {
        command.args(["--threads", &threads.to_string()]);
    }
    if let Some(peers) = &args.rpc_servers {
        if peers.trim().is_empty() || peers.split(',').any(|p| p.trim().is_empty()) {
            bail!("--rpc-servers must contain host:port peers");
        }
        command.args(["--rpc", peers]);
    }
    // Keep stdout exclusively for legacy protobuf frames when --stdio is used.
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut child = command.spawn().with_context(|| format!("Cannot launch llama-server '{}'; install a current upstream binary with the GPU backend you need", path.display()))?;
    if let Some(mut output) = child.stdout.take() {
        tokio::spawn(async move {
            let _ = tokio::io::copy(&mut output, &mut tokio::io::stderr()).await;
        });
    }
    let url = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(args.startup_timeout);
    loop {
        if let Some(status) = child.try_wait()? {
            bail!("llama-server exited during model loading ({status}); inspect the backend logs above");
        }
        if let Ok(response) = client.get(format!("{url}/health")).send().await {
            if response.status().is_success() {
                return Ok((child, url));
            }
        }
        if tokio::time::Instant::now() >= deadline {
            child.kill().await?;
            bail!("llama-server did not become ready in {} seconds; inspect logs or increase --startup-timeout", args.startup_timeout);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn shutdown_signal() -> Result<impl std::future::Future<Output = ()>> {
    // Install SIGTERM before spawning a backend, including while a model is loading.
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    Ok(async move {
        #[cfg(unix)]
        {
            tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = terminate.recv() => {} }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
    })
}

async fn shutdown_changed(mut shutdown: watch::Receiver<bool>) {
    let _ = shutdown.changed().await;
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let shutdown = shutdown_signal()?;
    tokio::pin!(shutdown);
    if args.n_batch > args.n_ctx {
        bail!("--n-batch cannot exceed --n-ctx");
    }
    let mut backend_child = None;
    let backend_url = if args.llama_server.is_some() {
        let (child, url) = tokio::select! {
            result = start_llama_server(&args) => result?,
            _ = &mut shutdown => return Ok(()),
        };
        backend_child = Some(child);
        Some(url)
    } else {
        args.backend_url.clone()
    };
    let engine = tokio::select! {
        result = async { Ok::<_, anyhow::Error>(if let Some(url) = backend_url {
        InferenceEngine::openai(
            &url,
            args.backend_model.clone(),
            args.max_concurrent as usize,
        )
        .await?
    } else {
        #[cfg(feature = "embedded")]
        {
            InferenceEngine::embedded(llm::embedded::Options {
                model_repo: args.model_repo.clone(),
                model_file: args
                    .model_file
                    .clone()
                    .context("Choose --model-file, --backend-url, or --llama-server")?,
                cache_dir: args.model_cache.clone(),
                gpu_layers: args.gpu_layers,
                n_ctx: args.n_ctx,
                n_batch: args.n_batch,
                threads: args.threads,
            })
            .await?
        }
        #[cfg(not(feature = "embedded"))]
        {
            bail!("This proxy-only node requires --backend-url or --llama-server. Build with the embedded feature to load GGUF directly.");
        }
    }) } => result?,
        _ = &mut shutdown => {
            if let Some(child) = &mut backend_child { let _ = child.kill().await; }
            return Ok(());
        },
    };
    let engine = Arc::new(engine);
    if args.stdio {
        tokio::select! { result = run_stdio(engine) => result?, _ = &mut shutdown => {} }
        if let Some(child) = &mut backend_child {
            let _ = child.kill().await;
        }
        return Ok(());
    }
    let http_port = args
        .http_port
        .or_else(|| args.port.checked_add(100))
        .context("Choose --http-port when gRPC port exceeds 65435")?;
    if http_port == 0 || http_port == args.port {
        bail!("HTTP port must be nonzero and distinct from the gRPC port");
    }
    let advertise_ip = args
        .advertise_ip
        .clone()
        .unwrap_or_else(|| args.set_node_ip.to_string());
    if advertise_ip
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_unspecified())
    {
        bail!("Wildcard binds require --advertise-ip with an address the hub can reach");
    }
    let address = format!("http://{}", host_authority(&advertise_ip, args.port));
    let advertised = reqwest::Url::parse(&address).context("Invalid advertised address")?;
    if advertised.host_str().is_none()
        || !advertised.username().is_empty()
        || advertised.password().is_some()
        || advertised.path() != "/"
        || advertised.query().is_some()
        || advertised.fragment().is_some()
    {
        bail!("--advertise-ip must be a hostname or IP address");
    }
    let hub_url = args
        .hub_url
        .clone()
        .unwrap_or_else(|| format!("http://{}", host_authority(&args.set_hub_ip, 3002)));
    let hub_endpoint = Endpoint::from_shared(hub_url.clone())?
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(5));
    let node_id = args.node_id.clone().unwrap_or_else(|| {
        format!(
            "{}-{}",
            std::env::var("COMPUTERNAME")
                .or_else(|_| std::env::var("HOSTNAME"))
                .unwrap_or_else(|_| "node".to_string()),
            args.port
        )
    });
    if node_id.trim().is_empty() {
        bail!("--node-id must not be empty");
    }
    let model_name = args
        .model_name
        .clone()
        .unwrap_or_else(|| engine.model_name.clone());
    let service = MyInferenceService {
        engine: engine.clone(),
        node_id: node_id.clone(),
        model_name: model_name.clone(),
    };
    // Bind both transports before advertising a reachable node to the hub.
    let grpc_listener =
        tokio::net::TcpListener::bind(SocketAddr::new(args.set_node_ip, args.port)).await?;
    let http_listener =
        tokio::net::TcpListener::bind(SocketAddr::new(args.set_node_ip, http_port)).await?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let registration = NodeRegistration {
        node_id,
        address,
        port: u32::from(args.port),
        model_name,
        protocol_version: 2,
        backend: engine.backend_name().to_string(),
        runtime_version: env!("CARGO_PKG_VERSION").to_string(),
    };
    let heartbeat_engine = engine.clone();
    let mut heartbeat_shutdown = shutdown_rx.clone();
    let heartbeat = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! { _ = heartbeat_shutdown.changed() => break, _ = interval.tick() => {} }
            if !heartbeat_engine.ready().await {
                eprintln!("Backend unavailable; skipping hub heartbeat");
                continue;
            }
            match hub_endpoint.connect().await {
                Ok(channel) => match InferenceServiceClient::new(channel)
                    .register_node(registration.clone())
                    .await
                {
                    Ok(response) if response.get_ref().success => {}
                    Ok(response) => eprintln!(
                        "Hub rejected node registration: {}",
                        response.get_ref().message
                    ),
                    Err(error) => eprintln!("Hub registration failed: {error}"),
                },
                Err(error) => eprintln!("Cannot reach hub {hub_url}: {error}; retrying in 15s"),
            }
        }
    });
    eprintln!(
        "Indigo node ready: gRPC {}, health {}, model {}, backend {}",
        grpc_listener.local_addr()?,
        http_listener.local_addr()?,
        service.model_name,
        engine.backend_name()
    );
    let app = Router::new()
        .route("/health", get(health))
        .route("/ready", get(readiness))
        .route("/v1/tools", get(|| async { Json(json!([])) }))
        .with_state(service.clone());
    let grpc = Server::builder()
        .add_service(
            InferenceServiceServer::new(service)
                .max_decoding_message_size(64 * 1024 * 1024)
                .max_encoding_message_size(64 * 1024 * 1024),
        )
        .serve_with_incoming_shutdown(
            TcpListenerStream::new(grpc_listener),
            shutdown_changed(shutdown_rx.clone()),
        );
    let http =
        axum::serve(http_listener, app).with_graceful_shutdown(shutdown_changed(shutdown_rx));
    let servers = async {
        tokio::try_join!(async { grpc.await.map_err(anyhow::Error::from) }, async {
            http.await.map_err(anyhow::Error::from)
        })?;
        Ok::<_, anyhow::Error>(())
    };
    tokio::pin!(servers);
    let result = tokio::select! {
        result = &mut servers => result,
        _ = &mut shutdown => {
            // Stop the GPU process before draining streams so supervisor deadlines
            // cannot terminate the wrapper while leaving its backend running.
            if let Some(child) = &mut backend_child { let _ = child.kill().await; }
            let _ = shutdown_tx.send(true);
            tokio::time::timeout(Duration::from_secs(5), &mut servers).await.unwrap_or(Ok(()))
        },
        result = async { if let Some(child) = &mut backend_child { child.wait().await } else { std::future::pending().await } } => {
            let _ = shutdown_tx.send(true);
            Err(anyhow::anyhow!("Managed llama-server exited: {:?}", result?))
        },
    };
    let _ = shutdown_tx.send(true);
    heartbeat.abort();
    if let Some(child) = &mut backend_child {
        let _ = child.kill().await;
    }
    result
}

async fn health(State(service): State<MyInferenceService>) -> Json<serde_json::Value> {
    Json(
        json!({"status":"online", "node_id": service.node_id, "model_name": service.model_name,
        "backend": service.engine.backend_name(), "active_requests": service.engine.active_requests(), "capacity": service.engine.capacity()}),
    )
}
async fn readiness(
    State(service): State<MyInferenceService>,
) -> (StatusCode, Json<serde_json::Value>) {
    let ready = service.engine.ready().await;
    (
        if ready {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        Json(json!({"ready":ready,"node_id":service.node_id})),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ipv6_authorities_are_bracketed() {
        assert_eq!(host_authority("::1", 3002), "[::1]:3002");
        assert_eq!(host_authority("[::1]", 3002), "[::1]:3002");
        assert_eq!(host_authority("gpu.local", 50050), "gpu.local:50050");
    }
    #[test]
    fn backend_arguments_reject_conflicting_and_incomplete_modes() {
        assert!(Args::try_parse_from([
            "node",
            "--backend-url",
            "http://localhost:8080",
            "--llama-server",
            "llama-server"
        ])
        .is_err());
        assert!(Args::try_parse_from(["node", "--rpc-servers", "localhost:50052"]).is_err());
        assert!(Args::try_parse_from(["node", "--port", "0"]).is_err());
    }

    #[test]
    fn backend_http_errors_keep_client_and_retry_statuses() {
        for (status, expected) in [
            (400, tonic::Code::InvalidArgument),
            (404, tonic::Code::NotFound),
            (429, tonic::Code::ResourceExhausted),
            (503, tonic::Code::Unavailable),
        ] {
            let error: anyhow::Error = llm::BackendHttpError {
                status,
                message: "detail".to_string(),
            }
            .into();
            assert_eq!(backend_http_status(&error).unwrap().code(), expected);
        }
    }
}
