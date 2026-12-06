# Node runtime

Indigo nodes provide inference capacity to a hub. Your editor, SDK, agent harness, or chat client connects to the hub's `/v1/chat/completions` endpoint and owns its tools and conversations. Nodes no longer advertise remote shell or file tools. The legacy tool and MCP execution RPCs return `UNIMPLEMENTED`.

## Choose a backend

| Backend | Build | Best use | Limits |
| --- | --- | --- | --- |
| Embedded llama.cpp | `cargo build -p indigo-node --release` | A local text GGUF with minimal moving parts | One persistent context; native metadata template renderer; text only |
| Managed llama-server | `cargo build -p indigo-node --release --no-default-features` | Current models, Jinja templates, tools, vision, continuous batching, and RPC GPUs | Requires a separately installed upstream binary |
| Existing OpenAI-compatible engine | Same proxy-only build | Existing llama-server, vLLM, LM Studio, or another engine | Engine must expose `/v1/models` and `/v1/chat/completions` |

Run Cargo commands from `indigo-core`. GPU builds of the embedded backend use an explicit feature: `--features cuda`, `--features vulkan`, or `--features metal`. The default is CPU, so CUDA is no longer a requirement for every device. Building the native backend still needs a C/C++ toolchain, CMake, and libclang. On Windows, `LIBCLANG_PATH` can point to `C:\Program Files\LLVM\bin`.

The embedded wrapper and native snapshot are pinned to `llama-cpp-2 = 0.1.159`. The previous lockfile used `0.1.130`, despite the older manifest range `0.1.34`. The new snapshot contains the `qwen35` and `qwen35moe` implementations. Updating a model filename cannot fix an architecture missing from the compiled library; rebuild the node, or switch to a current managed llama-server. There is no automatic download of an old default Phi model.

### CUDA build time and compiler setup

Targeting the architectures you deploy to avoids compiling every supported CUDA architecture. For example, the RTX 2070 has compute capability 7.5, so a local build can use:

```powershell
if ($env:CUDAFE_FLAGS -eq "-allow-unsupported-compiler") {
    Remove-Item Env:CUDAFE_FLAGS
}
$env:CMAKE_CUDA_ARCHITECTURES = "75"
cargo build -p indigo-node --release --features cuda --locked
```

Choose the value for your hardware from [NVIDIA's GPU capability table](https://developer.nvidia.com/cuda/gpus). A binary targeted to one architecture is not a portable build for every GPU. Leave this variable unset for the upstream default architecture set, or specify the architectures required by your deployment.

Use a C++ compiler supported by your CUDA toolkit. During local validation, an inherited `CUDAFE_FLAGS=-allow-unsupported-compiler` prevented even CUDA compiler identification: that is an `nvcc` option, not a CUDA frontend option. Clearing that incorrect variable for the build process fixed configuration; no unsupported-compiler override was needed with the installed CUDA 12.8 and MSVC 19.44. See [NVIDIA's compiler option documentation](https://docs.nvidia.com/cuda/cuda-compiler-driver-nvcc/index.html) when configuring compiler flags.

The conditional in the build example clears only that exact incorrect value in the current PowerShell process. It does not modify persistent user or system environment settings.

A failed native configuration can leave an incomplete CMake cache. If retrying reports a missing `build.ninja`, use a fresh Cargo target directory, for example `--target-dir target/cuda-retry`.

## Embedded GGUF

```powershell
.\target\release\indigo-node.exe `
  --model-file "C:\Models\Qwen3.5-4B-Q4_K_M.gguf" `
  --node-id workstation-1 --gpu-layers 0 --n-ctx 8192
```

For Hugging Face downloads, specify the repository and exact GGUF filename:

```powershell
.\target\release\indigo-node.exe `
  --model-repo unsloth/Qwen3.5-4B-GGUF `
  --model-file Qwen3.5-4B-Q4_K_M.gguf `
  --model-cache "C:\Models\huggingface" --node-id workstation-1
```

Downloads use the Hugging Face cache and `HF_TOKEN` where configured by the client library. The node loads local files directly when `--model-repo` is absent. When an HF filename is the first split GGUF shard (`-00001-of-000NN.gguf`), it downloads all shards before loading. Local split files must already be adjacent.

Embedded inference reads the GGUF's chat template, tokenizer defaults, and end-of-generation tokens. It does not guess a template from a filename or override the model's RoPE settings. Temperature zero uses greedy sampling. `top_p` and `seed` are honored. Stop strings work across token/UTF-8 boundaries and are excluded from output. Requests longer than the context fail; output is limited by both `max_tokens` and the remaining context. The response reports `finish_reason: "length"` on token/context exhaustion, and `"stop"` on an end-of-generation token or matched stop string. Local model IDs default to the GGUF basename so replicas on different devices share an ID; HF model IDs default to `repo/filename`. Override either with `--model-name`.

The native template renderer cannot render every modern Jinja template. Unsupported templates, tool history, vision parts, tools, structured output, multiple completions, and unsupported inference controls return actionable errors. Use a server backend for those capabilities. Embedded contexts clear state between requests and reuse their GPU allocations.

## Managed llama-server

Install a recent binary for your hardware from the [official llama.cpp releases](https://github.com/ggml-org/llama.cpp/releases), or build from its [official build instructions](https://github.com/ggml-org/llama.cpp/blob/master/docs/build.md). Configure the binary path in the hub's node launcher or run:

```powershell
.\target\release\indigo-node.exe `
  --llama-server "C:\llama.cpp\llama-server.exe" `
  --model-file "C:\Models\Qwen3.5-4B-Q4_K_M.gguf" `
  --backend-model qwen3.5-4b --node-id workstation-1 `
  --n-ctx 8192 --gpu-layers 99 --max-concurrent 2
```

The node starts the executable directly with a loopback bind, `--jinja`, the requested context/batch/GPU/parallel settings, and an optional alias. `--model-repo` maps to upstream `--hf-repo`; `--model-file` maps to `--hf-file` for HF models or `--model` for local files. Upstream handles model download and split files in this mode. `--mmproj PATH` passes a multimodal projector to the server. Send images as OpenAI content parts, not as legacy binary image data.

The node waits for `/health` before serving or registering, fails with the backend exit status if loading fails, and stops if the child exits later. Logs go to stderr. `--startup-timeout` defaults to 600 seconds. `--backend-port` defaults to node gRPC port plus 200. Ctrl+C and Unix SIGTERM stop the backend; the hub terminates the entire owned process tree on Windows. Forced termination by an unrelated supervisor must also manage descendants.

## Connect an existing engine

```powershell
.\target\release\indigo-node.exe `
  --backend-url http://127.0.0.1:8080/v1 `
  --backend-model qwen3.5-4b --node-id workstation-1 `
  --max-concurrent 4
```

`--backend-url` accepts an HTTP(S) API base with or without `/v1`. URLs cannot contain credentials, query strings, or fragments. If `--backend-model` is omitted, the first ID from `/v1/models` is selected. Set `INDIGO_BACKEND_API_KEY` for a bearer token; it is not printed or sent to clients. `--model-name` can advertise a separate public alias to the hub. The gateway routes by that alias; the node uses the upstream model ID in the forwarded request.

Native chat request JSON and completion JSON pass through the node intact, including tool calls, tool results, reasoning, usage, multimodal content, and engine extension parameters. Streaming chunks retain their native JSON; SSE parsing tolerates arbitrary HTTP/UTF-8 splits and CRLF. A disconnected consumer cancels the upstream request. Truncated or malformed upstream responses become errors, and errors do not receive a subsequent success terminal message.

## Pooling requests and sharing one model across network GPUs

Registering several Indigo nodes pools request capacity. Each node runs a complete model independently, and the hub selects a healthy node serving the requested model. This improves aggregate throughput but does not combine VRAM for a single inference.

To share model weights/KV state across devices, use the upstream RPC backend. Build **both** the managed llama-server and each GPU peer from a compatible llama.cpp revision with `-DGGML_RPC=ON` and the hardware backend you need. For CUDA:

```powershell
cmake -S . -B build-rpc -DGGML_RPC=ON -DGGML_CUDA=ON
cmake --build build-rpc --config Release
```

On each GPU peer, expose its accelerator through `ggml-rpc-server` (older upstream releases name it `rpc-server`):

```powershell
.\build-rpc\bin\Release\ggml-rpc-server.exe --host 192.168.1.21 --port 50052 --device CUDA0
```

The binary's `--help` documents flags for your installed revision. Point a managed Indigo node at those peers:

```powershell
.\target\release\indigo-node.exe `
  --llama-server "C:\llama.cpp\llama-server.exe" `
  --model-file "C:\Models\Qwen3.5-4B-Q4_K_M.gguf" `
  --rpc-servers 192.168.1.21:50052,192.168.1.22:50052 `
  --backend-model qwen3.5-4b --gpu-layers 99 --node-id shared-gpu-node
```

Upstream distributes model weights and KV across local/remote devices in proportion to available memory. For custom `--tensor-split` settings or other upstream options, launch llama-server independently and connect with `--backend-url`. Latency and throughput depend on network bandwidth and the model architecture. Indigo does not claim a GPU speedup merely because several devices are present.

The upstream RPC backend is currently experimental and unauthenticated. Keep it on a trusted private network and firewall its port; do not expose it to the internet. GPU peers are separately operated processes, and this version of Indigo does not remotely install or launch them. See the [official RPC documentation](https://github.com/ggml-org/llama.cpp/blob/master/tools/rpc/README.md) and [server options](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md).

## Networking and lifecycle

The node defaults to gRPC `127.0.0.1:50050`, health HTTP `127.0.0.1:50150`, and hub gRPC `http://127.0.0.1:3002`. Use `--hub-url` for a custom hub port. `--set-hub-ip` is retained for existing launch scripts. Health ports are configurable with `--http-port`; all automatic port additions are checked for overflow.

```powershell
.\target\release\indigo-node.exe `
  --backend-url http://127.0.0.1:8080 `
  --hub-url http://192.168.1.10:3002 `
  --set-node-ip 0.0.0.0 --advertise-ip 192.168.1.21 `
  --port 50050 --http-port 50150 --node-id gpu-21
```

Wildcard binds require an explicit reachable advertised address. IPv6 authorities are bracketed correctly. Bind the hub to its LAN address when nodes live on other devices. These listeners currently assume a trusted network; use a protected network/tunnel for remote access.

Both node transports bind before registration. Nodes register with protocol version 2, their backend, and their runtime version; rebuild older workers when upgrading the hub. A heartbeat re-registers every 15 seconds with finite connect/request timeouts; an unavailable backend skips heartbeats. `/health` reports liveness, backend type, model, admission capacity, and active requests. `/ready` and gRPC `Ping` probe inference readiness. Admission is bounded; excess requests return gRPC `RESOURCE_EXHAUSTED` for the hub/client to retry or route elsewhere.

Legacy `--stdio` supports four-byte big-endian lengths followed by protobuf messages. Frames are limited to 16 MiB, stdout is reserved for protobuf, and an error terminal is never followed by success. gRPC frames permit 64 MiB of encoding overhead; inference payload content is limited to 16 MiB, upstream JSON responses to 16 MiB, and individual SSE events to 4 MiB. Backend connect timeout is 10 seconds, stream read timeout is 120 seconds, and readiness probes have a 3 second budget.

## Validation

```powershell
cargo test -p indigo-node --no-default-features --locked
cargo test -p indigo-node --locked
```

Proxy tests exercise wire boundaries, native tool/reasoning/usage preservation, upstream error propagation, admission, and CLI/network validation. Native tests exercise UTF-8/stop handling and explicit capability rejection. Real CUDA offload and RPC tensor sharing require hardware/backend integration tests; a passing Rust build alone does not prove them.

The ignored native smoke test can load an actual GGUF and generate two greedy responses, verifying that the model architecture is supported and context reuse does not leak conversation history:

```powershell
$env:INDIGO_TEST_MODEL = "C:\Models\Qwen3.5-4B-Q8_0.gguf"
cargo test -p indigo-node --locked native_model_smoke -- --ignored --nocapture
```

To exercise an accelerated build, also set `INDIGO_TEST_GPU_LAYERS` and enable its hardware feature. For example, after configuring the CUDA compiler above:

```powershell
$env:INDIGO_TEST_GPU_LAYERS = "99"
cargo test -p indigo-node --features cuda --locked native_model_smoke -- --ignored --nocapture
```

The test defaults to zero GPU layers when that variable is absent. Backend logs show the number of layers actually offloaded; the requested layer count alone is not evidence of GPU execution.

During this upgrade, the existing local 4.17 GiB Qwen3.5-4B Q8_0 model passed the native smoke with both CPU inference and CUDA inference, using a 512-token context and 8-token output per request. Both loaded the `qwen35` architecture and returned the same output twice after resetting context. The CUDA build passed all 14 tests including that smoke on an RTX 2070 with Max-Q Design (8 GiB), using CUDA 12.8 and compute capability 7.5. Runtime logs showed **33/33 layers offloaded**, a 4264.29 MiB CUDA model buffer, CUDA KV/recurrent buffers, and CUDA graph computation. This directly verifies that the reported unknown-architecture failure is fixed for this GGUF and that GPU inference works.

The real CUDA node executable also loaded the same model with its default 8192-token context and 512-token batch. Its `/ready` and `/health` endpoints reported ready inference, the correct model, and capacity one. GPU memory returned to the desktop baseline after the owned node process stopped. These are startup, correctness, and lifecycle checks; they are not comparative throughput benchmarks.

The managed path passed a separate real-model test using installed llama-server revision 9860 (`fdb1db877`) and a `ggml-rpc-server` peer on the RTX GPU's Vulkan backend. Ordinary and streamed completions returned `OK`, `finish_reason: stop`, and token usage. The peer logged remote buffer allocations and graph computation, and the test verified that stopping the managed node terminated its actual llama-server descendant. This exercised one physical host and one selected GPU over loopback TCP. Multi-host scaling, network throughput, and splitting across multiple physical GPUs remain unverified.

To repeat the managed/RPC test with your installed binaries and local GGUF, run from the repository root:

```powershell
node scripts/runtime-smoke.mjs `
  --model "C:\Models\Qwen3.5-4B-Q8_0.gguf" `
  --llama-server "C:\llama.cpp\llama-server.exe" `
  --rpc-server "C:\llama.cpp\ggml-rpc-server.exe" `
  --rpc-device CUDA0 --report "indigo-core\target\runtime-proof.json"
```

Choose `--rpc-device` from your peer's `--help` output (`Vulkan0` was used for the installed local build). The script confines the peer to loopback and restricts the managed server to the discovered RPC device, so a single physical GPU is not counted twice as local and remote capacity. It leaves a JSON evidence report and stops its owned processes.
