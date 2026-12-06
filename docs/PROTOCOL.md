# Protocol

## Public HTTP

| Endpoint | Behavior |
| --- | --- |
| `GET /health` (also `/`) | JSON hub version, node/online counts, legacy tool status, and inference path |
| `GET /nodes` | Sorted node registry with status, serving model, `managed`, `last_seen` Unix seconds, and error details |
| `POST /nodes` | Spawn a local managed worker; returns actual PID, node ID, and log path |
| `DELETE /nodes/:id` | Stop/reap a managed worker or remove a remote registration |
| `GET /models` | Local GGUF files with size/projector metadata and online worker entries |
| `GET /v1/models` | OpenAI list envelope containing online serving model IDs only |
| `POST /v1/chat/completions` | OpenAI Chat Completions with incremental SSE or native JSON |
| `GET /ws` | Legacy text chat socket, one in-flight request per connection; disconnect cancels generation |
| `/agents` and `/agents/:id` | Legacy preset CRUD; new clients select a model directly |

Spawn body:

```json
{
  "port": 50050,
  "model_file": "C:/models/Qwen3.5-Q4_K_M.gguf",
  "model_name": "qwen35",
  "model_repo": null,
  "gpu_layers": 99,
  "n_ctx": 8192,
  "mmproj_file": null,
  "llama_server": "C:/llama/llama-server.exe",
  "rpc_servers": "192.168.1.20:50052"
}
```

For an existing engine, use `backend_url` and optional `backend_model`, omit `llama_server` and the model file. For an embedded worker, omit both server selectors. Hugging Face downloads use `model_repo` plus `model_file`; selecting a local file sends an absolute path and canonicalizes its identity for inventory deduplication. An optional `model_name` assigns a public serving ID shared by replicas; it does not change the upstream backend ID. Context limits, RPC peer syntax, model selection, duplicate node IDs, and occupied worker ports are checked before launch. Asynchronous engine startup errors subsequently appear as `Failed` with a bounded log tail.

Chat Completions errors use OpenAI error envelopes and meaningful HTTP status codes. Unsupported or invalid node options are client errors; unavailable/busy nodes and backend failures are distinguishable. Streaming data frames preserve upstream native fields and conclude with `[DONE]` after a successful finish. A stream failure emits an error frame, without fabricating a successful finish.

HTTP request limit: 16 MiB. Hub gRPC transport limit: 64 MiB to account for protocol encoding; the worker also applies its own request/event/output bounds. Long-running inference has idle timeouts rather than a short total deadline.

## gRPC

Source: `indigo-core/proto/inference.proto`. `RegisterNode` includes node ID, reachable URL, port, and serving model. `Ping` reports backend readiness. `RunInference` streams status-bearing protobuf frames.

`InferenceRequest` retains the legacy prompt, max tokens, temperature, image bytes, stops, model name, and tool definitions. Additive field `chat_request_json` (tag 8) carries the lossless native chat request. The public gateway uses that field without duplicate prompt/image payloads. The selected node's own model ID is substituted for display aliases when calling an upstream engine.

`InferenceResponse` retains token/status/error/tool call and adds `chat_response_json` (tag 5). External backends use this field for complete OpenAI responses or chunks, preserving tool IDs/deltas, reasoning, usage, and finish reasons. Embedded text inference uses token frames and terminal `finish_reason` (tag 6) to distinguish `stop` from token/context exhaustion (`length`). Status values remain Streaming=0, Success=1, Error=2, ToolCall=3. Every generation must end with a terminal status; ending without one is a visible error.

Registration carries protocol version 2, backend type, and runtime version. The hub rejects incompatible workers with an actionable rebuild/restart error; it does not silently route modern JSON requests to old prompt-only runtimes. Rebuild common/hub/node together when changing the protobuf. Fine-grained backend capability negotiation remains future work.

## Deprecated surfaces

Hub tool/MCP HTTP endpoints are registered only with `--enable-legacy-tools`. Their gRPC equivalents reject calls when disabled. Node tool execution/mutations always return Unimplemented. The old generic `HandleMcp` name refers to a legacy transport shim, not a compliant MCP server. Configure actual MCP servers in the external harness. No OpenAI Responses, embeddings, audio, or batch endpoints are implemented.
