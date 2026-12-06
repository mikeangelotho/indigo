# Indigo

Run local models, manage inference workers on your devices, and expose one model-aware OpenAI Chat Completions endpoint to your applications and agent harnesses.

The Rust hub owns local worker processes and routes requests to online workers serving the requested model. Workers can load GGUF through the embedded llama.cpp runtime, manage a current `llama-server`, or bridge an existing OpenAI-compatible engine such as vLLM. The static SolidJS/Router/Vite interface provides Overview, Nodes, Models, Playground, and Connect views.

## Quick start

Requirements: Rust stable, Node.js 22.12 or newer, and `protoc`. Embedded inference also needs a C++ compiler, CMake, and libclang. CUDA builds need a compatible NVIDIA toolkit/compiler; CPU and proxy builds do not need CUDA.

```powershell
# Embedded CPU worker + hub
cargo build --manifest-path indigo-core/Cargo.toml --locked

# Alternatively, skip native compilation and use llama-server or an existing engine
cargo build --manifest-path indigo-core/Cargo.toml --no-default-features --locked

# NVIDIA acceleration for embedded inference
cargo build --manifest-path indigo-core/Cargo.toml -p indigo-node --features cuda --locked

# Run from the repository root. Additional model folders can be repeated.
./indigo-core/target/debug/indigo-hub --model-dir ./models

# In another terminal
cd indigo-ui
npm ci
npm run dev
```

Open [the local interface](http://localhost:3000). In **Nodes**, choose a GGUF file, a managed llama-server executable, or an existing backend URL. Local workers are spawned on the machine running the selected hub. A proxy-only build needs one of the server modes.

The hub defaults to HTTP `127.0.0.1:3001` and gRPC `127.0.0.1:3002`. Node gRPC defaults to `50050`, health HTTP to `50150`, and a managed llama-server to `50250`. Port collisions and startup failures are surfaced in the UI. Process logs live in `logs/local-node-PORT.log`.

## Use from a client

Set the client's OpenAI-compatible Chat Completions base URL to `http://localhost:3001/v1`. Select the exact running model ID returned by `GET /v1/models`. Tools are supplied by the client, returned as tool calls, and executed by that client's harness. Indigo does not run host commands as part of inference.

Supported API: `GET /v1/models`, `POST /v1/chat/completions`, both streaming and non-streaming. Models that need tool calling, images, constrained JSON, or native reasoning should use a capable `llama-server`/external engine. The embedded path supports text chat and sampling and rejects unsupported options explicitly. The OpenAI Responses API is not implemented; clients that require it need an adapter.

See [client examples](docs/EXTERNAL_TOOLS.md) and [node runtime options](docs/NODE_RUNTIME.md).

## Multiple devices and network GPUs

Two distinct deployments are supported:

1. **Inference pool:** run workers on different devices, register them with a hub, and give replicas the same model ID. The hub routes separate requests across online replicas. Each worker holds its own model.
2. **One model across network GPUs:** use a managed llama-server built with RPC support and configure its RPC peer addresses. Run upstream `ggml-rpc-server` on the GPU devices. llama.cpp distributes model computation across those peers; Indigo manages the serving node and gateway.

For a trusted LAN hub, bind explicitly and permit your UI origin:

```powershell
./indigo-core/target/debug/indigo-hub --bind 0.0.0.0 --cors-origin http://192.168.1.10:3000

# Worker on another device; replace addresses with your LAN IPs
./indigo-core/target/debug/indigo-node --hub-url http://192.168.1.10:3002 --set-node-ip 0.0.0.0 --advertise-ip 192.168.1.20 --model-file ./models/Qwen3.5-Q4_K_M.gguf --model-name qwen35
```

Use trusted hosts and a private network/VPN. The hub's management/registration APIs do not yet implement authentication or TLS. Upstream llama.cpp RPC is also a trusted-network transport. Do not expose these listeners publicly. Browser origins are restricted to localhost by default; `--cors-origin` adds each permitted LAN origin.

Details and upstream build instructions: [architecture](docs/ARCHITECTURE.md), [runtime and RPC](docs/NODE_RUNTIME.md).

## Development and verification

```powershell
cargo fmt --manifest-path indigo-core/Cargo.toml --all --check
cargo test --manifest-path indigo-core/Cargo.toml --workspace --no-default-features --locked
cargo clippy --manifest-path indigo-core/Cargo.toml --workspace --no-default-features --locked
cargo build --manifest-path indigo-core/Cargo.toml --no-default-features --locked
node scripts/integration-smoke.mjs

cd indigo-ui
npm run typecheck
npm run build
```

The integration smoke test launches the real hub and node processes against local fixture backends; it validates managed process shutdown, replica failover, cancellation, model selection, tool passthrough, fragmented Unicode streaming, reasoning, and usage without downloading a model. CI runs portable backend checks on Linux and Windows, builds the UI, and tests the embedded CPU build. CUDA and RPC validation require the corresponding toolchain/hardware.

For an optional real-model/server test using binaries already installed on your machine:

```powershell
node scripts/runtime-smoke.mjs --model C:/Models/Qwen3.5-4B-Q8_0.gguf --llama-server llama-server
# Add a local RPC peer to exercise actual remote-device transport
node scripts/runtime-smoke.mjs --model C:/Models/Qwen3.5-4B-Q8_0.gguf --llama-server llama-server --rpc-server ggml-rpc-server --rpc-device Vulkan0
```

The upgrade was verified with the existing Qwen3.5-4B Q8_0 on CPU and CUDA (33/33 layers on the RTX 2070), and with real llama-server/RPC inference over loopback. Multi-device network performance still requires testing on your actual devices and interconnect.

The embedded runtime is pinned to `llama-cpp-2 = 0.1.159`, whose bundled llama.cpp includes Qwen3.5 architectures. The server path lets you upgrade llama.cpp independently of Indigo. If a future model reports an unknown architecture, update the engine and check that its GGUF architecture is supported; renaming a file cannot add support.

## Migration

Built-in agents are retained as legacy chat presets. Hub-side tools are disabled by default; `--enable-legacy-tools` restores the deprecated administration surface on a trusted host. The old MCP registration endpoint never implemented a real MCP transport and now returns an explicit error. Configure MCP servers in your external harness.

`--with-sidecar` now launches the first discovered local language model as an ordinary managed gRPC worker. Ephemeral per-node OpenAI proxy ports have been replaced by the stable hub `/v1` endpoint. CUDA is an explicit build feature. Existing downloaded GGUF files can stay where they are; add their directory with `--model-dir`.

Read the [system assessment and remaining limits](docs/ASSESSMENT.md) and [wire protocol](docs/PROTOCOL.md).
