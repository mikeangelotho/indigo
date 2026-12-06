# Indigo inference workspace

A responsive SolidJS + Solid Router control panel, built with Vite and Tailwind CSS. It is a static browser application: hub selection and playground history stay in the browser, and all requests go to the selected Indigo hub. There is no UI server rendering or agent execution layer.

## Run

Requires Node.js 22.12 or later. Start the hub separately (HTTP on port 3001 by default).

```sh
npm ci
npm run dev
```

Open http://localhost:3000. The hub picker lets you add and select other hub addresses. To intentionally serve the UI on your LAN, use `npm run dev -- --host 0.0.0.0`; keep it on a trusted network. Hub process management and RPC peers are not public internet services.

## Verify and build

```sh
npm test
npm run build
npm run preview
```

`build` runs strict application type checking and emits static assets in `dist/`. `npm start` is an alias for the local production preview. A production static server must serve `index.html` for application routes such as `/nodes`, `/models`, `/chat`, and `/connect`.

## Workflows

- **Overview:** real counts from registered nodes and the model inventory. No fabricated GPU, memory, throughput, or uptime metrics.
- **Compute nodes:** launch a local GGUF, download a Hugging Face GGUF, manage an upstream llama-server with optional RPC peers, or attach an existing OpenAI compatible inference server. Workers spawn on the active hub's device. Startup failures are shown beside the worker.
- **Model library:** separates files on the hub from models reported by workers. Projector files are selected explicitly in advanced launch options.
- **Playground:** sends the selected model ID to `POST /v1/chat/completions`, reads fragmented SSE streams, preserves partial output, supports cancellation, and saves up to 100 messages per hub/model in browser storage. Editing a user message truncates later messages before regeneration. Model Markdown is sanitized; embedded HTML images are blocked to prevent tracking requests.
- **Connect:** provides the base URL, serving model IDs, client examples, and a remote worker registration command. Your external harness owns tool execution and agent loops. Legacy agent/tool URLs show migration guidance.

Independent workers distribute whole requests. Splitting one model across network GPUs requires an upstream llama-server built with RPC support and running RPC servers on the GPU peers. Large context windows consume more GPU memory. Current model support depends on the selected runtime's architecture support, not just the GGUF filename.

The local API does not enforce an API key. A placeholder key is shown for clients that require one. Put authentication and TLS at a reverse proxy before exposing a hub outside a trusted network.
