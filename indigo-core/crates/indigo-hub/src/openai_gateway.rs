//! A thin protocol gateway: requests contain only the caller's tools, and tool
//! calls are returned to that caller. No inference route executes host tools.
use axum::{
    extract::{rejection::JsonRejection, State},
    http::StatusCode,
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    Json,
};
use base64::prelude::*;
use futures::{Stream, StreamExt};
use indigo_common::inference::{
    inference_service_client::InferenceServiceClient, InferenceRequest, InferenceResponse,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    convert::Infallible,
    pin::Pin,
    time::{Duration, SystemTime},
};
use tonic::{transport::Endpoint, Code, Request};

use crate::AppState;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
// Long prompts and CPU models may have substantial prefill time. This bounds
// stalled backends without imposing a total generation deadline.
const INFERENCE_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_COMPLETION_BYTES: usize = 64 * 1024 * 1024;
const MAX_NODE_ATTEMPTS: usize = 8;
type BackendStream = Pin<Box<dyn Stream<Item = Result<InferenceResponse, tonic::Status>> + Send>>;

#[derive(Serialize)]
pub struct OpenAIModel {
    id: String,
    object: &'static str,
    created: u64,
    owned_by: &'static str,
}

#[derive(Serialize)]
pub struct OpenAIModelList {
    object: &'static str,
    data: Vec<OpenAIModel>,
}

fn model_list(ids: impl IntoIterator<Item = String>) -> OpenAIModelList {
    OpenAIModelList {
        object: "list",
        data: ids
            .into_iter()
            .filter(|id| !id.is_empty())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|id| OpenAIModel {
                id,
                object: "model",
                created: 0,
                owned_by: "indigo",
            })
            .collect(),
    }
}

pub async fn list_openai_models(State(state): State<AppState>) -> Response {
    let models = match state.nodes.read() {
        Ok(nodes) => model_list(
            nodes
                .values()
                .filter(|node| node.status == "Online")
                .map(|node| node.model_name.clone()),
        ),
        Err(_) => {
            return ApiError::server("The node registry is unavailable", "registry_error")
                .into_response()
        }
    };
    Json(models).into_response()
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
    kind: &'static str,
    param: Option<String>,
    code: &'static str,
}

impl ApiError {
    fn invalid(message: impl Into<String>, param: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
            kind: "invalid_request_error",
            param: Some(param.into()),
            code: "invalid_parameter",
        }
    }

    fn server(message: impl Into<String>, code: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            message: message.into(),
            kind: "server_error",
            param: None,
            code,
        }
    }

    fn not_found(model: &str) -> Self {
        Self { status: StatusCode::NOT_FOUND,
            message: format!("Model '{model}' is not served by an online node. Use GET /v1/models to select a running model."),
            kind: "invalid_request_error", param: Some("model".into()), code: "model_not_found" }
    }

    fn payload(&self) -> Value {
        json!({"error": {"message": self.message, "type": self.kind,
            "param": self.param, "code": self.code}})
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.payload())).into_response()
    }
}

fn grpc_error(error: tonic::Status) -> ApiError {
    let (status, kind, code) = match error.code() {
        Code::InvalidArgument | Code::FailedPrecondition => (
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid_request",
        ),
        Code::NotFound => (
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "model_not_found",
        ),
        Code::ResourceExhausted => (
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            "node_busy",
        ),
        Code::DeadlineExceeded => (
            StatusCode::GATEWAY_TIMEOUT,
            "server_error",
            "inference_timeout",
        ),
        Code::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "server_error",
            "node_unavailable",
        ),
        Code::Unimplemented => (
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "unsupported_feature",
        ),
        Code::Unauthenticated => (
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "backend_authentication_failed",
        ),
        Code::PermissionDenied => (
            StatusCode::FORBIDDEN,
            "permission_error",
            "backend_permission_denied",
        ),
        Code::Aborted => (
            StatusCode::CONFLICT,
            "invalid_request_error",
            "backend_conflict",
        ),
        _ => (StatusCode::BAD_GATEWAY, "server_error", "inference_error"),
    };
    ApiError {
        status,
        kind,
        code,
        param: None,
        message: error.message().to_owned(),
    }
}

struct ValidatedRequest {
    model: String,
    stream: bool,
    include_usage: bool,
    grpc: InferenceRequest,
}

fn validate_request(payload: Value) -> Result<ValidatedRequest, ApiError> {
    let object = payload
        .as_object()
        .ok_or_else(|| ApiError::invalid("Request must be a JSON object", "body"))?;
    let model = object
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.trim().is_empty())
        .ok_or_else(|| ApiError::invalid("model must be a nonempty string", "model"))?
        .to_owned();
    let messages = object
        .get("messages")
        .and_then(Value::as_array)
        .filter(|messages| !messages.is_empty())
        .ok_or_else(|| ApiError::invalid("messages must be a nonempty array", "messages"))?;

    for (index, message) in messages.iter().enumerate() {
        let param = format!("messages[{index}]");
        let message = message
            .as_object()
            .ok_or_else(|| ApiError::invalid("Every message must be an object", &param))?;
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !matches!(
            role,
            "system" | "developer" | "user" | "assistant" | "tool" | "function"
        ) {
            return Err(ApiError::invalid(
                "Unsupported message role",
                format!("{param}.role"),
            ));
        }
        let content = message.get("content").unwrap_or(&Value::Null);
        if !(content.is_string()
            || content.is_array()
            || (content.is_null() && role == "assistant"))
        {
            return Err(ApiError::invalid(
                "content must be a string or content-part array; assistant content may be null",
                format!("{param}.content"),
            ));
        }
        if role == "tool"
            && message
                .get("tool_call_id")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
        {
            return Err(ApiError::invalid(
                "Tool messages require tool_call_id",
                format!("{param}.tool_call_id"),
            ));
        }
        if let Some(parts) = content.as_array() {
            for (part_index, part) in parts.iter().enumerate() {
                let part_param = format!("{param}.content[{part_index}]");
                let part_type = part.get("type").and_then(Value::as_str).ok_or_else(|| {
                    ApiError::invalid("Content parts require a type", &part_param)
                })?;
                if part_type == "text" && !part.get("text").is_some_and(Value::is_string) {
                    return Err(ApiError::invalid("Text parts require text", &part_param));
                }
                if part_type == "image_url" {
                    let url = part
                        .pointer("/image_url/url")
                        .and_then(Value::as_str)
                        .filter(|url| !url.is_empty())
                        .ok_or_else(|| {
                            ApiError::invalid("Image parts require image_url.url", &part_param)
                        })?;
                    // Validate data images without duplicating them in legacy
                    // protobuf fields. Nodes read native message content.
                    if url.starts_with("data:image/") {
                        let (header, data) = url.split_once(',').ok_or_else(|| {
                            ApiError::invalid("Malformed image data URL", &part_param)
                        })?;
                        if !header.ends_with(";base64") {
                            return Err(ApiError::invalid(
                                "Image data URLs must use base64",
                                &part_param,
                            ));
                        }
                        BASE64_STANDARD
                            .decode(data)
                            .map_err(|_| ApiError::invalid("Invalid image base64", &part_param))?;
                    }
                }
            }
        }
        if let Some(calls) = message.get("tool_calls").filter(|calls| !calls.is_null()) {
            let calls = calls.as_array().ok_or_else(|| {
                ApiError::invalid("tool_calls must be an array", format!("{param}.tool_calls"))
            })?;
            if role != "assistant" {
                return Err(ApiError::invalid(
                    "Only assistant messages may contain tool_calls",
                    format!("{param}.tool_calls"),
                ));
            }
            for call in calls {
                if call
                    .get("id")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
                {
                    return Err(ApiError::invalid(
                        "Tool calls require an id",
                        format!("{param}.tool_calls"),
                    ));
                }
                if call.get("type").and_then(Value::as_str) == Some("function")
                    && (!call.pointer("/function/name").is_some_and(Value::is_string)
                        || !call
                            .pointer("/function/arguments")
                            .is_some_and(Value::is_string))
                {
                    return Err(ApiError::invalid(
                        "Function tool calls require a name and string arguments",
                        format!("{param}.tool_calls"),
                    ));
                }
            }
        }
    }

    let stream = match object.get("stream").filter(|value| !value.is_null()) {
        Some(value) => value
            .as_bool()
            .ok_or_else(|| ApiError::invalid("stream must be a boolean", "stream"))?,
        None => false,
    };
    let include_usage = match object
        .get("stream_options")
        .filter(|value| !value.is_null())
    {
        Some(options) => {
            if !stream {
                return Err(ApiError::invalid(
                    "stream_options requires stream=true",
                    "stream_options",
                ));
            }
            let options = options.as_object().ok_or_else(|| {
                ApiError::invalid("stream_options must be an object", "stream_options")
            })?;
            match options.get("include_usage") {
                Some(value) => value.as_bool().ok_or_else(|| {
                    ApiError::invalid(
                        "include_usage must be a boolean",
                        "stream_options.include_usage",
                    )
                })?,
                None => false,
            }
        }
        None => false,
    };
    let max_tokens = object
        .get("max_completion_tokens")
        .filter(|value| !value.is_null())
        .or_else(|| object.get("max_tokens").filter(|value| !value.is_null()))
        .map(|value| {
            value
                .as_u64()
                .filter(|value| *value > 0 && *value <= u32::MAX as u64)
                .ok_or_else(|| {
                    ApiError::invalid(
                        "Token limit must be a positive 32-bit integer",
                        "max_completion_tokens",
                    )
                })
        })
        .transpose()?
        .unwrap_or(4096) as u32;
    let temperature = object
        .get("temperature")
        .filter(|value| !value.is_null())
        .map(|value| {
            value
                .as_f64()
                .filter(|value| (0.0..=2.0).contains(value))
                .ok_or_else(|| {
                    ApiError::invalid("temperature must be between 0 and 2", "temperature")
                })
        })
        .transpose()?
        .unwrap_or(0.7) as f32;
    if let Some(top_p) = object.get("top_p").filter(|value| !value.is_null()) {
        if !top_p
            .as_f64()
            .is_some_and(|value| (0.0..=1.0).contains(&value))
        {
            return Err(ApiError::invalid("top_p must be between 0 and 1", "top_p"));
        }
    }
    if let Some(n) = object.get("n").filter(|value| !value.is_null()) {
        if n.as_u64().is_none_or(|value| value == 0) {
            return Err(ApiError::invalid("n must be a positive integer", "n"));
        }
    }
    let stop = match object.get("stop").filter(|value| !value.is_null()) {
        Some(Value::String(stop)) if !stop.is_empty() => vec![stop.clone()],
        Some(Value::Array(values)) if values.len() <= 4 => values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        ApiError::invalid("stop sequences must be nonempty strings", "stop")
                    })
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => {
            return Err(ApiError::invalid(
                "stop must be a string or an array of up to four strings",
                "stop",
            ))
        }
        None => Vec::new(),
    };
    let mut tool_names = BTreeSet::new();
    if let Some(request_tools) = object.get("tools").filter(|value| !value.is_null()) {
        let request_tools = request_tools
            .as_array()
            .filter(|tools| tools.len() <= 128)
            .ok_or_else(|| {
                ApiError::invalid("tools must be an array with at most 128 entries", "tools")
            })?;
        for (index, tool) in request_tools.iter().enumerate() {
            let param = format!("tools[{index}]");
            match tool.get("type").and_then(Value::as_str) {
                Some("function") => {
                    let function =
                        tool.get("function")
                            .and_then(Value::as_object)
                            .ok_or_else(|| {
                                ApiError::invalid("Function tools require function", &param)
                            })?;
                    let name = function.get("name").and_then(Value::as_str)
                        .filter(|name| !name.is_empty() && name.len() <= 64 && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'))
                        .ok_or_else(|| ApiError::invalid("Function name must contain 1-64 letters, digits, underscores or hyphens", &param))?;
                    if !tool_names.insert(name.to_owned()) {
                        return Err(ApiError::invalid("Tool names must be unique", &param));
                    }
                    let parameters = function
                        .get("parameters")
                        .cloned()
                        .unwrap_or_else(|| json!({"type":"object","properties":{}}));
                    if !parameters.is_object() {
                        return Err(ApiError::invalid(
                            "Function parameters must be a JSON Schema object",
                            &param,
                        ));
                    }
                }
                // Native backends may support custom tools. Their exact
                // schema remains in chat_request_json, without approximation.
                Some("custom") if tool.get("custom").is_some_and(Value::is_object) => {}
                _ => {
                    return Err(ApiError::invalid(
                        "Tool type must be function or custom",
                        &param,
                    ))
                }
            }
        }
    }
    if let Some(choice) = object.get("tool_choice").filter(|value| !value.is_null()) {
        match choice {
            Value::String(choice) if matches!(choice.as_str(), "auto" | "none" | "required") => {
                if choice == "required"
                    && object
                        .get("tools")
                        .and_then(Value::as_array)
                        .is_none_or(Vec::is_empty)
                {
                    return Err(ApiError::invalid(
                        "tool_choice=required needs tools",
                        "tool_choice",
                    ));
                }
            }
            Value::Object(choice)
                if choice.get("type").and_then(Value::as_str) == Some("function") =>
            {
                let name = choice
                    .get("function")
                    .and_then(|function| function.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !tool_names.contains(name) {
                    return Err(ApiError::invalid(
                        "Selected function must be present in tools",
                        "tool_choice",
                    ));
                }
            }
            Value::Object(choice)
                if matches!(
                    choice.get("type").and_then(Value::as_str),
                    Some("custom" | "allowed_tools")
                ) => {}
            _ => return Err(ApiError::invalid("Invalid tool_choice", "tool_choice")),
        }
    }

    Ok(ValidatedRequest {
        model: model.clone(),
        stream,
        include_usage,
        grpc: InferenceRequest {
            max_tokens,
            temperature,
            stop,
            model_name: model,
            chat_request_json: payload.to_string(),
            ..Default::default()
        },
    })
}

fn parse_request(body: Result<Json<Value>, JsonRejection>) -> Result<ValidatedRequest, ApiError> {
    let Json(payload) = body.map_err(|error| {
        let mut response = ApiError::invalid(error.body_text(), "body");
        if matches!(
            error.status(),
            StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNSUPPORTED_MEDIA_TYPE
        ) {
            response.status = error.status();
        }
        response
    })?;
    validate_request(payload)
}

pub async fn chat_completions(
    State(state): State<AppState>,
    body: Result<Json<Value>, JsonRejection>,
) -> Response {
    let mut request = match parse_request(body) {
        Ok(request) => request,
        Err(error) => return error.into_response(),
    };
    let addresses = state.get_nodes_for_model(&request.model);
    if addresses.is_empty() {
        return ApiError::not_found(&request.model).into_response();
    }
    let Some(serving_id) = state.resolve_model_name(&request.model) else {
        return ApiError::not_found(&request.model).into_response();
    };
    request.grpc.model_name = serving_id;
    serve_completion(addresses, request).await
}

async fn next_item(stream: &mut BackendStream) -> Result<Option<InferenceResponse>, ApiError> {
    tokio::time::timeout(INFERENCE_IDLE_TIMEOUT, stream.next())
        .await
        .map_err(|_| ApiError {
            status: StatusCode::GATEWAY_TIMEOUT,
            message: "The inference node stopped responding".into(),
            kind: "server_error",
            param: None,
            code: "inference_timeout",
        })?
        .transpose()
        .map_err(grpc_error)
}

async fn connect_completion(
    address: String,
    request: &InferenceRequest,
) -> Result<BackendStream, ApiError> {
    let endpoint = match Endpoint::from_shared(address) {
        Ok(endpoint) => endpoint.connect_timeout(CONNECT_TIMEOUT),
        Err(_) => {
            return Err(ApiError::server(
                "The inference node has an invalid address",
                "node_address_error",
            ))
        }
    };
    let channel = match endpoint.connect().await {
        Ok(channel) => channel,
        Err(_) => {
            return Err(ApiError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: "Could not connect to the selected inference node".into(),
                kind: "server_error",
                param: None,
                code: "node_unavailable",
            })
        }
    };
    let mut client = InferenceServiceClient::new(channel)
        .max_decoding_message_size(MAX_COMPLETION_BYTES)
        .max_encoding_message_size(MAX_COMPLETION_BYTES);
    let response = match tokio::time::timeout(
        INFERENCE_IDLE_TIMEOUT,
        client.run_inference(Request::new(request.clone())),
    )
    .await
    {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => return Err(grpc_error(error)),
        Err(_) => {
            return Err(grpc_error(tonic::Status::deadline_exceeded(
                "Inference request timed out",
            )))
        }
    };
    Ok(Box::pin(response.into_inner()))
}

fn retryable_before_output(error: &ApiError) -> bool {
    matches!(error.code, "node_unavailable" | "node_busy")
}

async fn serve_completion(addresses: Vec<String>, request: ValidatedRequest) -> Response {
    // Check the first frame before committing SSE's 200 status, so validation
    // and backend initialization failures retain meaningful HTTP statuses.
    let mut last_error = None;
    let mut selected = None;
    for address in addresses.into_iter().take(MAX_NODE_ATTEMPTS) {
        let attempt = async {
            let mut stream = connect_completion(address, &request.grpc).await?;
            let first = next_item(&mut stream).await?.ok_or_else(|| {
                ApiError::server(
                    "The inference node returned an empty response",
                    "incomplete_response",
                )
            })?;
            Ok::<_, ApiError>((stream, first))
        }
        .await;
        match attempt {
            Ok(response) => {
                selected = Some(response);
                break;
            }
            Err(error) if retryable_before_output(&error) => {
                last_error = Some(error);
            }
            Err(error) => return error.into_response(),
        }
    }
    let Some((stream, first)) = selected else {
        return last_error
            .unwrap_or_else(|| ApiError::not_found(&request.model))
            .into_response();
    };
    if first.status == 2 {
        return ApiError::server(first.error_message, "inference_error").into_response();
    }
    match native_response(&first, &request.model) {
        Ok(Some(response)) => {
            let expected = if request.stream {
                "chat.completion.chunk"
            } else {
                "chat.completion"
            };
            if response.get("object").and_then(Value::as_str) != Some(expected) {
                return ApiError::server(
                    "The backend returned an incompatible completion response",
                    "invalid_backend_response",
                )
                .into_response();
            }
        }
        Err(error) => return error.into_response(),
        Ok(None) => {}
    }
    let context = CompletionContext::new(request.model);
    if request.stream {
        stream_completion(stream, first, context, request.include_usage)
    } else {
        match collect_completion(stream, first, context).await {
            Ok(completion) => Json(completion).into_response(),
            Err(error) => error.into_response(),
        }
    }
}

struct CompletionContext {
    id: String,
    created: u64,
    model: String,
}

impl CompletionContext {
    fn new(model: String) -> Self {
        Self {
            id: format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()),
            created: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            model,
        }
    }

    fn chunk(&self, delta: Value, finish_reason: Option<&str>) -> Value {
        json!({"id":self.id,"object":"chat.completion.chunk","created":self.created,
            "model":self.model,"choices":[{"index":0,"delta":delta,"finish_reason":finish_reason}]})
    }
}

fn native_response(item: &InferenceResponse, model: &str) -> Result<Option<Value>, ApiError> {
    if item.chat_response_json.is_empty() {
        return Ok(None);
    }
    let mut response: Value = serde_json::from_str(&item.chat_response_json).map_err(|_| {
        ApiError::server(
            "The inference backend returned invalid JSON",
            "invalid_backend_response",
        )
    })?;
    let object = response.as_object_mut().ok_or_else(|| {
        ApiError::server(
            "The inference backend returned an invalid response",
            "invalid_backend_response",
        )
    })?;
    if object.contains_key("error") {
        return Err(ApiError::server(
            object
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("The inference backend reported an error"),
            "inference_error",
        ));
    }
    if !object.get("choices").is_some_and(Value::is_array) {
        return Err(ApiError::server(
            "The inference backend response is missing choices",
            "invalid_backend_response",
        ));
    }
    object.insert("model".into(), Value::String(model.to_owned()));
    Ok(Some(response))
}

fn legacy_tool_call(item: &InferenceResponse, index: u32) -> Result<Value, ApiError> {
    let call = item.tool_call.as_ref().ok_or_else(|| {
        ApiError::server(
            "The node returned an empty tool call",
            "invalid_backend_response",
        )
    })?;
    Ok(
        json!({"index":index,"id":format!("call_{}",uuid::Uuid::new_v4().simple()),
        "type":"function","function":{"name":call.function_name,"arguments":call.arguments_json}}),
    )
}

fn legacy_finish_reason(reason: &str) -> Result<Option<String>, ApiError> {
    if reason.is_empty() {
        return Ok(None);
    }
    if !matches!(
        reason,
        "stop" | "length" | "tool_calls" | "content_filter" | "function_call"
    ) {
        return Err(ApiError::server(
            "The node returned an invalid finish reason",
            "invalid_backend_response",
        ));
    }
    Ok(Some(reason.to_owned()))
}

fn stream_completion(
    mut backend: BackendStream,
    first: InferenceResponse,
    context: CompletionContext,
    include_usage: bool,
) -> Response {
    // Owning the tonic stream in the response body makes client disconnects
    // cancel the upstream HTTP/2 stream. No detached generation task is created.
    let output = async_stream::stream! {
        let mut pending = Some(first);
        let mut native = false;
        let mut finish_seen = false;
        let mut role_sent = false;
        let mut tool_count = 0;
        let mut legacy_finish = None;
        loop {
            let item = if let Some(item) = pending.take() { item } else {
                match next_item(&mut backend).await {
                    Ok(Some(item)) => item,
                    Ok(None) => {
                        // Native providers can close after a finish chunk;
                        // legacy nodes must send a terminal status frame.
                        if !finish_seen {
                            yield Ok::<Event, Infallible>(Event::default().data(ApiError::server("The inference stream ended before completion", "incomplete_response").payload().to_string()));
                        }
                        break;
                    }
                    Err(error) => {
                        yield Ok(Event::default().data(error.payload().to_string()));
                        break;
                    }
                }
            };
            if item.status == 2 {
                yield Ok(Event::default().data(ApiError::server(item.error_message, "inference_error").payload().to_string()));
                break;
            }
            match legacy_finish_reason(&item.finish_reason) {
                Ok(Some(reason)) => legacy_finish = Some(reason),
                Ok(None) => {},
                Err(error) => { yield Ok(Event::default().data(error.payload().to_string())); break; },
            }
            match native_response(&item, &context.model) {
                Ok(Some(response)) => {
                    native = true;
                    if response.get("object").and_then(Value::as_str) != Some("chat.completion.chunk") {
                        yield Ok(Event::default().data(ApiError::server("The backend returned a non-streaming response to a streaming request", "invalid_backend_response").payload().to_string()));
                        break;
                    }
                    if response.get("choices").and_then(Value::as_array).is_some_and(|choices|
                        choices.iter().any(|choice| choice.get("finish_reason").is_some_and(|reason| !reason.is_null()))) {
                        finish_seen = true;
                    }
                    yield Ok(Event::default().data(response.to_string()));
                }
                Ok(None) => {
                    if !native && !role_sent {
                        role_sent = true;
                        yield Ok(Event::default().data(context.chunk(json!({"role":"assistant","content":""}),None).to_string()));
                    }
                    if !native && !item.token.is_empty() {
                        yield Ok(Event::default().data(context.chunk(json!({"content":item.token}),None).to_string()));
                    }
                    if !native && item.status == 3 {
                        match legacy_tool_call(&item, tool_count) {
                            Ok(call) => {
                                tool_count += 1;
                                yield Ok(Event::default().data(context.chunk(json!({"tool_calls":[call]}),None).to_string()));
                            }
                            Err(error) => {
                                yield Ok(Event::default().data(error.payload().to_string()));
                                break;
                            }
                        }
                    }
                }
                Err(error) => {
                    yield Ok(Event::default().data(error.payload().to_string()));
                    break;
                }
            }
            if item.status == 1 {
                if native && !finish_seen {
                    yield Ok(Event::default().data(ApiError::server("The backend omitted its completion finish reason", "incomplete_response").payload().to_string()));
                } else if !native {
                    let reason = legacy_finish.as_deref().unwrap_or(if tool_count > 0 {"tool_calls"} else {"stop"});
                    yield Ok(Event::default().data(context.chunk(json!({}),Some(reason)).to_string()));
                    if include_usage {
                        // Legacy embedded engines expose no tokenizer usage.
                        // Null avoids inventing zero token counts.
                        yield Ok(Event::default().data(json!({"id":context.id,"object":"chat.completion.chunk",
                            "created":context.created,"model":context.model,"choices":[],"usage":null}).to_string()));
                    }
                }
                break;
            }
        }
        yield Ok(Event::default().data("[DONE]"));
    };
    let mut response = Sse::new(output)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", "no".parse().unwrap());
    response
}

async fn collect_completion(
    mut backend: BackendStream,
    first: InferenceResponse,
    context: CompletionContext,
) -> Result<Value, ApiError> {
    let mut pending = Some(first);
    let mut content = String::new();
    let mut tool_calls = Vec::new();
    let mut native = None;
    let mut finish_reason = None;
    loop {
        let item = if let Some(item) = pending.take() {
            item
        } else {
            next_item(&mut backend).await?.ok_or_else(|| {
                ApiError::server(
                    "The inference stream ended before completion",
                    "incomplete_response",
                )
            })?
        };
        if item.status == 2 {
            return Err(ApiError::server(item.error_message, "inference_error"));
        }
        if let Some(reason) = legacy_finish_reason(&item.finish_reason)? {
            finish_reason = Some(reason);
        }
        if let Some(response) = native_response(&item, &context.model)? {
            if response.get("object").and_then(Value::as_str) != Some("chat.completion") {
                return Err(ApiError::server(
                    "The backend returned a streaming chunk to a non-streaming request",
                    "invalid_backend_response",
                ));
            }
            native = Some(response);
        } else {
            if content.len().saturating_add(item.token.len()) > MAX_COMPLETION_BYTES {
                return Err(ApiError::server(
                    "The completion exceeded the gateway's response size limit",
                    "response_too_large",
                ));
            }
            content.push_str(&item.token);
            if item.status == 3 {
                let mut call = legacy_tool_call(&item, tool_calls.len() as u32)?;
                call.as_object_mut().unwrap().remove("index");
                tool_calls.push(call);
            }
        }
        if item.status == 1 {
            break;
        }
    }
    if let Some(response) = native {
        return Ok(response);
    }
    let has_tools = !tool_calls.is_empty();
    let mut message = json!({"role":"assistant","content":if content.is_empty() && has_tools {Value::Null} else {Value::String(content)}});
    if has_tools {
        message["tool_calls"] = Value::Array(tool_calls);
    }
    Ok(
        json!({"id":context.id,"object":"chat.completion","created":context.created,
        "model":context.model,"choices":[{"index":0,"message":message,"finish_reason":finish_reason.as_deref().unwrap_or(if has_tools {"tool_calls"} else {"stop"})}]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use indigo_common::inference::ToolCall;

    #[tokio::test]
    async fn dropping_http_response_cancels_owned_backend_without_reading_ahead() {
        use std::{
            sync::{
                atomic::{AtomicBool, AtomicUsize, Ordering},
                Arc,
            },
            task::{Context, Poll},
        };
        struct TrackedStream {
            dropped: Arc<AtomicBool>,
            polls: Arc<AtomicUsize>,
        }
        impl Stream for TrackedStream {
            type Item = Result<InferenceResponse, tonic::Status>;
            fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
                self.polls.fetch_add(1, Ordering::SeqCst);
                Poll::Pending
            }
        }
        impl Drop for TrackedStream {
            fn drop(&mut self) {
                self.dropped.store(true, Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let polls = Arc::new(AtomicUsize::new(0));
        let stream = Box::pin(TrackedStream {
            dropped: dropped.clone(),
            polls: polls.clone(),
        });
        let response = stream_completion(stream, text("first"), context(), false);
        assert_eq!(polls.load(Ordering::SeqCst), 0);
        drop(response);
        assert!(dropped.load(Ordering::SeqCst));
    }

    fn request() -> Value {
        json!({"model":"Qwen/Qwen3.5-35B-A3B","messages":[{"role":"user","content":"Hello"}]})
    }

    fn context() -> CompletionContext {
        CompletionContext {
            id: "chatcmpl-test".into(),
            created: 1,
            model: "requested-model".into(),
        }
    }

    fn backend(items: Vec<Result<InferenceResponse, tonic::Status>>) -> BackendStream {
        Box::pin(futures::stream::iter(items))
    }

    fn text(token: &str) -> InferenceResponse {
        InferenceResponse {
            token: token.into(),
            ..Default::default()
        }
    }

    fn done() -> InferenceResponse {
        InferenceResponse {
            status: 1,
            ..Default::default()
        }
    }

    async fn sse_data(response: Response) -> Vec<Value> {
        let body = axum::body::to_bytes(response.into_body(), MAX_COMPLETION_BYTES)
            .await
            .unwrap();
        String::from_utf8(body.to_vec())
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter(|value| *value != "[DONE]")
            .map(|value| serde_json::from_str(value).unwrap())
            .collect()
    }

    #[test]
    fn native_request_preserves_multimodal_tool_history_and_extensions() {
        let payload = json!({
            "model":"Qwen/Qwen3.5-35B-A3B",
            "messages":[
                {"role":"developer","content":"Use the user's tools"},
                {"role":"user","content":[{"type":"text","text":"What is this?"},
                    {"type":"image_url","image_url":{"url":"data:image/png;base64,AQID"}}]},
                {"role":"assistant","content":null,"reasoning_content":"Need to inspect",
                    "tool_calls":[{"id":"call_1","type":"function","function":{"name":"inspect","arguments":"{}"}}]},
                {"role":"tool","tool_call_id":"call_1","content":"Result"}
            ],
            "tools":[{"type":"function","function":{"name":"inspect","parameters":{"type":"object","properties":{}},"strict":true}}],
            "tool_choice":"auto", "parallel_tool_calls":true,
            "response_format":{"type":"json_schema","json_schema":{"name":"result","schema":{"type":"object"}}},
            "max_completion_tokens":123,"stop":["END"],"top_p":0.95
        });
        let validated = validate_request(payload.clone()).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&validated.grpc.chat_request_json).unwrap(),
            payload
        );
        assert!(validated.grpc.prompt.is_empty());
        assert!(validated.grpc.image_data.is_empty());
        assert_eq!(validated.grpc.max_tokens, 123);
        assert_eq!(validated.grpc.stop, vec!["END"]);
        assert!(validated.grpc.tools.is_empty());
    }

    #[test]
    fn bare_inference_does_not_gain_host_tools() {
        let validated = validate_request(request()).unwrap();
        assert!(validated.grpc.tools.is_empty());
        assert!(
            serde_json::from_str::<Value>(&validated.grpc.chat_request_json)
                .unwrap()
                .get("tools")
                .is_none()
        );
    }

    #[test]
    fn validation_reports_precise_client_errors() {
        let cases = [
            ("model", json!("")),
            ("messages", json!([])),
            ("temperature", json!(2.1)),
            ("temperature", json!(-0.1)),
            ("max_completion_tokens", json!(0)),
            ("top_p", json!(1.1)),
            ("stream", json!("true")),
            ("stop", json!(["a", "b", "c", "d", "e"])),
            ("n", json!(0)),
            ("tool_choice", json!("required")),
        ];
        for (param, value) in cases {
            let mut payload = request();
            payload[param] = value;
            let error = validate_request(payload).err().unwrap();
            assert_eq!(error.status, StatusCode::BAD_REQUEST, "{param}");
            assert_eq!(error.param.as_deref(), Some(param), "{param}");
        }
    }

    #[test]
    fn invalid_tool_selection_and_uncorrelated_tool_messages_are_rejected() {
        let mut payload = request();
        payload["tool_choice"] = json!({"type":"function","function":{"name":"absent"}});
        assert!(validate_request(payload).is_err());
        let mut payload = request();
        payload["messages"] = json!([{"role":"tool","content":"result"}]);
        assert_eq!(
            validate_request(payload).err().unwrap().param.as_deref(),
            Some("messages[0].tool_call_id")
        );
    }

    #[test]
    fn model_ids_are_exact_sorted_deduplicated_and_use_openai_envelope() {
        let list = serde_json::to_value(model_list([
            "z.gguf".into(),
            "Qwen/Qwen3.5".into(),
            "z.gguf".into(),
            "".into(),
        ]))
        .unwrap();
        assert_eq!(list["object"], "list");
        assert_eq!(list["data"].as_array().unwrap().len(), 2);
        assert_eq!(list["data"][0]["id"], "Qwen/Qwen3.5");
        assert!(list["data"][0]["created"].is_number());
    }

    #[tokio::test]
    async fn text_stream_preserves_whitespace_unicode_and_json_as_text() {
        let events = sse_data(stream_completion(
            backend(vec![
                Ok(text("世界\n")),
                Ok(text("{\"name\":\"run_shell\",\"arguments\":{}}")),
                Ok(done()),
            ]),
            text("Hello "),
            context(),
            false,
        ))
        .await;
        assert_eq!(events[0]["choices"][0]["delta"]["role"], "assistant");
        let content = events
            .iter()
            .filter_map(|event| event["choices"][0]["delta"]["content"].as_str())
            .collect::<String>();
        assert_eq!(
            content,
            "Hello 世界\n{\"name\":\"run_shell\",\"arguments\":{}}"
        );
        assert!(events
            .iter()
            .all(|event| event["choices"][0]["delta"].get("tool_calls").is_none()));
        assert_eq!(
            events.last().unwrap()["choices"][0]["finish_reason"],
            "stop"
        );
    }

    #[tokio::test]
    async fn native_tool_deltas_reasoning_usage_and_finish_reason_survive() {
        let chunks = [
            json!({"id":"backend-id","object":"chat.completion.chunk","created":7,"model":"backend-model",
                "choices":[{"index":0,"delta":{"role":"assistant","reasoning_content":"Think"},"finish_reason":null}]}),
            json!({"id":"backend-id","object":"chat.completion.chunk","created":7,"model":"backend-model",
                "choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"inspect","arguments":"{\"x\":"}}]},"finish_reason":null}]}),
            json!({"id":"backend-id","object":"chat.completion.chunk","created":7,"model":"backend-model",
                "choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"1}"}}]},"finish_reason":"tool_calls"}]}),
            json!({"id":"backend-id","object":"chat.completion.chunk","created":7,"model":"backend-model","choices":[],
                "usage":{"prompt_tokens":2,"completion_tokens":3,"total_tokens":5}}),
        ];
        let frame = |value: &Value| InferenceResponse {
            token: "mirrored text must not duplicate".into(),
            chat_response_json: value.to_string(),
            ..Default::default()
        };
        let events = sse_data(stream_completion(
            backend(
                chunks[1..]
                    .iter()
                    .map(|value| Ok(frame(value)))
                    .chain([Ok(done())])
                    .collect(),
            ),
            frame(&chunks[0]),
            context(),
            true,
        ))
        .await;
        assert_eq!(events.len(), chunks.len());
        for (mut expected, actual) in chunks.into_iter().zip(events) {
            expected["model"] = json!("requested-model");
            assert_eq!(actual, expected);
        }
    }

    #[tokio::test]
    async fn native_nonstream_tool_call_is_returned_without_execution() {
        let response = json!({"id":"backend-id","object":"chat.completion","created":7,"model":"backend-model",
            "choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[
                {"id":"call_1","type":"function","function":{"name":"run_shell","arguments":"{\"command\":\"test\"}"}}]},"finish_reason":"tool_calls"}],
            "usage":{"prompt_tokens":2,"completion_tokens":3,"total_tokens":5}});
        let first = InferenceResponse {
            status: 1,
            chat_response_json: response.to_string(),
            ..Default::default()
        };
        let actual = collect_completion(backend(vec![]), first, context())
            .await
            .unwrap();
        let mut expected = response;
        expected["model"] = json!("requested-model");
        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn streamed_inference_error_is_visible_and_has_no_success_finish() {
        let events = sse_data(stream_completion(
            backend(vec![Err(tonic::Status::unavailable("node disappeared"))]),
            text("partial"),
            context(),
            false,
        ))
        .await;
        assert_eq!(events.last().unwrap()["error"]["code"], "node_unavailable");
        assert!(events
            .iter()
            .all(|event| event["choices"][0]["finish_reason"].is_null()));
    }

    #[tokio::test]
    async fn truncated_inference_is_an_error_in_both_modes() {
        let events = sse_data(stream_completion(
            backend(vec![]),
            text("partial"),
            context(),
            false,
        ))
        .await;
        assert_eq!(
            events.last().unwrap()["error"]["code"],
            "incomplete_response"
        );
        assert_eq!(
            collect_completion(backend(vec![]), text("partial"), context())
                .await
                .err()
                .unwrap()
                .code,
            "incomplete_response"
        );
    }

    #[tokio::test]
    async fn structured_legacy_tool_calls_are_returned_without_index_in_nonstream() {
        let first = InferenceResponse {
            status: 3,
            tool_call: Some(ToolCall {
                function_name: "inspect".into(),
                arguments_json: "{}".into(),
            }),
            ..Default::default()
        };
        let completion = collect_completion(backend(vec![Ok(done())]), first, context())
            .await
            .unwrap();
        let message = &completion["choices"][0]["message"];
        assert_eq!(message["content"], Value::Null);
        assert_eq!(message["tool_calls"][0]["function"]["name"], "inspect");
        assert!(message["tool_calls"][0].get("index").is_none());
        assert_eq!(completion["choices"][0]["finish_reason"], "tool_calls");
        assert!(completion.get("usage").is_none());
    }

    #[tokio::test]
    async fn embedded_token_limit_is_reported_as_length_in_both_modes() {
        let final_frame = InferenceResponse {
            status: 1,
            finish_reason: "length".into(),
            ..Default::default()
        };
        let events = sse_data(stream_completion(
            backend(vec![Ok(final_frame.clone())]),
            text("truncated"),
            context(),
            false,
        ))
        .await;
        assert_eq!(
            events.last().unwrap()["choices"][0]["finish_reason"],
            "length"
        );
        let response =
            collect_completion(backend(vec![Ok(final_frame)]), text("truncated"), context())
                .await
                .unwrap();
        assert_eq!(response["choices"][0]["finish_reason"], "length");
    }

    #[test]
    fn retry_is_limited_to_unavailable_or_busy_before_output() {
        assert!(retryable_before_output(&grpc_error(
            tonic::Status::resource_exhausted("busy")
        )));
        assert!(retryable_before_output(&grpc_error(
            tonic::Status::unavailable("offline")
        )));
        for error in [
            tonic::Status::invalid_argument("bad request"),
            tonic::Status::deadline_exceeded("timed out"),
            tonic::Status::internal("inference failed"),
            tonic::Status::not_found("wrong model"),
        ] {
            assert!(!retryable_before_output(&grpc_error(error)));
        }
        assert!(!retryable_before_output(&ApiError::server(
            "partial stream",
            "incomplete_response"
        )));
    }
}
