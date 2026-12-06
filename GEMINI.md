# Indigo project context

Indigo is a Rust hub/worker system with a static SolidJS/Router/Vite UI for local and trusted-network inference. Read `README.md`, `docs/ARCHITECTURE.md`, `docs/PROTOCOL.md`, and `docs/NODE_RUNTIME.md` for current behavior and commands.

The hub (`indigo-core/crates/indigo-hub`) owns worker processes, tracks readiness, routes strictly by serving model, and exposes OpenAI Chat Completions/Models on HTTP 3001 plus gRPC registration on 3002. Both default to loopback. `cluster.rs` owns process lifecycle and bounded model inventory. `openai_gateway.rs` owns protocol validation/passthrough. Legacy tools are disabled by default.

The worker (`indigo-core/crates/indigo-node`) supports embedded llama.cpp text inference, managed llama-server with optional RPC GPU peers, and existing OpenAI-compatible backends. It uses a pinned llama-cpp-2 dependency, not Candle. Accelerator features are optional and must be selected explicitly. A proxy-only build skips C++/CUDA compilation.

Common messages and protobuf source live in `indigo-common` and `indigo-core/proto/inference.proto`. Rebuild hub/workers together after changing the wire contract.

The UI (`indigo-ui`) uses SolidJS/TypeScript/Vinxi. Primary workflows are Overview, Nodes, Models, Playground, and Connect. Display actual API state, sanitize generated Markdown, preserve request cancellation, and avoid fabricated device/load telemetry.

Agent harnesses own tools and MCP connections. Indigo transports native tool calls without executing them. Network GPU tensor sharing is explicitly delegated to upstream llama-server RPC; Indigo gRPC distributes separate requests among worker replicas. Node registration validates protocol version 2. Authentication/TLS, automatic RPC peer deployment, Responses API, and persistent cluster state are not implemented.

Verification: `cargo fmt`, portable `cargo test --workspace --no-default-features --locked`, `cargo clippy`, `node scripts/integration-smoke.mjs`, and UI `npm run typecheck`/`npm run build`. Native accelerator/model testing requires the corresponding toolchain/hardware and is separate from portable CI.
