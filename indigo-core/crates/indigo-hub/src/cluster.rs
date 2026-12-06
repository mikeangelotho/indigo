//! Node ownership, discovery, and model inventory. No inference work runs on Tokio workers.
use crate::{prettify_model_name, AppState, NodeInfo};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path as FsPath, PathBuf},
    process::Stdio,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::process::Command;

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone)]
pub(crate) struct ClusterConfig {
    pub hub_url: String,
    pub model_dirs: Vec<PathBuf>,
    pub node_binary: Option<PathBuf>,
    pub log_dir: PathBuf,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SpawnNodePayload {
    pub port: u16,
    pub model_repo: Option<String>,
    pub model_file: Option<String>,
    pub model_name: Option<String>,
    pub gpu_layers: Option<u32>,
    pub mmproj_file: Option<String>,
    pub n_ctx: Option<u32>,
    pub backend_url: Option<String>,
    pub backend_model: Option<String>,
    pub llama_server: Option<String>,
    pub rpc_servers: Option<String>,
}

type ApiError = (StatusCode, String);
async fn log_tail(path: PathBuf) -> String {
    tokio::task::spawn_blocking(move || {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = std::fs::File::open(path).ok()?;
        let length = file.metadata().ok()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(3000)))
            .ok()?;
        let mut tail = Vec::with_capacity(3000);
        file.take(3000).read_to_end(&mut tail).ok()?;
        Some(String::from_utf8_lossy(&tail).into_owned())
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_default()
}
fn bad(message: impl Into<String>) -> ApiError {
    (StatusCode::BAD_REQUEST, message.into())
}
fn internal(error: impl std::fmt::Display) -> ApiError {
    (StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
}

fn resolve_binary(config: &ClusterConfig) -> Result<PathBuf, ApiError> {
    if let Some(path) = &config.node_binary {
        return std::fs::canonicalize(path)
            .map_err(|e| internal(format!("Node binary {}: {e}", path.display())));
    }
    let name = if cfg!(windows) {
        "indigo-node.exe"
    } else {
        "indigo-node"
    };
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join(name));
        }
    }
    for dir in [
        ".",
        "target/release",
        "target/debug",
        "indigo-core/target/release",
        "indigo-core/target/debug",
    ] {
        candidates.push(PathBuf::from(dir).join(name));
    }
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| internal("Build indigo-node first, or pass --node-binary with its path."))
}

fn rpc_endpoints(value: &str) -> bool {
    !value.is_empty()
        && value.split(',').all(|peer| {
            let Some((host, port)) = peer.trim().rsplit_once(':') else {
                return false;
            };
            !host.is_empty()
                && !host.contains(char::is_whitespace)
                && port.parse::<u16>().is_ok_and(|p| p > 0)
        })
}

pub(crate) async fn spawn_node(
    State(state): State<AppState>,
    Json(payload): Json<SpawnNodePayload>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // Both gRPC and the node's HTTP status listener need valid, distinct ports.
    if payload.port == 0 || payload.port > 65435 {
        return Err(bad("Port must be between 1 and 65435."));
    }
    if payload.llama_server.is_some() && payload.port > 65335 {
        return Err(bad("Managed llama-server requires a node port no higher than 65335 (backend uses node port + 200)."));
    }
    if payload.mmproj_file.is_some() && payload.llama_server.is_none() {
        return Err(bad(
            "A multimodal projector requires managed llama-server mode.",
        ));
    }
    let n_ctx = payload.n_ctx.unwrap_or(8192);
    if !(256..=1_048_576).contains(&n_ctx) {
        return Err(bad("Context size must be between 256 and 1048576 tokens."));
    }
    if payload.backend_url.is_some() && payload.llama_server.is_some() {
        return Err(bad(
            "Choose either an external backend URL or a managed llama-server.",
        ));
    }
    if let Some(url) = &payload.backend_url {
        let url = reqwest::Url::parse(url)
            .map_err(|_| bad("Backend URL must be an absolute HTTP or HTTPS URL."))?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(bad(
                "Backend URL must be HTTP or HTTPS without embedded credentials.",
            ));
        }
    }
    if let Some(peers) = &payload.rpc_servers {
        if payload.llama_server.is_none() || !rpc_endpoints(peers) {
            return Err(bad(
                "RPC peers require a managed llama-server and a comma-separated host:port list.",
            ));
        }
    }
    let model_file = payload
        .model_file
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    if model_file.is_none() && payload.backend_url.is_none() {
        return Err(bad(
            "Select a GGUF model file, or provide an external backend URL.",
        ));
    }
    let local_file = if payload.backend_url.is_none()
        && payload.model_repo.as_deref().is_none_or(str::is_empty)
    {
        Some(
            std::fs::canonicalize(model_file.unwrap())
                .map_err(|e| bad(format!("Model file could not be opened: {e}")))?,
        )
    } else {
        None
    };
    if let Some(path) = &local_file {
        let requested = FsPath::new(model_file.unwrap());
        if !path.is_file()
            || requested
                .extension()
                .is_none_or(|e| !e.eq_ignore_ascii_case("gguf"))
        {
            return Err(bad("Model must be a GGUF file."));
        }
        if requested
            .file_name()
            .is_some_and(|n| n.to_string_lossy().to_lowercase().contains("mmproj"))
        {
            return Err(bad(
                "A projector is not a language model. Select the model GGUF instead.",
            ));
        }
    }
    let binary = resolve_binary(&state.cluster)?;
    let id = format!("local-node-{}", payload.port);
    let mut children = state.spawned_processes.lock().await;
    if state.nodes.read().map_err(internal)?.contains_key(&id) {
        return Err((
            StatusCode::CONFLICT,
            "This node ID already exists. Stop or remove it first.".into(),
        ));
    }
    // Detect occupied ports before claiming a successful launch.
    let grpc_probe = tokio::net::TcpListener::bind(("127.0.0.1", payload.port))
        .await
        .map_err(|e| (StatusCode::CONFLICT, format!("gRPC port is occupied: {e}")))?;
    let http_probe = tokio::net::TcpListener::bind(("127.0.0.1", payload.port + 100))
        .await
        .map_err(|e| {
            (
                StatusCode::CONFLICT,
                format!("Node HTTP port is occupied: {e}"),
            )
        })?;
    std::fs::create_dir_all(&state.cluster.log_dir).map_err(internal)?;
    let log_path = state.cluster.log_dir.join(format!("{id}.log"));
    let log = std::fs::File::create(&log_path).map_err(internal)?;
    let mut command = Command::new(binary);
    command.args([
        "--port",
        &payload.port.to_string(),
        "--node-id",
        &id,
        "--hub-url",
        &state.cluster.hub_url,
        "--set-node-ip",
        "127.0.0.1",
        "--gpu-layers",
        &payload.gpu_layers.unwrap_or(0).to_string(),
        "--n-ctx",
        &n_ctx.to_string(),
        "--n-batch",
        &n_ctx.min(512).to_string(),
    ]);
    if local_file.is_some() {
        command
            .arg("--model-file")
            .arg(std::path::absolute(model_file.unwrap()).map_err(internal)?);
    } else if let Some(file) = model_file {
        command.arg("--model-file").arg(file);
    }
    for (flag, value) in [
        ("--model-repo", &payload.model_repo),
        ("--model-name", &payload.model_name),
        ("--mmproj", &payload.mmproj_file),
        ("--backend-url", &payload.backend_url),
        ("--backend-model", &payload.backend_model),
        ("--llama-server", &payload.llama_server),
        ("--rpc-servers", &payload.rpc_servers),
    ] {
        if let Some(value) = value.as_deref().filter(|v| !v.trim().is_empty()) {
            command.arg(flag).arg(value);
        }
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone().map_err(internal)?))
        .stderr(Stdio::from(log))
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW; launch the owned process directly.
    let model_name = payload
        .model_name
        .clone()
        .or_else(|| payload.backend_model.clone())
        .or_else(|| payload.model_file.clone())
        .unwrap_or_else(|| "external-backend".into());
    state.nodes.write().map_err(internal)?.insert(
        id.clone(),
        NodeInfo {
            id: id.clone(),
            address: format!("http://127.0.0.1:{}", payload.port),
            port: payload.port as u32,
            mcp_port: None,
            http_port: Some(payload.port as u32 + 100),
            model_name,
            is_local: true,
            status: "Starting".into(),
            tool_capabilities: None,
            managed: true,
            last_seen: None,
            error: None,
            protocol_version: 2,
            backend: None,
            runtime_version: None,
        },
    );
    drop(grpc_probe);
    drop(http_probe);
    let child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            state.nodes.write().map_err(internal)?.remove(&id);
            return Err(internal(format!("Could not launch node: {e}")));
        }
    };
    let pid = child.id();
    children.insert(id.clone(), child);
    Ok(Json(
        serde_json::json!({"success":true,"pid":pid,"node_id":id,"log_path":log_path}),
    ))
}

pub(crate) async fn delete_node(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut children = state.spawned_processes.lock().await;
    if !state.nodes.read().map_err(internal)?.contains_key(&id) {
        return Err((StatusCode::NOT_FOUND, "Node not found.".into()));
    }
    let is_managed = children.contains_key(&id);
    if let Some(child) = children.get_mut(&id) {
        #[cfg(windows)]
        if let Some(pid) = child.id() {
            let output = Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .creation_flags(0x08000000)
                .output()
                .await
                .map_err(internal)?;
            if !output.status.success() && child.try_wait().map_err(internal)?.is_none() {
                return Err(internal(String::from_utf8_lossy(&output.stderr)));
            }
        }
        #[cfg(unix)]
        if let Some(pid) = child.id() {
            let _ = Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .output()
                .await;
        }
        match tokio::time::timeout(std::time::Duration::from_secs(10), child.wait()).await {
            Ok(result) => {
                result.map_err(internal)?;
            }
            Err(_) => {
                child.kill().await.map_err(internal)?;
            }
        }
        children.remove(&id);
    }
    state.nodes.write().map_err(internal)?.remove(&id);
    Ok(Json(
        serde_json::json!({"success":true,"message":if is_managed {"Node stopped and removed from this hub."} else {"Remote registration removed. Stop the worker on its host to prevent its next heartbeat from registering again."}}),
    ))
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ModelInfo {
    name: String,
    pub(crate) file: String,
    size_bytes: Option<u64>,
    pub(crate) is_projector: bool,
    source: &'static str,
    node_id: Option<String>,
}

pub(crate) fn scan_models(dirs: &[PathBuf]) -> Vec<ModelInfo> {
    fn visit(dir: &FsPath, depth: usize, seen: &mut HashSet<PathBuf>, models: &mut Vec<ModelInfo>) {
        if depth > 8 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                visit(&path, depth + 1, seen, models);
                continue;
            }
            if path
                .extension()
                .is_none_or(|e| !e.eq_ignore_ascii_case("gguf"))
            {
                continue;
            }
            let Ok(canonical) = path.canonicalize() else {
                continue;
            };
            if !seen.insert(canonical.clone()) {
                continue;
            }
            let filename = path.file_name().unwrap_or_default().to_string_lossy();
            let Ok(absolute) = std::path::absolute(&path) else {
                continue;
            };
            models.push(ModelInfo {
                name: prettify_model_name(&filename),
                file: absolute.to_string_lossy().into(),
                size_bytes: canonical.metadata().ok().map(|m| m.len()),
                is_projector: filename.to_lowercase().contains("mmproj"),
                source: "local",
                node_id: None,
            });
        }
    }
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    for dir in dirs {
        visit(dir, 0, &mut seen, &mut models);
    }
    models.sort_by(|a, b| a.file.cmp(&b.file));
    models
}

pub(crate) async fn list_models(State(state): State<AppState>) -> Json<Vec<ModelInfo>> {
    let dirs = state.cluster.model_dirs.clone();
    let mut models = tokio::task::spawn_blocking(move || scan_models(&dirs))
        .await
        .unwrap_or_default();
    if let Ok(nodes) = state.nodes.read() {
        for node in nodes.values().filter(|n| n.status == "Online") {
            models.push(ModelInfo {
                name: prettify_model_name(&node.model_name),
                file: node.model_name.clone(),
                size_bytes: None,
                is_projector: false,
                source: "node",
                node_id: Some(node.id.clone()),
            });
        }
    }
    models.sort_by(|a, b| a.name.cmp(&b.name).then(a.file.cmp(&b.file)));
    Json(models)
}

pub(crate) async fn monitor(state: AppState) {
    use futures::{stream, StreamExt};
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        {
            let mut children = state.spawned_processes.lock().await;
            let finished: Vec<_> = children
                .iter_mut()
                .filter_map(|(id, child)| match child.try_wait() {
                    Ok(Some(status)) => Some((id.clone(), format!("Node exited with {status}"))),
                    Err(error) => Some((id.clone(), format!("Process monitoring failed: {error}"))),
                    _ => None,
                })
                .collect();
            for (id, error) in finished {
                children.remove(&id);
                let path = state.cluster.log_dir.join(format!("{id}.log"));
                let tail = log_tail(path).await;
                if let Ok(mut nodes) = state.nodes.write() {
                    if let Some(node) = nodes.get_mut(&id) {
                        node.status = "Failed".into();
                        node.error = Some(format!("{error}\n{tail}"));
                    }
                }
            }
        }
        let probes: Vec<_> = state
            .nodes
            .read()
            .map(|nodes| {
                nodes
                    .values()
                    .filter(|n| n.status != "Starting" && n.status != "Failed")
                    .map(|n| (n.id.clone(), n.address.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let mut results = stream::iter(probes)
            .map(|(id, address)| async move {
                let result = tokio::time::timeout(std::time::Duration::from_secs(3), async {
                    let mut client = crate::InferenceServiceClient::connect(address.clone())
                        .await
                        .ok()?;
                    client
                        .ping(tonic::Request::new(crate::PingRequest {}))
                        .await
                        .ok()
                        .map(|r| r.into_inner().active)
                })
                .await
                .ok()
                .flatten()
                .unwrap_or(false);
                (id, address, result)
            })
            .buffer_unordered(16);
        while let Some((id, address, active)) = results.next().await {
            if let Ok(mut nodes) = state.nodes.write() {
                if let Some(node) = nodes.get_mut(&id).filter(|n| {
                    n.address == address && n.status != "Failed" && n.status != "Starting"
                }) {
                    node.status = if active { "Online" } else { "Offline" }.into();
                    if active {
                        node.last_seen = Some(now());
                        node.error = None;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rpc_requires_valid_ports() {
        assert!(rpc_endpoints("192.168.1.2:50052,[::1]:50053"));
        for bad in [
            "",
            "server",
            "server:0",
            "server:70000",
            "server:1,",
            "server name:50052",
        ] {
            assert!(!rpc_endpoints(bad));
        }
    }
    #[test]
    fn model_scan_deduplicates_and_marks_projectors() {
        let dir = std::env::temp_dir().join(format!("indigo-model-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Qwen3.5-Q4.gguf"), b"test").unwrap();
        std::fs::write(dir.join("mmproj.gguf"), b"projector").unwrap();
        std::fs::write(dir.join("ignored.txt"), b"text").unwrap();
        let models = scan_models(&[dir.clone(), dir.clone()]);
        assert_eq!(models.len(), 2);
        assert_eq!(models.iter().filter(|m| m.is_projector).count(), 1);
        assert!(models.iter().all(|m| FsPath::new(&m.file).is_absolute()));
        for file in ["Qwen3.5-Q4.gguf", "mmproj.gguf", "ignored.txt"] {
            std::fs::remove_file(dir.join(file)).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }
}
