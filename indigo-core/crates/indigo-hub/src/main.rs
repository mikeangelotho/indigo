use crate::tool_executor::ToolExecutor;
use crate::tool_registry::{SharedToolRegistry, ToolRegistry};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, State,
    },
    http::StatusCode,
    response::IntoResponse,
    routing::{delete, get, post, put},
    Json, Router,
};
use futures::lock::Mutex;
use futures::sink::SinkExt;
use futures::stream::StreamExt;
use indigo_common::inference::inference_service_client::InferenceServiceClient;
use indigo_common::inference::inference_service_server::{
    InferenceService, InferenceServiceServer,
};
use indigo_common::inference::{
    InferenceRequest as GrpcInferenceRequest, InferenceResponse as GrpcInferenceResponse,
    McpRequest, McpResponse, McpToolExecutionRequest, McpToolExecutionResponse, NodeRegistration,
    NodeToolsRequest, NodeToolsResponse, PingRequest, PingResponse, RegistrationResponse,
    ToolExecutionRequest, ToolExecutionResponse, ToolListRequest, ToolListResponse,
    ToolRegistryRequest, ToolRegistryResponse, ToolUnregisterRequest, ToolUpdateRequest,
};
use indigo_common::{
    AgentConfig, ChatMessage, InferenceRequest, InferenceResponse, MessageStatus, ToolCallInfo,
    ToolDefinition, ToolRegistryResponse as CommonToolRegistryResponse,
};
use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::time::Duration;
use tokio_stream::Stream;
use tonic::{transport::Server, Request, Response, Status};

use serde::{Deserialize, Serialize};

mod cluster;
mod cors;
use cluster::{delete_node, list_models, spawn_node, SpawnNodePayload};
mod tool_executor;
mod tool_plugin;
mod tool_registry;

#[cfg(test)]
mod cluster_tests;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct NodeInfo {
    id: String,
    address: String,
    port: u32,
    mcp_port: Option<u32>,
    http_port: Option<u32>,
    model_name: String,
    is_local: bool,
    status: String, // "Online", "Offline"
    tool_capabilities: Option<Vec<serde_json::Value>>,
    managed: bool,
    last_seen: Option<u64>,
    error: Option<String>,
    protocol_version: u32,
    backend: Option<String>,
    runtime_version: Option<String>,
}

#[derive(Clone)]
pub struct AppState {
    nodes: Arc<RwLock<HashMap<String, NodeInfo>>>,
    agents: Arc<RwLock<HashMap<String, AgentConfig>>>,
    next_node: Arc<RwLock<HashMap<Option<String>, usize>>>,
    spawned_processes: Arc<tokio::sync::Mutex<HashMap<String, tokio::process::Child>>>,
    cluster: cluster::ClusterConfig,
    legacy_tools: bool,
    tool_registry: SharedToolRegistry,
    tool_executor: Arc<tokio::sync::RwLock<ToolExecutor>>,
}

impl AppState {
    fn resolve_model_name(&self, requested: &str) -> Option<String> {
        let nodes = self.nodes.read().ok()?;
        if nodes
            .values()
            .any(|n| n.status == "Online" && n.model_name == requested)
        {
            return Some(requested.to_string());
        }
        let names: HashSet<_> = nodes
            .values()
            .filter(|n| n.status == "Online" && prettify_model_name(&n.model_name) == requested)
            .map(|n| n.model_name.clone())
            .collect();
        if names.len() == 1 {
            names.into_iter().next()
        } else {
            None
        }
    }
    fn node_candidates(&self, model: Option<&str>) -> Vec<String> {
        let Ok(nodes) = self.nodes.read() else {
            return Vec::new();
        };
        let exact_match = model.is_some_and(|m| {
            nodes
                .values()
                .any(|n| n.status == "Online" && n.model_name == m)
        });
        let mut eligible: Vec<_> = nodes
            .values()
            .filter(|n| {
                n.status == "Online"
                    && model.is_none_or(|m| {
                        n.model_name == m
                            || (!exact_match && prettify_model_name(&n.model_name) == m)
                    })
            })
            .collect();
        eligible.sort_by(|a, b| a.id.cmp(&b.id));
        if eligible.is_empty() {
            return Vec::new();
        }
        if model.is_some()
            && eligible
                .iter()
                .any(|n| n.model_name != eligible[0].model_name)
        {
            return Vec::new();
        }
        let Ok(mut cursors) = self.next_node.write() else {
            return Vec::new();
        };
        let cursor = cursors
            .entry(model.map(|_| eligible[0].model_name.clone()))
            .or_default();
        let offset = *cursor % eligible.len();
        *cursor = cursor.wrapping_add(1);
        eligible.rotate_left(offset);
        eligible.into_iter().map(|n| n.address.clone()).collect()
    }
    fn get_next_node(&self) -> Option<String> {
        self.node_candidates(None).into_iter().next()
    }
    fn get_next_node_for_model(&self, model: &str) -> Option<String> {
        self.node_candidates(Some(model)).into_iter().next()
    }
    fn get_nodes_for_model(&self, model: &str) -> Vec<String> {
        self.node_candidates(Some(model))
    }
}

#[derive(Clone)]
struct HubGrpcService {
    state: AppState,
}

#[tonic::async_trait]
impl InferenceService for HubGrpcService {
    async fn handle_mcp(
        &self,
        _request: Request<McpRequest>,
    ) -> Result<Response<McpResponse>, Status> {
        Err(Status::unimplemented(
            "Hub does not accept generic MCP requests directly via gRPC yet.",
        ))
    }

    async fn execute_tool(
        &self,
        request: Request<ToolExecutionRequest>,
    ) -> Result<Response<ToolExecutionResponse>, Status> {
        if !self.state.legacy_tools {
            return Err(Status::permission_denied(
                "Legacy hub tools are disabled. Let the client harness execute its tools.",
            ));
        }
        let req = request.into_inner();
        let tool_name = req.tool_name;
        let args_json = req.arguments_json;

        // Find tool in registry
        let tool_def = {
            let registry = match self.state.tool_registry.read() {
                Ok(guard) => guard,
                Err(e) => {
                    eprintln!("Failed to read tool registry: {}", e);
                    return Err(Status::internal("Failed to access tool registry"));
                }
            };
            registry
                .list_tools()
                .into_iter()
                .find(|t| t.name == tool_name)
                .cloned()
        };

        if let Some(tool) = tool_def {
            let args: serde_json::Value = serde_json::from_str(&args_json)
                .map_err(|e| Status::invalid_argument(format!("Invalid JSON args: {}", e)))?;

            let executor = self.state.tool_executor.write().await;
            match executor.execute_tool(&tool, &args).await {
                Ok(res) => Ok(Response::new(ToolExecutionResponse {
                    result: res,
                    success: true,
                    error: "".to_string(),
                })),
                Err(e) => Ok(Response::new(ToolExecutionResponse {
                    result: "".to_string(),
                    success: false,
                    error: e.to_string(),
                })),
            }
        } else {
            Err(Status::not_found(format!(
                "Tool '{}' not found in registry",
                tool_name
            )))
        }
    }

    async fn get_node_tools(
        &self,
        _request: Request<NodeToolsRequest>,
    ) -> Result<Response<NodeToolsResponse>, Status> {
        if !self.state.legacy_tools {
            return Err(Status::permission_denied(
                "Legacy hub tools are disabled. Let the client harness execute its tools.",
            ));
        }
        let tools = {
            let registry = match self.state.tool_registry.read() {
                Ok(guard) => guard,
                Err(e) => {
                    eprintln!("Failed to read tool registry: {}", e);
                    return Err(Status::internal("Failed to access tool registry"));
                }
            };
            registry
                .list_tools()
                .into_iter()
                .map(convert_common_tool_to_protobuf)
                .collect()
        };

        Ok(Response::new(NodeToolsResponse {
            tools,
            node_id: "indigo-hub".to_string(),
            model_name: "orchestrator".to_string(),
        }))
    }

    async fn register_node(
        &self,
        request: Request<NodeRegistration>,
    ) -> Result<Response<RegistrationResponse>, Status> {
        let peer = request.remote_addr().map(|a| a.ip());
        let req = request.into_inner();
        if req.node_id.trim().is_empty()
            || req.node_id.len() > 128
            || req.model_name.trim().is_empty()
            || req.port == 0
            || req.port > 65535
        {
            return Err(Status::invalid_argument(
                "Node ID, model name, and a valid port are required.",
            ));
        }
        if req.protocol_version != 2 {
            return Err(Status::failed_precondition("Incompatible node protocol. Rebuild and restart this node with Indigo 0.2 (protocol version 2)."));
        }
        let managed = self
            .state
            .nodes
            .read()
            .map_err(|_| Status::internal("Node registry unavailable."))?
            .get(&req.node_id)
            .is_some_and(|n| n.managed);
        let hub_ip = reqwest::Url::parse(&self.state.cluster.hub_url)
            .ok()
            .and_then(|u| {
                u.host_str()
                    .and_then(|h| h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok())
            });
        let is_local_peer = peer.is_some_and(|p| p.is_loopback() || Some(p) == hub_ip);
        let mut url = reqwest::Url::parse(&req.address)
            .map_err(|_| Status::invalid_argument("Node address must be an absolute HTTP URL."))?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(Status::invalid_argument(
                "Node address must be HTTP or HTTPS without credentials.",
            ));
        }
        if url.port_or_known_default() != Some(req.port as u16) {
            return Err(Status::invalid_argument(
                "Node address and registered port must agree.",
            ));
        }
        if let Some(ip) = peer.filter(|ip| !ip.is_loopback() && !managed) {
            if matches!(
                url.host_str(),
                Some("127.0.0.1" | "localhost" | "0.0.0.0" | "::" | "::1" | "[::]" | "[::1]")
            ) {
                url.set_ip_host(ip)
                    .map_err(|_| Status::invalid_argument("Invalid advertised node address."))?;
            }
        }
        let mut nodes = self
            .state
            .nodes
            .write()
            .map_err(|_| Status::internal("Node registry unavailable."))?;
        // A remote process cannot overwrite a hub-owned local child.
        if managed && !is_local_peer {
            return Err(Status::permission_denied(
                "This node ID belongs to a local managed process.",
            ));
        }
        nodes.insert(
            req.node_id.clone(),
            NodeInfo {
                id: req.node_id,
                address: url.as_str().trim_end_matches('/').to_string(),
                port: req.port,
                mcp_port: None,
                http_port: req.port.checked_add(100).filter(|p| *p <= 65535),
                model_name: req.model_name,
                is_local: managed || is_local_peer,
                status: "Online".into(),
                tool_capabilities: None,
                managed,
                last_seen: Some(cluster::now()),
                error: None,
                protocol_version: req.protocol_version,
                backend: Some(req.backend),
                runtime_version: Some(req.runtime_version),
            },
        );
        Ok(Response::new(RegistrationResponse {
            success: true,
            message: "Node registered. Use the hub /v1 endpoint for inference.".into(),
        }))
    }

    type RunInferenceStream =
        Pin<Box<dyn Stream<Item = Result<GrpcInferenceResponse, Status>> + Send>>;

    async fn run_inference(
        &self,
        request: Request<GrpcInferenceRequest>,
    ) -> Result<Response<Self::RunInferenceStream>, Status> {
        let mut req = request.into_inner();
        if !req.model_name.is_empty() {
            req.model_name = self
                .state
                .resolve_model_name(&req.model_name)
                .ok_or_else(|| Status::not_found("No online node serves the requested model."))?;
        }
        let node_address = if req.model_name.is_empty() {
            self.state.get_next_node()
        } else {
            self.state.get_next_node_for_model(&req.model_name)
        }
        .ok_or_else(|| Status::unavailable("No online node serves the requested model."))?;

        let endpoint = tonic::transport::Endpoint::from_shared(node_address)
            .map_err(|e| Status::invalid_argument(e.to_string()))?
            .connect_timeout(Duration::from_secs(5));
        let channel = endpoint
            .connect()
            .await
            .map_err(|e| Status::unavailable(format!("Failed to connect to node: {e}")))?;
        let mut client = InferenceServiceClient::new(channel)
            .max_decoding_message_size(64 * 1024 * 1024)
            .max_encoding_message_size(64 * 1024 * 1024);

        let response = client.run_inference(tonic::Request::new(req)).await?;

        let stream = response.into_inner();
        Ok(Response::new(Box::pin(stream) as Self::RunInferenceStream))
    }

    async fn ping(&self, _request: Request<PingRequest>) -> Result<Response<PingResponse>, Status> {
        Ok(Response::new(PingResponse { active: true }))
    }

    async fn register_tool(
        &self,
        request: Request<ToolRegistryRequest>,
    ) -> Result<Response<ToolRegistryResponse>, Status> {
        if !self.state.legacy_tools {
            return Err(Status::permission_denied(
                "Legacy hub tools are disabled. Let the client harness execute its tools.",
            ));
        }
        let req = request.into_inner();

        // Convert protobuf ToolDefinition to common ToolDefinition
        let tool = convert_protobuf_tool_to_common(req.tool.unwrap_or_default())
            .map_err(|e| Status::internal(format!("Failed to convert tool: {}", e)))?;

        match self
            .state
            .tool_registry
            .write()
            .unwrap()
            .register_tool(tool.clone())
        {
            Ok(()) => Ok(Response::new(ToolRegistryResponse {
                success: true,
                message: "Tool registered successfully".to_string(),
                tool: Some(convert_common_tool_to_protobuf(&tool)),
            })),
            Err(e) => Ok(Response::new(ToolRegistryResponse {
                success: false,
                message: format!("Failed to register tool: {}", e),
                tool: None,
            })),
        }
    }

    async fn unregister_tool(
        &self,
        request: Request<ToolUnregisterRequest>,
    ) -> Result<Response<ToolRegistryResponse>, Status> {
        if !self.state.legacy_tools {
            return Err(Status::permission_denied(
                "Legacy hub tools are disabled. Let the client harness execute its tools.",
            ));
        }
        let req = request.into_inner();

        match self
            .state
            .tool_registry
            .write()
            .unwrap()
            .unregister_tool(&req.tool_id)
        {
            Ok(()) => Ok(Response::new(ToolRegistryResponse {
                success: true,
                message: "Tool unregistered successfully".to_string(),
                tool: None,
            })),
            Err(e) => Ok(Response::new(ToolRegistryResponse {
                success: false,
                message: format!("Failed to unregister tool: {}", e),
                tool: None,
            })),
        }
    }

    async fn update_tool(
        &self,
        request: Request<ToolUpdateRequest>,
    ) -> Result<Response<ToolRegistryResponse>, Status> {
        if !self.state.legacy_tools {
            return Err(Status::permission_denied(
                "Legacy hub tools are disabled. Let the client harness execute its tools.",
            ));
        }
        let req = request.into_inner();

        let tool = convert_protobuf_tool_to_common(req.tool.unwrap_or_default())
            .map_err(|e| Status::internal(format!("Failed to convert tool: {}", e)))?;

        match self
            .state
            .tool_registry
            .write()
            .unwrap()
            .update_tool(&req.tool_id, tool.clone())
        {
            Ok(()) => Ok(Response::new(ToolRegistryResponse {
                success: true,
                message: "Tool updated successfully".to_string(),
                tool: Some(convert_common_tool_to_protobuf(&tool)),
            })),
            Err(e) => Ok(Response::new(ToolRegistryResponse {
                success: false,
                message: format!("Failed to update tool: {}", e),
                tool: None,
            })),
        }
    }

    async fn list_tools(
        &self,
        request: Request<ToolListRequest>,
    ) -> Result<Response<ToolListResponse>, Status> {
        if !self.state.legacy_tools {
            return Err(Status::permission_denied(
                "Legacy hub tools are disabled. Let the client harness execute its tools.",
            ));
        }
        let req = request.into_inner();

        let protobuf_tools: Vec<indigo_common::inference::ToolDefinition> =
            if req.tool_type.is_empty() {
                let registry = self.state.tool_registry.read().unwrap();
                registry
                    .list_tools()
                    .into_iter()
                    .map(convert_common_tool_to_protobuf)
                    .collect()
            } else {
                // Filter by tool type
                let tool_type = match req.tool_type.as_str() {
                    "NATIVE" => Ok(indigo_common::ToolType::Native),
                    "WASM" => Ok(indigo_common::ToolType::Wasm),
                    "HTTP" => Ok(indigo_common::ToolType::Http),
                    "MCP" => Ok(indigo_common::ToolType::Mcp),
                    "CLI" => Ok(indigo_common::ToolType::Cli),
                    _ => Err("Invalid tool type"),
                };

                match tool_type {
                    Ok(t) => {
                        let registry = self.state.tool_registry.read().unwrap();
                        registry
                            .list_tools_by_type(&t)
                            .into_iter()
                            .map(convert_common_tool_to_protobuf)
                            .collect()
                    }
                    Err(_) => vec![],
                }
            };

        Ok(Response::new(ToolListResponse {
            tools: protobuf_tools,
        }))
    }

    async fn execute_mcp_tool(
        &self,
        request: Request<McpToolExecutionRequest>,
    ) -> Result<Response<McpToolExecutionResponse>, Status> {
        if !self.state.legacy_tools {
            return Err(Status::permission_denied(
                "Legacy hub tools are disabled. Let the client harness execute its tools.",
            ));
        }
        let req = request.into_inner();

        let server_name = req.server_name.clone();
        let tool_name = req.tool_name.clone();
        let arguments_json = req.arguments_json.clone();

        let result = {
            let executor = self.state.tool_executor.write().await;
            executor
                .execute_mcp_tool_direct(&server_name, &tool_name, &arguments_json)
                .await
        };

        match result {
            Ok(result) => Ok(Response::new(McpToolExecutionResponse {
                result,
                success: true,
                error: String::new(),
            })),
            Err(e) => Ok(Response::new(McpToolExecutionResponse {
                result: String::new(),
                success: false,
                error: e.to_string(),
            })),
        }
    }
}

// Helper functions to convert between protobuf and common tool definitions
fn convert_protobuf_tool_to_common(
    proto_tool: indigo_common::inference::ToolDefinition,
) -> Result<indigo_common::ToolDefinition, Box<dyn std::error::Error>> {
    use indigo_common::inference::tool_config::Config as ProtoConfig;
    use indigo_common::ToolConfig;
    use indigo_common::ToolType;

    let tool_type_enum = indigo_common::inference::ToolType::try_from(proto_tool.r#type)
        .map_err(|_| "Invalid tool type")?;

    let tool_type = match tool_type_enum {
        indigo_common::inference::ToolType::Native => ToolType::Native,
        indigo_common::inference::ToolType::Wasm => ToolType::Wasm,
        indigo_common::inference::ToolType::Http => ToolType::Http,
        indigo_common::inference::ToolType::Mcp => ToolType::Mcp,
        indigo_common::inference::ToolType::Cli => ToolType::Cli,
    };

    let parameters: serde_json::Value = serde_json::from_str(&proto_tool.parameters_schema)?;

    let config = if let Some(proto_tool_config) = proto_tool.config {
        if let Some(proto_config) = proto_tool_config.config {
            match proto_config {
                ProtoConfig::Wasm(wasm_config) => ToolConfig::Wasm(indigo_common::WasmConfig {
                    module_path: wasm_config.module_path.clone(),
                    function_name: wasm_config.function_name.clone(),
                    environment: wasm_config.environment.clone(),
                    memory_limit: wasm_config.memory_limit,
                    timeout: wasm_config.timeout,
                }),
                ProtoConfig::Http(http_config) => ToolConfig::Http(indigo_common::HttpConfig {
                    endpoint: http_config.endpoint.clone(),
                    method: http_config.method.clone(),
                    headers: http_config.headers.clone(),
                    auth_type: http_config.auth_type.clone(),
                    auth_token: http_config.auth_token.clone(),
                    verify_ssl: http_config.verify_ssl,
                }),
                ProtoConfig::Mcp(mcp_config) => ToolConfig::Mcp(indigo_common::McpConfig {
                    server_name: mcp_config.server_name.clone(),
                    server_type: mcp_config.server_type.clone(),
                    args: mcp_config.args.clone(),
                    environment: mcp_config.environment.clone(),
                    endpoint: mcp_config.endpoint.clone(),
                }),
                ProtoConfig::Cli(cli_config) => ToolConfig::Cli(indigo_common::CliConfig {
                    command: cli_config.command.clone(),
                    args: cli_config.args.clone(),
                    working_dir: cli_config.working_dir.clone(),
                    environment: cli_config.environment.clone(),
                    timeout: cli_config.timeout,
                }),
                ProtoConfig::Native(native_config) => {
                    ToolConfig::Native(indigo_common::NativeConfig {
                        name: native_config.name.clone(),
                    })
                }
            }
        } else {
            return Err("Missing tool config inner value".into());
        }
    } else {
        return Err("Missing tool config".into());
    };

    Ok(indigo_common::ToolDefinition {
        id: proto_tool.id,
        name: proto_tool.name,
        description: proto_tool.description,
        parameters,
        tool_type,
        config,
        permissions: proto_tool.permissions,
        node_compatible: proto_tool.node_compatible,
        context: indigo_common::ToolContext::Both, // Default to Both for converted tools
        created_at: proto_tool.created_at,
        updated_at: proto_tool.updated_at,
        format: None,
    })
}

fn convert_common_tool_to_protobuf(
    common_tool: &indigo_common::ToolDefinition,
) -> indigo_common::inference::ToolDefinition {
    use indigo_common::ToolConfig;
    use indigo_common::ToolType;

    let tool_type = match common_tool.tool_type {
        ToolType::Native => indigo_common::inference::ToolType::Native,
        ToolType::Wasm => indigo_common::inference::ToolType::Wasm,
        ToolType::Http => indigo_common::inference::ToolType::Http,
        ToolType::Mcp => indigo_common::inference::ToolType::Mcp,
        ToolType::Cli => indigo_common::inference::ToolType::Cli,
    };

    let parameters_schema = serde_json::to_string(&common_tool.parameters).unwrap_or_default();

    let config = match &common_tool.config {
        ToolConfig::Wasm(wasm) => Some(indigo_common::inference::ToolConfig {
            config: Some(indigo_common::inference::tool_config::Config::Wasm(
                indigo_common::inference::WasmConfig {
                    module_path: wasm.module_path.clone(),
                    function_name: wasm.function_name.clone(),
                    environment: wasm.environment.clone(),
                    memory_limit: wasm.memory_limit,
                    timeout: wasm.timeout,
                },
            )),
        }),
        ToolConfig::Http(http) => Some(indigo_common::inference::ToolConfig {
            config: Some(indigo_common::inference::tool_config::Config::Http(
                indigo_common::inference::HttpConfig {
                    endpoint: http.endpoint.clone(),
                    method: http.method.clone(),
                    headers: http.headers.clone(),
                    auth_type: http.auth_type.clone(),
                    auth_token: http.auth_token.clone(),
                    verify_ssl: http.verify_ssl,
                },
            )),
        }),
        ToolConfig::Mcp(mcp) => Some(indigo_common::inference::ToolConfig {
            config: Some(indigo_common::inference::tool_config::Config::Mcp(
                indigo_common::inference::McpConfig {
                    server_name: mcp.server_name.clone(),
                    server_type: mcp.server_type.clone(),
                    args: mcp.args.clone(),
                    environment: mcp.environment.clone(),
                    endpoint: mcp.endpoint.clone(),
                },
            )),
        }),
        ToolConfig::Cli(cli) => Some(indigo_common::inference::ToolConfig {
            config: Some(indigo_common::inference::tool_config::Config::Cli(
                indigo_common::inference::CliConfig {
                    command: cli.command.clone(),
                    args: cli.args.clone(),
                    working_dir: cli.working_dir.clone(),
                    environment: cli.environment.clone(),
                    timeout: cli.timeout,
                },
            )),
        }),
        ToolConfig::Native(native) => Some(indigo_common::inference::ToolConfig {
            config: Some(indigo_common::inference::tool_config::Config::Native(
                indigo_common::inference::NativeConfig {
                    name: native.name.clone(),
                },
            )),
        }),
    };

    indigo_common::inference::ToolDefinition {
        name: common_tool.name.clone(),
        description: common_tool.description.clone(),
        parameters_schema,
        required: serde_json::to_string(&serde_json::json!([])).unwrap_or_default(),
        id: common_tool.id.clone(),
        r#type: tool_type as i32,
        config,
        permissions: common_tool.permissions.clone(),
        node_compatible: common_tool.node_compatible,
        created_at: common_tool.created_at.clone(),
        updated_at: common_tool.updated_at.clone(),
    }
}

mod openai;

use clap::Parser;

#[derive(Parser, Debug)]
#[command(author, version, about = "Indigo model-aware inference hub")]
struct Cli {
    #[arg(long, default_value = "127.0.0.1")]
    bind: std::net::IpAddr,
    #[arg(long, default_value_t = 3001)]
    http_port: u16,
    #[arg(long, default_value_t = 3002)]
    grpc_port: u16,
    #[arg(long)]
    model_dir: Vec<std::path::PathBuf>,
    #[arg(long)]
    node_binary: Option<std::path::PathBuf>,
    #[arg(long, default_value = "logs")]
    log_dir: std::path::PathBuf,
    /// Enable deprecated hub-side tools only on a trusted machine.
    #[arg(long)]
    enable_legacy_tools: bool,
    /// Additional permitted browser origin, e.g. http://192.168.1.10:3000.
    #[arg(long)]
    cors_origin: Vec<String>,
    /// Spawn the first local GGUF as a managed gRPC node.
    #[arg(long)]
    with_sidecar: bool,
    #[arg(long, default_value_t = 999)]
    sidecar_gpu_layers: u32,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Cli::parse();
    let shutdown = shutdown_signal()?;
    tokio::pin!(shutdown);
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();
    let http_addr = std::net::SocketAddr::new(args.bind, args.http_port);
    let grpc_addr = std::net::SocketAddr::new(args.bind, args.grpc_port);
    let local_hub_ip = if args.bind.is_unspecified() {
        if args.bind.is_ipv6() {
            "::1".parse().unwrap()
        } else {
            "127.0.0.1".parse().unwrap()
        }
    } else {
        args.bind
    };
    // Bind both listeners before accepting requests; port failures are startup failures.
    let http_listener = tokio::net::TcpListener::bind(http_addr).await?;
    let grpc_listener = tokio::net::TcpListener::bind(grpc_addr).await?;
    let mut model_dirs = args.model_dir;
    if model_dirs.is_empty() {
        model_dirs = [
            "models",
            "target/debug/models",
            "target/release/models",
            "indigo-core/target/debug/models",
            "indigo-core/crates/indigo-node/models",
            "indigo-core/crates/indigo-hub/models",
        ]
        .into_iter()
        .map(std::path::PathBuf::from)
        .collect();
    }
    let state = AppState {
        nodes: Arc::new(RwLock::new(HashMap::new())),
        agents: Arc::new(RwLock::new(load_agents())),
        next_node: Arc::new(RwLock::new(HashMap::new())),
        spawned_processes: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        cluster: cluster::ClusterConfig {
            hub_url: format!(
                "http://{}",
                std::net::SocketAddr::new(local_hub_ip, args.grpc_port)
            ),
            model_dirs,
            node_binary: args.node_binary,
            log_dir: args.log_dir,
        },
        legacy_tools: args.enable_legacy_tools,
        tool_registry: Arc::new(RwLock::new(ToolRegistry::with_builtins(
            args.enable_legacy_tools,
        ))),
        tool_executor: Arc::new(tokio::sync::RwLock::new(ToolExecutor::new())),
    };
    let monitor = tokio::spawn(cluster::monitor(state.clone()));
    let cors = cors::layer(&args.cors_origin)?;
    let mut app = Router::new()
        .route("/", get(health_check))
        .route("/health", get(health_check))
        .route("/nodes", get(list_nodes).post(spawn_node))
        .route("/nodes/{id}", delete(delete_node))
        .route("/models", get(list_models))
        .route("/agents", get(list_agents).post(create_agent))
        .route(
            "/agents/{id}",
            get(get_agent).put(update_agent).delete(delete_agent_http),
        )
        .route("/inference", post(trigger_inference))
        .route("/ws", get(ws_handler))
        .route("/v1/chat/completions", post(openai::chat_completions))
        .route("/v1/models", get(openai::list_openai_models));
    if args.enable_legacy_tools {
        app = app
            .route("/v1/tools", get(list_tools_http).post(register_tool_http))
            .route(
                "/v1/tools/{id}",
                put(update_tool_http).delete(unregister_tool_http),
            )
            .route("/v1/tools/legacy", get(list_tools_legacy))
            .route(
                "/v1/mcp-servers",
                get(list_mcp_servers_http).post(register_mcp_server_http),
            );
    }
    let app = app
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024))
        .layer(cors)
        .with_state(state.clone());
    let grpc_service = InferenceServiceServer::new(HubGrpcService {
        state: state.clone(),
    })
    .max_decoding_message_size(64 * 1024 * 1024)
    .max_encoding_message_size(64 * 1024 * 1024);
    tracing::info!(%http_addr, %grpc_addr, "Indigo hub ready");
    if args.with_sidecar {
        let inventory = cluster::scan_models(&state.cluster.model_dirs);
        if let Some(model) = inventory.into_iter().find(|m| !m.is_projector) {
            let payload = SpawnNodePayload {
                port: 50050,
                model_file: Some(model.file),
                model_name: None,
                model_repo: None,
                gpu_layers: Some(args.sidecar_gpu_layers),
                mmproj_file: None,
                n_ctx: None,
                backend_url: None,
                backend_model: None,
                llama_server: None,
                rpc_servers: None,
            };
            if let Err((_, error)) = spawn_node(State(state.clone()), Json(payload)).await {
                tracing::error!(%error, "Could not start default node");
            }
        } else {
            tracing::warn!("No GGUF models found; default node was not started.");
        }
    }
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let mut grpc_shutdown = shutdown_rx.clone();
    let mut http_shutdown = shutdown_rx;
    let grpc = Server::builder()
        .add_service(grpc_service)
        .serve_with_incoming_shutdown(
            tokio_stream::wrappers::TcpListenerStream::new(grpc_listener),
            async move {
                let _ = grpc_shutdown.changed().await;
            },
        );
    let http = axum::serve(http_listener, app).with_graceful_shutdown(async move {
        let _ = http_shutdown.changed().await;
    });
    let servers = async {
        tokio::try_join!(async { grpc.await.map_err(anyhow::Error::from) }, async {
            http.await.map_err(anyhow::Error::from)
        })
    };
    tokio::pin!(servers);
    let mut outcome = Ok(());
    let mut servers_finished = false;
    tokio::select! {
        result = &mut servers => { servers_finished = true; if let Err(error) = result { outcome = Err(error); } },
        _ = &mut shutdown => {},
    }
    let _ = shutdown_tx.send(true);
    monitor.abort();
    // Stop and reap owned processes before returning from the runtime.
    let owned: Vec<_> = state
        .spawned_processes
        .lock()
        .await
        .keys()
        .cloned()
        .collect();
    for id in owned {
        let _ = delete_node(Path(id), State(state.clone())).await;
    }
    if !servers_finished {
        let _ = tokio::time::timeout(Duration::from_secs(5), &mut servers).await;
    }
    outcome
}

fn shutdown_signal() -> anyhow::Result<impl std::future::Future<Output = ()>> {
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

fn save_agents(agents: &HashMap<String, AgentConfig>) {
    if let Ok(file) = std::fs::File::create("agents.json") {
        let _ = serde_json::to_writer_pretty(file, agents);
    }
}

fn load_agents() -> HashMap<String, AgentConfig> {
    if let Ok(file) = std::fs::File::open("agents.json") {
        if let Ok(agents) = serde_json::from_reader(file) {
            return agents;
        }
    }
    HashMap::new()
}

pub(crate) fn prettify_model_name(filename: &str) -> String {
    // 1. Remove common prefixes
    let mut name = filename.replace("models--", "");

    // 2. Remove extension
    if name.ends_with(".gguf") {
        name = name[..name.len() - 5].to_string();
    }

    // 3. Clean up User/Org names if present (e.g. "microsoft--")
    if let Some(idx) = name.find("--") {
        if idx + 2 < name.len() {
            name = name[idx + 2..].to_string();
        }
    }

    // 4. Replace separators
    name = name.replace("-", " ").replace("_", " ");

    name
}

async fn health_check(State(state): State<AppState>) -> Json<serde_json::Value> {
    let nodes = state.nodes.read().unwrap();
    Json(
        serde_json::json!({"status":"ok","version":env!("CARGO_PKG_VERSION"),"nodes":nodes.len(),
        "online_nodes":nodes.values().filter(|n| n.status == "Online").count(), "legacy_tools":state.legacy_tools, "inference_endpoint":"/v1"}),
    )
}

async fn list_nodes(State(state): State<AppState>) -> Json<Vec<NodeInfo>> {
    let nodes = match state.nodes.read() {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("Failed to read nodes for listing: {}", e);
            return Json(Vec::new());
        }
    };
    let mut list: Vec<NodeInfo> = nodes.values().cloned().collect();
    list.sort_by(|a, b| a.id.cmp(&b.id));
    Json(list)
}

async fn list_agents(State(state): State<AppState>) -> Json<Vec<AgentConfig>> {
    let nodes = match state.nodes.read() {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("Failed to read nodes for agent listing: {}", e);
            return Json(Vec::new());
        }
    };

    let available_models: HashSet<String> = nodes
        .values()
        .filter(|n| n.status == "Online")
        .map(|n| n.model_name.clone())
        .collect();

    let mut agents = match state.agents.write() {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("Failed to write agents lock: {}", e);
            return Json(Vec::new());
        }
    };
    let mut list: Vec<AgentConfig> = agents.values().cloned().collect();

    for agent in &mut list {
        if available_models.contains(&agent.model) {
            agent.status = "Online".to_string();
        } else {
            agent.status = "Offline".to_string();
        }
    }

    for agent in &list {
        if let Some(stored_agent) = agents.get_mut(&agent.id) {
            stored_agent.status = agent.status.clone();
        }
    }

    list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Json(list)
}

#[derive(serde::Deserialize)]
struct CreateAgentPayload {
    name: String,
    system_prompt: String,
    model: String,
}

async fn create_agent(
    State(state): State<AppState>,
    Json(payload): Json<CreateAgentPayload>,
) -> Result<Json<AgentConfig>, StatusCode> {
    let model_exists = {
        let nodes = match state.nodes.read() {
            Ok(guard) => guard,
            Err(e) => {
                eprintln!("Failed to read nodes for agent creation: {}", e);
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
        };
        nodes
            .values()
            .any(|n| n.model_name == payload.model && n.status == "Online")
    };

    let id = uuid::Uuid::new_v4().to_string();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let agent = AgentConfig {
        id: id.clone(),
        name: payload.name,
        system_prompt: payload.system_prompt,
        model: payload.model,
        created_at: now,
        status: if model_exists {
            "Online".into()
        } else {
            "Offline".into()
        },
        tool_format: None,
    };

    // Store the agent
    {
        let mut agents = match state.agents.write() {
            Ok(guard) => guard,
            Err(e) => {
                eprintln!("Failed to write agents lock for creation: {}", e);
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
        };
        agents.insert(id.clone(), agent.clone());
        save_agents(&agents);
    }

    Ok(Json(agent))
}

async fn get_agent(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<AgentConfig>, StatusCode> {
    let agents = match state.agents.read() {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("Failed to read agents lock: {}", e);
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    match agents.get(&id) {
        Some(agent) => Ok(Json(agent.clone())),
        None => Err(StatusCode::NOT_FOUND),
    }
}

async fn update_agent(
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(payload): Json<CreateAgentPayload>,
) -> Result<Json<AgentConfig>, StatusCode> {
    let mut agents = match state.agents.write() {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("Failed to write agents lock for update: {}", e);
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    let is_online = {
        let nodes = match state.nodes.read() {
            Ok(guard) => guard,
            Err(e) => {
                eprintln!("Failed to read nodes for agent update: {}", e);
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
        };
        nodes
            .values()
            .any(|n| n.model_name == payload.model && n.status == "Online")
    };

    if let Some(agent) = agents.get_mut(&id) {
        agent.name = payload.name;
        agent.system_prompt = payload.system_prompt;
        agent.model = payload.model;
        agent.status = if is_online {
            "Online".into()
        } else {
            "Offline".into()
        };

        let updated_agent = agent.clone();

        // Release the lock before saving
        drop(agents);
        {
            let agents_for_save = match state.agents.read() {
                Ok(guard) => guard,
                Err(e) => {
                    eprintln!("Failed to read agents for saving: {}", e);
                    return Ok(Json(updated_agent));
                }
            };
            save_agents(&agents_for_save);
        }

        Ok(Json(updated_agent))
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

async fn delete_agent_http(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let mut agents = match state.agents.write() {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("Failed to write agents lock for deletion: {}", e);
            return Err((
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to access agent registry",
            ));
        }
    };
    if agents.remove(&id).is_some() {
        save_agents(&agents);
        Ok((axum::http::StatusCode::OK, "Agent deleted"))
    } else {
        Err((axum::http::StatusCode::NOT_FOUND, "Agent not found"))
    }
}

async fn list_tools_legacy(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(
        serde_json::json!({"tools":state.tool_executor.read().await.get_tool_definitions(),"deprecated":true}),
    )
}

// New tool management HTTP endpoints
async fn list_tools_http(
    State(state): State<AppState>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Json<Vec<ToolDefinition>> {
    let registry = match state.tool_registry.read() {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("Failed to read tool registry for HTTP listing: {}", e);
            return Json(Vec::new());
        }
    };

    let all_tools = registry.list_tools();

    // Filter by context if specified
    let filtered_tools = if let Some(context) = params.get("context") {
        match context.as_str() {
            "web" => all_tools
                .into_iter()
                .filter(|t| {
                    matches!(
                        t.context,
                        indigo_common::ToolContext::WebChat | indigo_common::ToolContext::Both
                    )
                })
                .cloned()
                .collect(),
            "cli" => all_tools
                .into_iter()
                .filter(|t| {
                    matches!(
                        t.context,
                        indigo_common::ToolContext::CliInterface | indigo_common::ToolContext::Both
                    )
                })
                .cloned()
                .collect(),
            _ => all_tools.into_iter().cloned().collect(),
        }
    } else {
        all_tools.into_iter().cloned().collect()
    };

    Json(filtered_tools)
}

async fn register_tool_http(
    State(state): State<AppState>,
    Json(tool): Json<ToolDefinition>,
) -> Json<CommonToolRegistryResponse> {
    let mut registry = match state.tool_registry.write() {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("Failed to write tool registry lock for registration: {}", e);
            return Json(CommonToolRegistryResponse {
                success: false,
                message: "Failed to access tool registry".to_string(),
                tool: None,
            });
        }
    };

    match registry.register_tool(tool.clone()) {
        Ok(()) => Json(CommonToolRegistryResponse {
            success: true,
            message: "Tool registered successfully".to_string(),
            tool: Some(tool),
        }),
        Err(e) => Json(CommonToolRegistryResponse {
            success: false,
            message: format!("Failed to register tool: {}", e),
            tool: None,
        }),
    }
}

async fn update_tool_http(
    State(state): State<AppState>,
    Path(tool_id): Path<String>,
    Json(tool): Json<ToolDefinition>,
) -> Json<CommonToolRegistryResponse> {
    let mut registry = match state.tool_registry.write() {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("Failed to write tool registry lock for update: {}", e);
            return Json(CommonToolRegistryResponse {
                success: false,
                message: "Failed to access tool registry".to_string(),
                tool: None,
            });
        }
    };

    match registry.update_tool(&tool_id, tool.clone()) {
        Ok(()) => Json(CommonToolRegistryResponse {
            success: true,
            message: "Tool updated successfully".to_string(),
            tool: Some(tool),
        }),
        Err(e) => Json(CommonToolRegistryResponse {
            success: false,
            message: format!("Failed to update tool: {}", e),
            tool: None,
        }),
    }
}

async fn unregister_tool_http(
    State(state): State<AppState>,
    Path(tool_id): Path<String>,
) -> Json<CommonToolRegistryResponse> {
    let mut registry = match state.tool_registry.write() {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!(
                "Failed to write tool registry lock for unregistration: {}",
                e
            );
            return Json(CommonToolRegistryResponse {
                success: false,
                message: "Failed to access tool registry".to_string(),
                tool: None,
            });
        }
    };

    match registry.unregister_tool(&tool_id) {
        Ok(()) => Json(CommonToolRegistryResponse {
            success: true,
            message: "Tool unregistered successfully".to_string(),
            tool: None,
        }),
        Err(e) => Json(CommonToolRegistryResponse {
            success: false,
            message: format!("Failed to unregister tool: {}", e),
            tool: None,
        }),
    }
}

#[derive(serde::Deserialize)]
struct McpServerRequest {
    server_name: String,
    server_type: String,
    command: Option<String>,
    args: Option<Vec<String>>,
    endpoint: Option<String>,
    environment: Option<std::collections::HashMap<String, String>>,
}

async fn list_mcp_servers_http(State(state): State<AppState>) -> Json<serde_json::Value> {
    let servers = state.tool_executor.read().await.list_mcp_servers();
    Json(serde_json::json!({ "servers": servers }))
}

async fn register_mcp_server_http(
    State(state): State<AppState>,
    Json(req): Json<McpServerRequest>,
) -> Json<serde_json::Value> {
    use indigo_common::McpConfig;

    let mut args = req.args.unwrap_or_default();
    if let Some(cmd) = req.command {
        if !args.contains(&cmd) {
            args.insert(0, cmd);
        }
    }

    let config = McpConfig {
        server_name: req.server_name.clone(),
        server_type: req.server_type.clone(),
        args,
        environment: req.environment.unwrap_or_default(),
        endpoint: req.endpoint.unwrap_or_default(),
    };

    match state
        .tool_executor
        .write()
        .await
        .register_mcp_server(&config)
        .await
    {
        Ok(()) => Json(serde_json::json!({
            "success": true,
            "message": format!("MCP server '{}' registered successfully", req.server_name)
        })),
        Err(e) => Json(serde_json::json!({
            "success": false,
            "message": format!("Failed to register MCP server: {}", e)
        })),
    }
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(|socket| handle_socket(socket, state))
}

async fn handle_socket(socket: WebSocket, state: AppState) {
    let (sender, mut receiver) = socket.split();
    let sender = Arc::new(Mutex::new(sender));
    let mut running: Option<tokio::task::JoinHandle<()>> = None;
    while let Some(Ok(message)) = receiver.next().await {
        let Message::Text(text) = message else {
            continue;
        };
        if running.as_ref().is_some_and(|task| !task.is_finished()) {
            let _ = send_error(&sender, "A request is already running on this connection.").await;
            continue;
        }
        let state = state.clone();
        let sender = sender.clone();
        running = Some(tokio::spawn(async move {
            let mut request: InferenceRequest = match serde_json::from_str(&text) {
                Ok(request) => request,
                Err(error) => {
                    let _ = send_error(&sender, &format!("Invalid request: {error}")).await;
                    return;
                }
            };
            if request.max_tokens == 0
                || request.max_tokens > 1_048_576
                || !request.temperature.is_finite()
                || !(0.0..=2.0).contains(&request.temperature)
            {
                let _ = send_error(&sender, "Invalid max_tokens or temperature.").await;
                return;
            }
            if let Some(id) = &request.agent_id {
                let preset = state
                    .agents
                    .read()
                    .ok()
                    .and_then(|agents| agents.get(id).cloned());
                let Some(preset) = preset else {
                    let _ = send_error(&sender, "Chat preset was not found.").await;
                    return;
                };
                request.model = Some(preset.model);
                let prompt = request.prompt.clone();
                let messages = request.messages.get_or_insert_with(|| {
                    vec![ChatMessage {
                        role: "user".into(),
                        content: serde_json::json!(prompt),
                        tool_calls: None,
                        tool_call_id: None,
                    }]
                });
                messages.insert(
                    0,
                    ChatMessage {
                        role: "system".into(),
                        content: serde_json::json!(preset.system_prompt),
                        tool_calls: None,
                        tool_call_id: None,
                    },
                );
            }
            let address = match request.model.as_deref().filter(|m| !m.is_empty()) {
                Some(model) => state.get_next_node_for_model(model),
                None => state.get_next_node(),
            };
            let Some(address) = address else {
                let _ = send_error(&sender, "No online node serves the selected model.").await;
                return;
            };
            let mut client = match tokio::time::timeout(
                Duration::from_secs(5),
                InferenceServiceClient::connect(address),
            )
            .await
            {
                Ok(Ok(client)) => client
                    .max_decoding_message_size(64 * 1024 * 1024)
                    .max_encoding_message_size(64 * 1024 * 1024),
                _ => {
                    let _ = send_error(&sender, "Could not connect to the inference node.").await;
                    return;
                }
            };
            let prompt = request
                .messages
                .as_ref()
                .and_then(|m| serde_json::to_string(m).ok())
                .unwrap_or(request.prompt);
            let grpc_request = GrpcInferenceRequest {
                prompt,
                model_name: request
                    .model
                    .as_deref()
                    .and_then(|m| state.resolve_model_name(m))
                    .unwrap_or_default(),
                max_tokens: request.max_tokens as u32,
                temperature: request.temperature,
                ..Default::default()
            };
            let mut stream = match client.run_inference(Request::new(grpc_request)).await {
                Ok(response) => response.into_inner(),
                Err(error) => {
                    let _ = send_error(&sender, &error.to_string()).await;
                    return;
                }
            };
            let mut completed = false;
            loop {
                match tokio::time::timeout(Duration::from_secs(300), stream.message()).await {
                    Ok(Ok(Some(response))) => {
                        let status = map_status(&response);
                        completed = response.status != 0;
                        if send_json(
                            &sender,
                            &InferenceResponse {
                                token: response.token,
                                status,
                            },
                        )
                        .await
                        .is_err()
                        {
                            return;
                        }
                        if completed {
                            break;
                        }
                    }
                    Ok(Ok(None)) => break,
                    Ok(Err(error)) => {
                        let _ = send_error(&sender, &error.to_string()).await;
                        return;
                    }
                    Err(_) => {
                        let _ =
                            send_error(&sender, "Inference timed out waiting for output.").await;
                        return;
                    }
                }
            }
            if !completed {
                let _ = send_error(
                    &sender,
                    "Node ended the stream without a completion status.",
                )
                .await;
            }
        }));
    }
    if let Some(task) = running {
        task.abort();
    }
}

fn map_status(resp: &GrpcInferenceResponse) -> MessageStatus {
    match resp.status {
        0 => MessageStatus::Streaming,
        1 => MessageStatus::Success,
        2 => MessageStatus::Error(resp.error_message.clone()),
        3 => {
            if let Some(tc) = &resp.tool_call {
                MessageStatus::ToolCall(ToolCallInfo {
                    function_name: tc.function_name.clone(),
                    arguments_json: tc.arguments_json.clone(),
                })
            } else {
                MessageStatus::Error("ToolCall missing data".into())
            }
        }
        _ => MessageStatus::Error("Unknown status".to_string()),
    }
}

async fn send_json(
    sender: &Arc<Mutex<futures::stream::SplitSink<WebSocket, Message>>>,
    resp: &InferenceResponse,
) -> Result<(), axum::Error> {
    if let Ok(json) = serde_json::to_string(resp) {
        let mut s = sender.lock().await;
        s.send(Message::Text(json.into())).await.map_err(|e| {
            eprintln!("WS send error: {}", e);
            axum::Error::new(e)
        })?;
    }
    Ok(())
}

async fn send_error(
    sender: &Arc<Mutex<futures::stream::SplitSink<WebSocket, Message>>>,
    msg: &str,
) -> Result<(), axum::Error> {
    let resp = InferenceResponse {
        token: "".into(),
        status: MessageStatus::Error(msg.to_string()),
    };
    send_json(sender, &resp).await
}

async fn trigger_inference(
    State(state): State<AppState>,
    Json(payload): Json<InferenceRequest>,
) -> impl IntoResponse {
    let messages = payload.messages.unwrap_or_else(|| {
        vec![ChatMessage {
            role: "user".into(),
            content: serde_json::json!(payload.prompt),
            tool_calls: None,
            tool_call_id: None,
        }]
    });
    let model = payload.model.or_else(|| {
        payload.agent_id.and_then(|id| {
            state
                .agents
                .read()
                .ok()
                .and_then(|agents| agents.get(&id).map(|a| a.model.clone()))
        })
    });
    let Some(model) = model else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":"Select a model, or use /v1/chat/completions."})),
        )
            .into_response();
    };
    openai::chat_completions(State(state), Ok(Json(serde_json::json!({"model":model,"messages":messages,"max_tokens":payload.max_tokens,"temperature":payload.temperature,"stream":false})))).await.into_response()
}
