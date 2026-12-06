use super::*;

fn state() -> AppState {
    AppState {
        nodes: Arc::new(RwLock::new(HashMap::new())),
        agents: Arc::new(RwLock::new(HashMap::new())),
        next_node: Arc::new(RwLock::new(HashMap::new())),
        spawned_processes: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        cluster: cluster::ClusterConfig {
            hub_url: "http://127.0.0.1:3002".into(),
            model_dirs: Vec::new(),
            node_binary: None,
            log_dir: "logs".into(),
        },
        legacy_tools: false,
        tool_registry: Arc::new(RwLock::new(ToolRegistry::with_builtins(false))),
        tool_executor: Arc::new(tokio::sync::RwLock::new(ToolExecutor::new())),
    }
}
fn add(state: &AppState, id: &str, model: &str, status: &str) {
    state.nodes.write().unwrap().insert(
        id.into(),
        NodeInfo {
            id: id.into(),
            address: format!("http://{id}:50050"),
            port: 50050,
            mcp_port: None,
            http_port: None,
            model_name: model.into(),
            is_local: false,
            status: status.into(),
            tool_capabilities: None,
            managed: false,
            last_seen: None,
            error: None,
            protocol_version: 2,
            backend: None,
            runtime_version: None,
        },
    );
}
#[test]
fn scheduler_requires_ready_matching_models_and_balances_replicas() {
    let state = state();
    add(&state, "a", "Qwen3.5.gguf", "Online");
    add(&state, "b", "Qwen3.5.gguf", "Online");
    add(&state, "c", "different.gguf", "Online");
    add(&state, "d", "Qwen3.5.gguf", "Starting");
    add(&state, "e", "Qwen3.5.gguf", "Offline");
    assert_eq!(
        state.get_next_node_for_model("Qwen3.5.gguf"),
        Some("http://a:50050".into())
    );
    assert_eq!(
        state.get_next_node_for_model("Qwen3.5.gguf"),
        Some("http://b:50050".into())
    );
    assert!(state.get_next_node_for_model("unknown").is_none());
    assert!(state.get_next_node_for_model("Qwen3.5").is_some());
}
#[test]
fn exact_model_id_takes_priority_over_display_alias() {
    let state = state();
    add(&state, "a", "My-Model.gguf", "Online");
    add(&state, "b", "My Model", "Online");
    assert_eq!(
        state.get_next_node_for_model("My Model"),
        Some("http://b:50050".into())
    );
}
#[test]
fn aliases_resolve_to_one_canonical_serving_id() {
    let state = state();
    add(&state, "a", "My-Model.gguf", "Online");
    assert_eq!(
        state.resolve_model_name("My Model"),
        Some("My-Model.gguf".into())
    );
    add(&state, "b", "My_Model.gguf", "Online");
    assert!(state.resolve_model_name("My Model").is_none());
    assert_eq!(
        state.resolve_model_name("My-Model.gguf"),
        Some("My-Model.gguf".into())
    );
}
#[test]
fn interleaved_model_requests_do_not_starve_replicas() {
    let state = state();
    add(&state, "a1", "A", "Online");
    add(&state, "a2", "A", "Online");
    add(&state, "b1", "B", "Online");
    add(&state, "b2", "B", "Online");
    assert_eq!(
        state.get_next_node_for_model("A"),
        Some("http://a1:50050".into())
    );
    assert_eq!(
        state.get_next_node_for_model("B"),
        Some("http://b1:50050".into())
    );
    assert_eq!(
        state.get_next_node_for_model("A"),
        Some("http://a2:50050".into())
    );
    assert_eq!(
        state.get_next_node_for_model("B"),
        Some("http://b2:50050".into())
    );
}
#[tokio::test]
async fn old_workers_fail_with_actionable_protocol_error() {
    let service = HubGrpcService { state: state() };
    let error = service
        .register_node(Request::new(NodeRegistration {
            node_id: "old".into(),
            model_name: "model".into(),
            address: "http://127.0.0.1:50050".into(),
            port: 50050,
            ..Default::default()
        }))
        .await
        .unwrap_err();
    assert_eq!(error.code(), tonic::Code::FailedPrecondition);
}
#[tokio::test]
async fn invalid_spawn_inputs_fail_before_process_launch() {
    let state = state();
    let payload = SpawnNodePayload {
        port: 0,
        model_file: None,
        model_name: None,
        model_repo: None,
        gpu_layers: None,
        mmproj_file: None,
        n_ctx: None,
        backend_url: None,
        backend_model: None,
        llama_server: None,
        rpc_servers: None,
    };
    assert_eq!(
        spawn_node(State(state.clone()), Json(payload))
            .await
            .unwrap_err()
            .0,
        StatusCode::BAD_REQUEST
    );
    assert!(state.nodes.read().unwrap().is_empty());
}
#[tokio::test]
async fn legacy_tool_execution_is_disabled_by_default() {
    let service = HubGrpcService { state: state() };
    let error = service
        .execute_tool(Request::new(ToolExecutionRequest {
            tool_name: "run_shell".into(),
            arguments_json: "{}".into(),
            context_id: String::new(),
        }))
        .await
        .unwrap_err();
    assert_eq!(error.code(), tonic::Code::PermissionDenied);
}
