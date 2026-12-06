//! A single native worker owns a persistent model and context. GPU allocations are reused.
use super::{GenerationEvent, MAX_OUTPUT_TOKENS};
use anyhow::{anyhow, bail, Context, Result};
use indigo_common::{inference::InferenceRequest, ChatMessage};
use llama_cpp_2::{
    context::{params::LlamaContextParams, LlamaContext},
    llama_backend::LlamaBackend,
    llama_batch::LlamaBatch,
    model::{params::LlamaModelParams, LlamaChatMessage, LlamaModel},
    sampling::LlamaSampler,
};
use serde_json::Value;
use std::{
    num::NonZeroU32,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug)]
pub struct Options {
    pub model_repo: Option<String>,
    pub model_file: String,
    pub cache_dir: PathBuf,
    pub gpu_layers: u32,
    pub n_ctx: u32,
    pub n_batch: u32,
    pub threads: Option<i32>,
}

#[derive(Debug)]
pub struct EmbeddedBackend {
    requests: mpsc::Sender<Work>,
    ready: Arc<AtomicBool>,
}

#[derive(Debug)]
struct Work {
    request: InferenceRequest,
    output: mpsc::Sender<Result<GenerationEvent>>,
    completed: oneshot::Sender<()>,
}

impl EmbeddedBackend {
    pub async fn start(options: Options) -> Result<Self> {
        let (requests, mut incoming) = mpsc::channel::<Work>(1);
        let (loaded, ready_rx) = oneshot::channel::<Result<()>>();
        let ready = Arc::new(AtomicBool::new(false));
        let worker_ready = ready.clone();
        std::thread::Builder::new().name("indigo-inference".to_string()).spawn(move || {
            let initialized = (|| -> Result<_> {
                let model_path = model_path(&options)?;
                let backend = LlamaBackend::init()?;
                let params = LlamaModelParams::default().with_n_gpu_layers(options.gpu_layers);
                let model = LlamaModel::load_from_file(&backend, &model_path, &params).with_context(||
                    format!("Cannot load GGUF '{}'. For an unsupported architecture use a current llama-server with --llama-server, or rebuild Indigo with its pinned native backend", model_path.display()))?;
                Ok((backend, model))
            })();
            let (backend, model) = match initialized {
                Ok(initialized) => initialized,
                Err(error) => { let _ = loaded.send(Err(error)); return; }
            };
            let mut params = LlamaContextParams::default()
                .with_n_ctx(NonZeroU32::new(options.n_ctx))
                .with_n_batch(options.n_batch)
                .with_n_ubatch(options.n_batch.min(512))
                .with_n_seq_max(1);
            if let Some(threads) = options.threads { params = params.with_n_threads(threads).with_n_threads_batch(threads); }
            // RoPE and Flash Attention stay at model/backend defaults.
            let mut context = match model.new_context(&backend, params) {
                Ok(context) => context,
                Err(error) => { let _ = loaded.send(Err(anyhow!("Cannot allocate inference context: {error}. Reduce --n-ctx or --gpu-layers"))); return; }
            };
            worker_ready.store(true, Ordering::Release);
            if loaded.send(Ok(())).is_err() { return; }
            while let Some(work) = incoming.blocking_recv() {
                if !work.output.is_closed() {
                    context.clear_kv_cache();
                    if let Err(error) = generate(&model, &mut context, options.n_batch, &work.request, &work.output) {
                        let _ = work.output.blocking_send(Err(error));
                    }
                    context.clear_kv_cache();
                }
                let _ = work.completed.send(());
            }
            worker_ready.store(false, Ordering::Release);
        })?;
        ready_rx
            .await
            .context("Native inference worker exited during startup")??;
        Ok(Self { requests, ready })
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire) && !self.requests.is_closed()
    }

    pub async fn generate(
        &self,
        request: InferenceRequest,
        output: mpsc::Sender<Result<GenerationEvent>>,
    ) -> Result<()> {
        let (completed, finished) = oneshot::channel();
        self.requests
            .send(Work {
                request,
                output,
                completed,
            })
            .await
            .context("Native inference worker is unavailable")?;
        finished
            .await
            .context("Native inference worker exited during generation")?;
        Ok(())
    }
}

fn model_path(options: &Options) -> Result<PathBuf> {
    if let Some(repo) = &options.model_repo {
        let api = hf_hub::api::sync::ApiBuilder::new()
            .with_cache_dir(options.cache_dir.clone())
            .build()?;
        let repo = api.repo(hf_hub::Repo::new(repo.clone(), hf_hub::RepoType::Model));
        let path = repo
            .get(&options.model_file)
            .context("Cannot download model from Hugging Face")?;
        // llama.cpp discovers split GGUF shards beside the first shard. Download all of them first.
        if let Some((prefix, suffix)) = options.model_file.rsplit_once("-00001-of-") {
            let count = suffix
                .strip_suffix(".gguf")
                .and_then(|s| s.parse::<u32>().ok())
                .context("Invalid split GGUF filename")?;
            if !(1..=1024).contains(&count) {
                bail!("Invalid split GGUF shard count");
            }
            for shard in 2..=count {
                repo.get(&format!("{prefix}-{shard:05}-of-{count:05}.gguf"))?;
            }
        }
        Ok(path)
    } else {
        let path = PathBuf::from(&options.model_file);
        if !path.is_file() {
            bail!("Model file '{}' does not exist. Choose a local GGUF or pass --model-repo and --model-file", path.display());
        }
        Ok(path)
    }
}

pub struct Input {
    messages: Option<Vec<ChatMessage>>,
    prompt: String,
    temperature: f32,
    max_tokens: usize,
    stop: Vec<String>,
    seed: u32,
    top_p: f32,
}

pub fn validated_input(request: &InferenceRequest) -> Result<Input> {
    if !request.image_data.is_empty() {
        bail!("Embedded inference is text-only; use --llama-server with --mmproj or a multimodal --backend-url");
    }
    if !request.tools.is_empty() {
        bail!("Tool calling requires --llama-server or --backend-url; Indigo leaves tool execution to your client harness");
    }
    let mut input = Input {
        messages: serde_json::from_str(&request.prompt).ok(),
        prompt: request.prompt.clone(),
        temperature: request.temperature,
        max_tokens: if request.max_tokens == 0 {
            2048
        } else {
            request.max_tokens as usize
        },
        stop: request.stop.clone(),
        seed: u32::MAX,
        top_p: 0.95,
    };
    if !request.chat_request_json.is_empty() {
        let body: Value = serde_json::from_str(&request.chat_request_json)
            .context("Invalid chat request JSON")?;
        let object = body.as_object().context("Chat request must be an object")?;
        const ALLOWED: &[&str] = &[
            "model",
            "messages",
            "stream",
            "stream_options",
            "temperature",
            "max_tokens",
            "max_completion_tokens",
            "stop",
            "seed",
            "top_p",
            "user",
            "metadata",
            "store",
            "n",
            "tools",
            "tool_choice",
            "response_format",
        ];
        for key in object.keys() {
            if !ALLOWED.contains(&key.as_str()) {
                bail!(
                    "Embedded inference cannot honor '{key}'; use --llama-server or --backend-url"
                );
            }
        }
        if object
            .get("tools")
            .is_some_and(|v| !v.is_null() && v.as_array().is_none_or(|v| !v.is_empty()))
            || object
                .get("tool_choice")
                .is_some_and(|v| !v.is_null() && v.as_str() != Some("none"))
        {
            bail!("Tool calling requires --llama-server or --backend-url");
        }
        if object
            .get("response_format")
            .is_some_and(|v| !v.is_null() && v.get("type").and_then(Value::as_str) != Some("text"))
        {
            bail!("Structured output requires --llama-server or --backend-url");
        }
        if object
            .get("n")
            .filter(|v| !v.is_null())
            .is_some_and(|v| v.as_u64() != Some(1))
        {
            bail!("Embedded inference supports n=1");
        }
        input.messages = Some(
            serde_json::from_value(body.get("messages").context("Missing messages")?.clone())
                .context("Invalid messages")?,
        );
        if let Some(value) = object.get("temperature").filter(|v| !v.is_null()) {
            input.temperature = value.as_f64().context("Invalid temperature")? as f32;
        }
        if let Some(value) = object
            .get("max_completion_tokens")
            .filter(|v| !v.is_null())
            .or_else(|| object.get("max_tokens").filter(|v| !v.is_null()))
        {
            input.max_tokens = value
                .as_u64()
                .filter(|&n| n > 0 && n <= u64::from(MAX_OUTPUT_TOKENS))
                .context("max_tokens must be between 1 and 131072")?
                as usize;
        }
        if let Some(value) = object.get("stop").filter(|v| !v.is_null()) {
            input.stop = if let Some(stop) = value.as_str() {
                vec![stop.to_string()]
            } else {
                serde_json::from_value(value.clone()).context("Invalid stop sequences")?
            };
        }
        if let Some(value) = object.get("seed").filter(|v| !v.is_null()) {
            input.seed = value
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .context("seed must be an unsigned 32-bit integer")?;
        }
        if let Some(value) = object.get("top_p").filter(|v| !v.is_null()) {
            input.top_p = value.as_f64().context("Invalid top_p")? as f32;
        }
    }
    if !input.temperature.is_finite() || !(0.0..=2.0).contains(&input.temperature) {
        bail!("temperature must be between 0 and 2");
    }
    if !input.top_p.is_finite() || input.top_p <= 0.0 || input.top_p > 1.0 {
        bail!("top_p must be greater than 0 and at most 1");
    }
    if input.stop.len() > 16 || input.stop.iter().any(|s| s.is_empty() || s.len() > 4096) {
        bail!("Invalid stop sequences");
    }
    if let Some(messages) = &input.messages {
        if messages.is_empty() {
            bail!("messages must not be empty");
        }
        for message in messages {
            if !matches!(message.role.as_str(), "system" | "user" | "assistant")
                || message.tool_calls.is_some()
                || message.tool_call_id.is_some()
            {
                bail!("Embedded inference supports system/user/assistant text messages; tool history requires --llama-server or --backend-url");
            }
            text_content(&message.content)?;
        }
    } else if input.prompt.is_empty() {
        bail!("prompt must not be empty");
    }
    Ok(input)
}

fn text_content(content: &Value) -> Result<String> {
    if let Some(text) = content.as_str() {
        return Ok(text.to_string());
    }
    if let Some(parts) = content.as_array() {
        let mut text = String::new();
        for part in parts {
            if part.get("type").and_then(Value::as_str) != Some("text") {
                bail!(
                    "Embedded inference supports text content only; use a multimodal --backend-url"
                );
            }
            text.push_str(
                part.get("text")
                    .and_then(Value::as_str)
                    .context("Missing text content")?,
            );
        }
        return Ok(text);
    }
    bail!("Message content must be text or an array of text parts")
}

fn generate(
    model: &LlamaModel,
    context: &mut LlamaContext<'_>,
    n_batch: u32,
    request: &InferenceRequest,
    output: &mpsc::Sender<Result<GenerationEvent>>,
) -> Result<()> {
    let input = validated_input(request)?;
    let is_chat = input.messages.is_some();
    let prompt = if let Some(messages) = input.messages {
        let template = model.chat_template(None).context("GGUF has no chat template; use a raw prompt or --llama-server with a template override")?;
        let chat = messages
            .iter()
            .map(|m| {
                Ok(LlamaChatMessage::new(
                    m.role.clone(),
                    text_content(&m.content)?,
                )?)
            })
            .collect::<Result<Vec<_>>>()?;
        model.apply_chat_template(&template, &chat, true).context("Native template renderer does not support this GGUF template; use --llama-server for modern Jinja templating")?
    } else {
        input.prompt
    };
    let vocab = model.vocab();
    // Chat templates own their special tokens. Raw prompts use the tokenizer's model defaults.
    let tokens = vocab.tokenize(prompt.as_bytes(), !is_chat, true);
    if tokens.is_empty() {
        bail!("Prompt produced no tokens");
    }
    let available = (context.n_ctx() as usize).saturating_sub(tokens.len());
    if available == 0 {
        bail!("Prompt has {} tokens and fills the {} token context; reduce history or increase --n-ctx", tokens.len(), context.n_ctx());
    }
    let mut batch = LlamaBatch::new(n_batch as usize, 1);
    for (chunk_index, chunk) in tokens.chunks(n_batch as usize).enumerate() {
        if output.is_closed() {
            return Ok(());
        }
        batch.clear();
        for (index, token) in chunk.iter().enumerate() {
            let position = chunk_index * n_batch as usize + index;
            batch.add(
                *token,
                i32::try_from(position)?,
                &[0],
                position + 1 == tokens.len(),
            )?;
        }
        context.decode(&mut batch).context("Prompt decode failed")?;
    }
    let mut sampler = if input.temperature == 0.0 {
        LlamaSampler::greedy()
    } else {
        LlamaSampler::chain_simple([
            LlamaSampler::top_p(input.top_p, 1),
            LlamaSampler::temp(input.temperature),
            LlamaSampler::dist(input.seed),
        ])
    };
    let mut text = BufferedText::new(input.stop);
    let limit = input.max_tokens.min(available);
    let mut sample_index = batch.n_tokens() - 1;
    let mut finish_reason = "length";
    for generated in 0..limit {
        if output.is_closed() {
            return Ok(());
        }
        let token = sampler.sample(context, sample_index);
        sampler.accept(token);
        if vocab.is_eog(token) {
            finish_reason = "stop";
            break;
        }
        let (chunk, stopped) = text.push(&vocab.token_to_piece(token, false, None));
        if !chunk.is_empty()
            && output
                .blocking_send(Ok(GenerationEvent {
                    token: chunk,
                    ..Default::default()
                }))
                .is_err()
        {
            return Ok(());
        }
        if stopped {
            let _ = output.blocking_send(Ok(GenerationEvent {
                finish_reason: "stop".to_string(),
                ..Default::default()
            }));
            return Ok(());
        }
        if generated + 1 == limit {
            break;
        }
        batch.clear();
        batch.add(token, i32::try_from(tokens.len() + generated)?, &[0], true)?;
        context
            .decode(&mut batch)
            .context("Generation decode failed")?;
        sample_index = 0;
    }
    let tail = text.finish();
    if !tail.is_empty() {
        let _ = output.blocking_send(Ok(GenerationEvent {
            token: tail,
            ..Default::default()
        }));
    }
    let _ = output.blocking_send(Ok(GenerationEvent {
        finish_reason: finish_reason.to_string(),
        ..Default::default()
    }));
    Ok(())
}

/// Retain only incomplete UTF-8 and a suffix that could start a stop string.
struct BufferedText {
    bytes: Vec<u8>,
    text: String,
    stops: Vec<String>,
}
impl BufferedText {
    fn new(stops: Vec<String>) -> Self {
        Self {
            bytes: Vec::new(),
            text: String::new(),
            stops,
        }
    }
    fn push(&mut self, bytes: &[u8]) -> (String, bool) {
        self.bytes.extend_from_slice(bytes);
        loop {
            match std::str::from_utf8(&self.bytes) {
                Ok(text) => {
                    self.text.push_str(text);
                    self.bytes.clear();
                    break;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    self.text.push_str(
                        std::str::from_utf8(&self.bytes[..valid]).expect("valid UTF-8 prefix"),
                    );
                    self.bytes.drain(..valid);
                    if let Some(invalid) = error.error_len() {
                        self.text.push('\u{fffd}');
                        self.bytes.drain(..invalid);
                    } else {
                        break;
                    }
                }
            }
        }
        if let Some(position) = self.stops.iter().filter_map(|s| self.text.find(s)).min() {
            let text = self.text[..position].to_string();
            self.text.clear();
            self.bytes.clear();
            return (text, true);
        }
        let held = self
            .text
            .char_indices()
            .filter_map(|(index, _)| {
                let suffix = &self.text[index..];
                self.stops
                    .iter()
                    .any(|s| s.starts_with(suffix))
                    .then_some(suffix.len())
            })
            .max()
            .unwrap_or(0);
        let ready = self.text.len() - held;
        let emitted = self.text[..ready].to_string();
        self.text.drain(..ready);
        (emitted, false)
    }
    fn finish(mut self) -> String {
        self.text.push_str(&String::from_utf8_lossy(&self.bytes));
        self.text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stops_and_utf8_work_across_all_token_boundaries() {
        let input = "世界🌍 hello</stop>ignored";
        for boundary in 0..=input.len() {
            let mut text = BufferedText::new(vec!["</stop>".to_string()]);
            let (mut output, stopped) = text.push(&input.as_bytes()[..boundary]);
            if !stopped {
                let (next, stopped) = text.push(&input.as_bytes()[boundary..]);
                output.push_str(&next);
                assert!(stopped);
            }
            assert_eq!(output, "世界🌍 hello");
        }
    }
    #[test]
    fn incomplete_stop_prefix_is_flushed_at_eog() {
        let mut text = BufferedText::new(vec!["stop".to_string()]);
        let (output, stopped) = text.push(b"hello st");
        assert_eq!(output, "hello ");
        assert!(!stopped);
        assert_eq!(text.finish(), "st");
    }
    #[test]
    fn tool_history_and_unsupported_controls_are_explicit_errors() {
        for body in [
            serde_json::json!({"messages":[{"role":"tool","content":"result"}]}),
            serde_json::json!({"messages":[{"role":"user","content":"hi"}],"response_format":{"type":"json_schema"}}),
            serde_json::json!({"messages":[{"role":"user","content":"hi"}],"reasoning_effort":"high"}),
        ] {
            assert!(validated_input(&InferenceRequest {
                chat_request_json: body.to_string(),
                ..Default::default()
            })
            .is_err());
        }
    }

    #[test]
    fn nullable_openai_options_use_defaults_and_max_tokens_fallback() {
        let body = serde_json::json!({"messages":[{"role":"user","content":"hi"}], "temperature":null,
            "top_p":null,"seed":null,"n":null,"max_completion_tokens":null,"max_tokens":64});
        let input = validated_input(&InferenceRequest {
            chat_request_json: body.to_string(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(input.max_tokens, 64);
        assert_eq!(input.temperature, 0.0);
        assert_eq!(input.top_p, 0.95);
    }
}
