//! Inference backends. Clients own their agent harnesses; Indigo transports inference.
use anyhow::{anyhow, bail, Context, Result};
use futures_util::StreamExt;
use indigo_common::inference::InferenceRequest;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};

const MAX_EVENT_BYTES: usize = 4 * 1024 * 1024;
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_TOKENS: u32 = 131_072;

#[derive(Debug)]
pub struct BackendHttpError {
    pub status: u16,
    pub message: String,
}
impl std::fmt::Display for BackendHttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Backend HTTP {}: {}", self.status, self.message)
    }
}
impl std::error::Error for BackendHttpError {}

#[derive(Debug, Default)]
pub struct GenerationEvent {
    pub token: String,
    pub chat_response_json: String,
    pub finish_reason: String,
}

#[derive(Debug)]
pub struct InferenceEngine {
    backend: Backend,
    pub model_name: String,
    slots: Arc<Semaphore>,
    capacity: usize,
}

#[derive(Debug)]
enum Backend {
    OpenAi(OpenAiBackend),
    #[cfg(feature = "embedded")]
    Embedded(embedded::EmbeddedBackend),
}

#[derive(Debug)]
struct OpenAiBackend {
    client: reqwest::Client,
    base_url: reqwest::Url,
    model: String,
    api_key: Option<String>,
}

impl InferenceEngine {
    pub async fn openai(base_url: &str, model: Option<String>, capacity: usize) -> Result<Self> {
        let mut url = reqwest::Url::parse(base_url).context("Invalid backend URL")?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            bail!("Backend URL must be an HTTP(S) API base URL without credentials, query or fragment");
        }
        let path = url.path().trim_end_matches('/');
        let api_path = if path.ends_with("/v1") {
            format!("{path}/")
        } else {
            format!("{path}/v1/")
        };
        url.set_path(&api_path);
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(120))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let api_key = std::env::var("INDIGO_BACKEND_API_KEY")
            .ok()
            .filter(|s| !s.is_empty());
        let mut backend = OpenAiBackend {
            client,
            base_url: url,
            model: String::new(),
            api_key,
        };
        let models = backend
            .models()
            .await
            .context("Backend is not ready; check its URL and model loading logs")?;
        backend.model = match model {
            Some(model) if !model.trim().is_empty() => model,
            _ => models
                .get("data")
                .and_then(Value::as_array)
                .and_then(|models| models.first())
                .and_then(|m| m.get("id"))
                .and_then(Value::as_str)
                .context("Backend did not advertise a model; use --backend-model")?
                .to_string(),
        };
        Ok(Self {
            model_name: backend.model.clone(),
            backend: Backend::OpenAi(backend),
            slots: Arc::new(Semaphore::new(capacity)),
            capacity,
        })
    }

    #[cfg(feature = "embedded")]
    pub async fn embedded(options: embedded::Options) -> Result<Self> {
        let model_name = if let Some(repo) = &options.model_repo {
            format!("{repo}/{}", options.model_file)
        } else {
            std::path::Path::new(&options.model_file)
                .file_name()
                .and_then(|name| name.to_str())
                .context("Invalid GGUF filename")?
                .to_string()
        };
        let backend = embedded::EmbeddedBackend::start(options).await?;
        Ok(Self {
            backend: Backend::Embedded(backend),
            model_name,
            slots: Arc::new(Semaphore::new(1)),
            capacity: 1,
        })
    }

    pub fn backend_name(&self) -> &'static str {
        match &self.backend {
            Backend::OpenAi(_) => "openai",
            #[cfg(feature = "embedded")]
            Backend::Embedded(_) => "llama.cpp",
        }
    }

    pub fn active_requests(&self) -> usize {
        self.capacity.saturating_sub(self.slots.available_permits())
    }
    pub fn capacity(&self) -> usize {
        self.capacity
    }
    pub fn try_acquire(&self) -> Result<OwnedSemaphorePermit> {
        self.slots.clone().try_acquire_owned().map_err(|_| {
            anyhow!(
                "Node is busy ({} inference slots); retry or route to another node",
                self.capacity
            )
        })
    }

    pub async fn ready(&self) -> bool {
        match &self.backend {
            Backend::OpenAi(backend) => {
                tokio::time::timeout(Duration::from_secs(3), backend.models())
                    .await
                    .is_ok_and(|result| result.is_ok())
            }
            #[cfg(feature = "embedded")]
            Backend::Embedded(backend) => backend.is_ready(),
        }
    }

    pub fn validate_request(&self, request: &InferenceRequest) -> Result<()> {
        if request
            .prompt
            .len()
            .saturating_add(request.chat_request_json.len())
            .saturating_add(request.image_data.len())
            > MAX_REQUEST_BYTES
        {
            bail!("Inference request exceeds the 16 MiB limit");
        }
        if !request.temperature.is_finite() || !(0.0..=2.0).contains(&request.temperature) {
            bail!("temperature must be finite and between 0 and 2");
        }
        if request.max_tokens > MAX_OUTPUT_TOKENS {
            bail!("max_tokens cannot exceed {MAX_OUTPUT_TOKENS}");
        }
        if request.stop.len() > 16 || request.stop.iter().any(|s| s.is_empty() || s.len() > 4096) {
            bail!("stop supports up to 16 nonempty strings, each at most 4096 bytes");
        }
        match &self.backend {
            Backend::OpenAi(backend) => {
                backend.request_body(request)?;
            }
            #[cfg(feature = "embedded")]
            Backend::Embedded(_) => {
                embedded::validated_input(request)?;
            }
        }
        Ok(())
    }

    pub fn generate_stream(
        self: &Arc<Self>,
        request: InferenceRequest,
    ) -> mpsc::Receiver<Result<GenerationEvent>> {
        let (tx, rx) = mpsc::channel(32);
        let engine = self.clone();
        tokio::spawn(async move {
            let result = match &engine.backend {
                Backend::OpenAi(backend) => backend.generate(request, &tx).await,
                #[cfg(feature = "embedded")]
                Backend::Embedded(backend) => backend.generate(request, tx.clone()).await,
            };
            if let Err(error) = result {
                let _ = tx.send(Err(error)).await;
            }
        });
        rx
    }
}

impl OpenAiBackend {
    fn authorize(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(key) = &self.api_key {
            builder.bearer_auth(key)
        } else {
            builder
        }
    }

    async fn models(&self) -> Result<Value> {
        let response = self
            .authorize(self.client.get(self.base_url.join("models")?))
            .timeout(Duration::from_secs(10))
            .send()
            .await?;
        if !response.status().is_success() {
            bail!("Backend model probe returned HTTP {}", response.status());
        }
        let bytes = limited_body(response, MAX_EVENT_BYTES).await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn request_body(&self, request: &InferenceRequest) -> Result<Value> {
        if !request.tools.is_empty() {
            bail!("Send tool definitions in a native OpenAI chat request; legacy tool definitions are not supported");
        }
        let mut body = if request.chat_request_json.is_empty() {
            if !request.image_data.is_empty() {
                bail!("Send images as OpenAI messages[].content image_url parts through /v1/chat/completions");
            }
            let messages = match serde_json::from_str::<Value>(&request.prompt) {
                Ok(messages) if messages.is_array() => messages,
                _ => json!([{ "role": "user", "content": request.prompt }]),
            };
            let mut value = json!({"messages": messages, "stream": true, "temperature": request.temperature,
                "max_tokens": if request.max_tokens == 0 { 2048 } else { request.max_tokens }});
            if !request.stop.is_empty() {
                value["stop"] = json!(request.stop);
            }
            value
        } else {
            serde_json::from_str::<Value>(&request.chat_request_json)
                .context("Invalid chat_request_json")?
        };
        if !body.is_object() || !body.get("messages").is_some_and(Value::is_array) {
            bail!("Chat request must be an object with a messages array");
        }
        // The public alias routes to this node; the upstream can use its own model ID.
        body["model"] = json!(self.model);
        Ok(body)
    }

    async fn generate(
        &self,
        request: InferenceRequest,
        tx: &mpsc::Sender<Result<GenerationEvent>>,
    ) -> Result<()> {
        let body = self.request_body(&request)?;
        let streaming = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
        let response = tokio::select! {
            _ = tx.closed() => return Ok(()),
            result = self.authorize(self.client.post(self.base_url.join("chat/completions")?)).json(&body).send() => result?,
        };
        if !response.status().is_success() {
            let status = response.status();
            let bytes = limited_body(response, MAX_EVENT_BYTES).await?;
            return Err(BackendHttpError {
                status: status.as_u16(),
                message: String::from_utf8_lossy(&bytes).to_string(),
            }
            .into());
        }
        if !streaming {
            let bytes = tokio::select! { _ = tx.closed() => return Ok(()), result = limited_body(response, MAX_BODY_BYTES) => result? };
            let value: Value = serde_json::from_slice(&bytes)
                .context("Backend returned invalid completion JSON")?;
            reject_backend_error(&value)?;
            if !value
                .get("choices")
                .and_then(Value::as_array)
                .is_some_and(|choices| {
                    !choices.is_empty()
                        && choices
                            .iter()
                            .all(|choice| choice.get("message").is_some_and(Value::is_object))
                })
            {
                bail!("Backend returned an invalid chat completion: missing choices[].message");
            }
            let token = value
                .pointer("/choices/0/message/content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let _ = tx
                .send(Ok(GenerationEvent {
                    token,
                    chat_response_json: serde_json::to_string(&value)?,
                    finish_reason: value
                        .pointer("/choices/0/finish_reason")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                }))
                .await;
            return Ok(());
        }
        let mut stream = response.bytes_stream();
        let mut decoder = SseDecoder::default();
        let mut finished = false;
        loop {
            let next =
                tokio::select! { _ = tx.closed() => return Ok(()), next = stream.next() => next };
            let Some(next) = next else { break };
            for event in decoder.push(&next?)? {
                if event.trim().is_empty() {
                    continue;
                }
                if event == "[DONE]" {
                    if !finished {
                        bail!("Backend sent [DONE] before a completion finish reason; response may be incomplete");
                    }
                    return Ok(());
                }
                let value: Value =
                    serde_json::from_str(&event).context("Backend returned invalid SSE JSON")?;
                reject_backend_error(&value)?;
                finished |= value
                    .get("choices")
                    .and_then(Value::as_array)
                    .is_some_and(|choices| {
                        choices
                            .iter()
                            .any(|c| c.get("finish_reason").is_some_and(|r| !r.is_null()))
                    });
                let token = value
                    .pointer("/choices/0/delta/content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if tx
                    .send(Ok(GenerationEvent {
                        token,
                        chat_response_json: serde_json::to_string(&value)?,
                        finish_reason: value
                            .pointer("/choices/0/finish_reason")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    }))
                    .await
                    .is_err()
                {
                    return Ok(());
                }
            }
        }
        if !decoder.is_empty() || !finished {
            bail!(
                "Backend stream ended before a completion terminator; response may be incomplete"
            );
        }
        Ok(())
    }
}

fn reject_backend_error(value: &Value) -> Result<()> {
    if let Some(error) = value.get("error") {
        bail!("Backend inference error: {error}");
    }
    Ok(())
}

async fn limited_body(response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if bytes.len().saturating_add(chunk.len()) > limit {
            bail!(
                "Backend response exceeds the {} MiB limit",
                limit / 1024 / 1024
            );
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Decode SSE independently of HTTP packet boundaries and partial UTF-8 sequences.
#[derive(Debug, Default)]
struct SseDecoder {
    pending: Vec<u8>,
    data: Vec<u8>,
}

impl SseDecoder {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>> {
        self.pending.extend_from_slice(bytes);
        let mut events = Vec::new();
        let mut consumed = 0;
        while let Some(end) = self.pending[consumed..].iter().position(|&b| b == b'\n') {
            let end = consumed + end;
            let mut line = &self.pending[consumed..end];
            if line.last() == Some(&b'\r') {
                line = &line[..line.len() - 1];
            }
            if line.is_empty() {
                if !self.data.is_empty() {
                    self.data.pop();
                    events.push(
                        String::from_utf8(std::mem::take(&mut self.data))
                            .context("Backend SSE contains invalid UTF-8")?,
                    );
                }
            } else if let Some(value) = line.strip_prefix(b"data:") {
                let value = value.strip_prefix(b" ").unwrap_or(value);
                self.data.extend_from_slice(value);
                self.data.push(b'\n');
                if self.data.len() > MAX_EVENT_BYTES {
                    bail!("Backend SSE event exceeds 4 MiB");
                }
            }
            consumed = end + 1;
        }
        self.pending.drain(..consumed);
        if self.pending.len().saturating_add(self.data.len()) > MAX_EVENT_BYTES {
            bail!("Backend SSE event exceeds 4 MiB");
        }
        Ok(events)
    }
    fn is_empty(&self) -> bool {
        self.pending.is_empty() && self.data.is_empty()
    }
}

#[cfg(feature = "embedded")]
pub mod embedded;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_preserves_utf8_and_multiple_fields_across_every_packet_boundary() {
        let input = "data: {\"text\":\"世界🌍\"}\r\n\r\n: heartbeat\r\ndata: second\r\ndata: line\r\n\r\ndata: [DONE]\n\n";
        for boundary in 0..=input.len() {
            let mut decoder = SseDecoder::default();
            let mut events = decoder.push(&input.as_bytes()[..boundary]).unwrap();
            events.extend(decoder.push(&input.as_bytes()[boundary..]).unwrap());
            assert_eq!(
                events,
                vec!["{\"text\":\"世界🌍\"}", "second\nline", "[DONE]"]
            );
            assert!(decoder.is_empty());
        }
    }

    #[test]
    fn sse_rejects_unbounded_events() {
        let mut decoder = SseDecoder::default();
        assert!(decoder.push(&vec![b'x'; MAX_EVENT_BYTES + 1]).is_err());
    }

    async fn mock_backend(
        payload: Value,
        streaming: bool,
    ) -> (Arc<InferenceEngine>, tokio::task::JoinHandle<()>) {
        use axum::{
            routing::{get, post},
            Json, Router,
        };
        let app = Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(json!({"data":[{"id":"upstream-model"}]})) }),
            )
            .route(
                "/v1/chat/completions",
                post(move |Json(body): Json<Value>| {
                    let payload = payload.clone();
                    async move {
                        assert_eq!(body["model"], "upstream-model");
                        assert_eq!(body["custom_option"], true);
                        if streaming {
                            let text = format!("data: {payload}\n\ndata: [DONE]\n\n");
                            axum::response::Response::builder()
                                .header("content-type", "text/event-stream")
                                .body(axum::body::Body::from(text))
                                .unwrap()
                        } else {
                            axum::response::Response::new(axum::body::Body::from(
                                payload.to_string(),
                            ))
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let engine = Arc::new(
            InferenceEngine::openai(&format!("http://{addr}"), None, 1)
                .await
                .unwrap(),
        );
        (engine, task)
    }

    #[tokio::test]
    async fn proxy_preserves_tools_reasoning_usage_and_extension_fields() {
        for streaming in [false, true] {
            let payload = json!({"id":"test","choices":[{"index":0,"message":{"content":null,"tool_calls":[{"id":"call","function":{"name":"lookup","arguments":"{}"}}]},"delta":{"reasoning_content":"thinking","tool_calls":[{"id":"call"}]},"finish_reason":"tool_calls"}],"usage":{"total_tokens":7}});
            let (engine, task) = mock_backend(payload.clone(), streaming).await;
            let permit = engine.try_acquire().unwrap();
            assert!(engine.try_acquire().is_err());
            let mut rx = engine.generate_stream(InferenceRequest { chat_request_json: json!({"model":"public-alias","messages":[{"role":"user","content":"hi"}],"stream":streaming,"custom_option":true}).to_string(), ..Default::default() });
            let event = rx.recv().await.unwrap().unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&event.chat_response_json).unwrap(),
                payload
            );
            assert!(rx.recv().await.is_none());
            drop(permit);
            assert!(engine.try_acquire().is_ok());
            task.abort();
        }
    }

    #[tokio::test]
    async fn proxy_reports_upstream_error_without_success() {
        let (engine, task) = mock_backend(
            json!({"error":{"message":"unsupported architecture"}}),
            true,
        )
        .await;
        let mut rx = engine.generate_stream(InferenceRequest { chat_request_json: json!({"messages":[{"role":"user","content":"hi"}],"stream":true,"custom_option":true}).to_string(), ..Default::default() });
        assert!(rx
            .recv()
            .await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("unsupported architecture"));
        assert!(rx.recv().await.is_none());
        task.abort();
    }

    #[tokio::test]
    async fn premature_done_is_an_error_after_partial_content() {
        let (engine, task) = mock_backend(
            json!({"choices":[{"delta":{"content":"partial"},"finish_reason":null}]}),
            true,
        )
        .await;
        let mut rx = engine.generate_stream(InferenceRequest { chat_request_json: json!({"messages":[{"role":"user","content":"hi"}],"stream":true,"custom_option":true}).to_string(), ..Default::default() });
        assert_eq!(rx.recv().await.unwrap().unwrap().token, "partial");
        assert!(rx
            .recv()
            .await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("before a completion finish reason"));
        assert!(rx.recv().await.is_none());
        task.abort();
    }

    #[tokio::test]
    async fn dropped_consumer_cancels_upstream_stream() {
        use axum::{
            routing::{get, post},
            Json, Router,
        };
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Cancelled(Arc<AtomicBool>);
        impl Drop for Cancelled {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let observed = cancelled.clone();
        let app = Router::new().route("/v1/models", get(|| async { Json(json!({"data":[{"id":"mock"}]})) }))
            .route("/v1/chat/completions", post(move || {
                let observed = observed.clone();
                async move {
                    let stream = async_stream::stream! {
                        let _guard = Cancelled(observed);
                        yield Ok::<_, std::io::Error>("data: {\"choices\":[{\"delta\":{\"content\":\"first\"},\"finish_reason\":null}]}\n\n");
                        std::future::pending::<()>().await;
                    };
                    axum::response::Response::builder().header("content-type", "text/event-stream").body(axum::body::Body::from_stream(stream)).unwrap()
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let engine = Arc::new(
            InferenceEngine::openai(&format!("http://{address}"), None, 1)
                .await
                .unwrap(),
        );
        let mut rx = engine.generate_stream(InferenceRequest {
            prompt: "hi".to_string(),
            ..Default::default()
        });
        assert_eq!(rx.recv().await.unwrap().unwrap().token, "first");
        drop(rx);
        tokio::time::timeout(Duration::from_secs(3), async {
            while !cancelled.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("Dropping the consumer must cancel the upstream HTTP body");
        task.abort();
    }

    #[cfg(feature = "embedded")]
    #[tokio::test]
    #[ignore = "requires INDIGO_TEST_MODEL pointing to a local GGUF"]
    async fn native_model_smoke_reuses_context_without_leaking_history() {
        let model_file =
            std::env::var("INDIGO_TEST_MODEL").expect("Set INDIGO_TEST_MODEL to a local GGUF path");
        let gpu_layers = std::env::var("INDIGO_TEST_GPU_LAYERS")
            .map(|value| {
                value
                    .parse::<u32>()
                    .expect("INDIGO_TEST_GPU_LAYERS must be an unsigned integer")
            })
            .unwrap_or(0);
        let started = std::time::Instant::now();
        let engine = Arc::new(
            InferenceEngine::embedded(embedded::Options {
                model_repo: None,
                model_file,
                cache_dir: std::path::PathBuf::from("./models"),
                gpu_layers,
                n_ctx: 512,
                n_batch: 64,
                threads: Some(2),
            })
            .await
            .unwrap(),
        );
        assert!(engine.ready().await);
        let mut outputs = Vec::new();
        for _ in 0..2 {
            let _permit = engine.try_acquire().unwrap();
            let request = InferenceRequest {
                chat_request_json: json!({"messages":[{"role":"user","content":"Say hello."}],"temperature":0,"max_tokens":8}).to_string(),
                ..Default::default()
            };
            engine.validate_request(&request).unwrap();
            let mut rx = engine.generate_stream(request);
            let mut text = String::new();
            let mut finish_reason = String::new();
            while let Some(event) = rx.recv().await {
                let event = event.unwrap();
                text.push_str(&event.token);
                if !event.finish_reason.is_empty() {
                    finish_reason = event.finish_reason;
                }
            }
            assert!(!text.is_empty(), "Model emitted no text");
            assert_eq!(finish_reason, "length");
            outputs.push(text);
        }
        assert_eq!(
            outputs[0], outputs[1],
            "Greedy outputs should repeat after context reset"
        );
        eprintln!(
            "Native model '{}' generated twice with {gpu_layers} requested GPU layers in {:?}: {:?}",
            engine.model_name, started.elapsed(), outputs[0]
        );
    }
}
