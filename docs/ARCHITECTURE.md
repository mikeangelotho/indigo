# Architecture

Indigo separates device/process management from model execution and client agent orchestration.

```mermaid
flowchart LR
    UI[SolidJS management UI] -->|HTTP management| Hub[Rust Indigo hub]
    Client[Chat Completions client / agent harness] -->|/v1 models and chat| Hub
    Hub -->|model-aware gRPC streams| A[Indigo worker on device A]
    Hub -->|model-aware gRPC streams| B[Indigo worker on device B]
    A --> Embedded[Embedded llama.cpp text model]
    B --> Server[Managed llama-server / external engine]
    Server -->|llama.cpp RPC when configured| GPU1[GPU peer 1]
    Server -->|llama.cpp RPC when configured| GPU2[GPU peer 2]
    Client --> Tools[Client-owned MCP / shell / other tools]
```

## Hub

The hub uses Axum HTTP and Tonic gRPC. A shared in-memory registry tracks worker identity, address, serving model, readiness, ownership, and last-seen time. Registration is idempotent. A remote connection advertising a loopback address is corrected to its connection IP; explicit advertised addresses are preserved. IPv6 is parsed through URL/IP types.

Only online workers are eligible for routing. Exact serving IDs take priority over legacy display aliases; ambiguous aliases are rejected. Workers are sorted before round-robin selection, with independent cursors for each model. The gateway can try another replica on connection failure or a busy/unavailable rejection before any output. Unknown models fail rather than fall back to unrelated workers. Request completion and streaming use the same selection policy.

The hub launches the node binary directly, holds its child handle, redirects stdout/stderr to a log, and tracks Starting, Online, Offline, and Failed states. Starting nodes are not marked offline while a model is downloading/loading. Process exit records a bounded log tail. Stop reaps the actual process; Windows termination includes its child process tree. Hub shutdown stops owned workers. A remote worker can be removed from the local registry but is not remotely terminated and may register again on its next heartbeat.

Health checks run concurrently with bounded fan-out and per-probe timeouts. The hub does not hold registry locks during network calls. GGUF inventory runs off the async executor, scans configured model directories to bounded depth, deduplicates canonical paths, skips directory symlinks, and distinguishes projectors from language models. It does not recursively inspect source/build/dependency trees.

`/v1/models` describes running, routable model IDs. `/models` describes local GGUF inventory plus online node entries; those are different inventories with different purposes.

## Worker

An Indigo worker bridges the hub protocol to one of three backends:

- Embedded llama.cpp: a dedicated thread owns a reusable model/context and performs text inference. CPU is the portable default; accelerator features are explicit. GGUF chat templates determine formatting.
- Managed llama-server: Indigo launches a current server executable, passes model/context/projector/RPC options, waits for its health endpoint, and tears it down when stopping.
- Existing engine: Indigo connects to an OpenAI-compatible API base, discovers or uses an explicit model ID, and transports native completions/chunks without interpreting generated text.

Admission limits, bounded channels, transport/frame limits, and cancellation prevent uncontrolled request accumulation. Unsupported embedded capabilities produce actionable validation errors. Node tools do not execute shell commands or expose remote file APIs. Workers bind their listeners before registering and heartbeat only while their backend is ready.

## Client and harness boundary

The gateway preserves structured message content, request-scoped tools, tool choice, response format, reasoning fields, native usage, and streaming finish reasons. It validates obvious protocol errors, checks the first backend frame before committing a successful SSE response, and emits visible errors for truncated or failed inference.

Client harnesses decide whether and how to execute tools. Indigo never adds its legacy host tools to Chat Completions requests and never executes generated tool calls inside inference. There is no built-in automatic agent loop. Legacy agent records are optional presets stored in `agents.json`; chat history is browser-local. There is no SQLite persistence layer despite older documentation claiming one.

The UI is a static SolidJS/Router/Vite application. It uses real API data, aborts replaced/disconnected requests, sanitizes Markdown, and presents model setup, process state, errors, and client endpoint configuration directly. It does not infer hardware capacity from a filename or show fabricated telemetry.

## GPU topology and limits

An inference pool distributes independent requests among workers. It does not combine their VRAM or shard tensors through Indigo gRPC. A single-model network GPU configuration delegates tensor sharing to an upstream llama-server compiled with `GGML_RPC`; GPU peers run `ggml-rpc-server`. This is explicitly configured and must be benchmarked on the actual interconnect. Network transfer can dominate latency, especially over slow links.

There is no automatic installation/startup of RPC peer daemons, remote process execution, GPU discovery, VRAM scheduler, distributed model downloader, or consensus coordinator. Each device can run a hub to manage its own workers; the UI selects which hub receives local spawn commands. A worker can also register with a central hub through `--hub-url`.

HTTP management and gRPC registration default to loopback. LAN operation is opt-in and requires trusted network isolation; cluster authentication/TLS and tenant isolation remain future work. CORS is a browser-origin restriction, not authentication.
