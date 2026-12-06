//! Deprecated native-tool administration, available only with --enable-legacy-tools.
//! Inference endpoints never use this executor; client harnesses own tools and MCP.
use crate::tool_plugin::NativeToolRegistry;
use anyhow::{anyhow, Result};
use indigo_common::{McpConfig, ToolConfig, ToolDefinition};
use serde_json::Value;
use std::sync::Arc;

pub struct ToolExecutor {
    registry: Arc<NativeToolRegistry>,
}

impl ToolExecutor {
    pub fn new() -> Self {
        Self {
            registry: Arc::new(NativeToolRegistry::new()),
        }
    }

    pub async fn execute_tool(&self, tool: &ToolDefinition, args: &Value) -> Result<String> {
        let ToolConfig::Native(config) = &tool.config else {
            return Err(anyhow!("Legacy execution supports native tools only. Configure CLI, HTTP, WASM and MCP tools in the client harness."));
        };
        let name = config.name.clone();
        let registry = self.registry.clone();
        let args = args.clone();
        tokio::task::spawn_blocking(move || {
            registry
                .get(&name)
                .ok_or_else(|| anyhow!("Native tool '{}' is not registered", name))?
                .execute(&args)
        })
        .await
        .map_err(|e| anyhow!("Native tool worker failed: {e}"))?
    }

    pub async fn execute_mcp_tool_direct(
        &self,
        _server: &str,
        _tool: &str,
        _arguments: &str,
    ) -> Result<String> {
        Err(anyhow!(
            "Hub-side MCP execution is deprecated. Connect the MCP server to your client harness."
        ))
    }

    pub fn get_tool_definitions(&self) -> Vec<Value> {
        self.registry.list_names().into_iter().filter_map(|name| self.registry.get(name)).map(|plugin| {
            serde_json::json!({"type":"function", "function":{"name":plugin.name(),"description":plugin.description(),"parameters":plugin.parameters()}})
        }).collect()
    }

    pub fn list_mcp_servers(&self) -> Vec<String> {
        Vec::new()
    }

    pub async fn register_mcp_server(&mut self, config: &McpConfig) -> Result<()> {
        Err(anyhow!("Hub-side MCP transport is not implemented. Connect '{}' to the client harness instead.", config.server_name))
    }
}
