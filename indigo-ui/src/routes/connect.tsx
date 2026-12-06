import { createSignal, For, Show } from "solid-js";
import { A } from "@solidjs/router";
import { ArrowUpRight, Cable, Network, TriangleAlert } from "lucide-solid";
import { settingsStore } from "~/lib/settingsStore";
import { hubRequest } from "~/lib/api";
import type { OpenAIModel } from "~/lib/types";
import CopyButton from "~/components/CopyButton";
import { useHubResource } from "~/lib/hubResource";

export default function Connect() {
  const [models] = useHubResource((hub, signal) =>
    hubRequest<{ data: OpenAIModel[] }>("/v1/models", { signal }, hub),
  );
  const [chosen, setChosen] = createSignal("");
  const model = () =>
    models()?.data.some((m) => m.id === chosen())
      ? chosen()
      : models()?.data[0]?.id || "YOUR_ONLINE_MODEL_ID";
  const base = () => `${settingsStore.activeHub}/v1`;
  const request = () =>
    JSON.stringify(
      {
        model: model(),
        messages: [{ role: "user", content: "Hello from my local models." }],
        stream: true,
      },
      null,
      2,
    );
  const python = () =>
    `from openai import OpenAI\n\nclient = OpenAI(\n    base_url=${JSON.stringify(base())},\n    api_key="local",\n)\n\nstream = client.chat.completions.create(\n    model=${JSON.stringify(model())},\n    messages=[{"role": "user", "content": "Hello!"}],\n    stream=True,\n)\nfor chunk in stream:\n    if chunk.choices:\n        print(chunk.choices[0].delta.content or "", end="")`;
  return (
    <main class="page">
      <header class="page-header">
        <div>
          <span class="eyebrow">Workspace / Integrations</span>
          <h1 style="margin-top: 9px">Connect your workflow</h1>
          <p>
            Use Indigo as the inference provider for your chat app, SDK, or
            agent harness.
          </p>
        </div>
        <A class="btn-secondary" href="/chat">
          Open playground <ArrowUpRight size={15} />
        </A>
      </header>
      <div class="connect-grid">
        <div class="stack">
          <section class="panel panel-pad">
            <div class="section-heading">
              <h2>OpenAI compatible API</h2>
              <Cable size={18} class="text-cyan-ng" />
            </div>
            <div class="form-stack">
              <div>
                <label class="label">Base URL</label>
                <div class="endpoint-value">
                  <code>{base()}</code>
                  <CopyButton text={base()} label="Copy base URL" />
                </div>
              </div>
              <div>
                <label class="label" for="client-model">
                  Model ID
                </label>
                <select
                  id="client-model"
                  class="input-field"
                  value={model()}
                  onChange={(e) => setChosen(e.currentTarget.value)}
                >
                  <Show when={!models()?.data.length}>
                    <option value="YOUR_ONLINE_MODEL_ID">
                      {models.loading
                        ? "Loading models…"
                        : "Launch a worker to get a model ID"}
                    </option>
                  </Show>
                  <For each={models()?.data.map((m) => m.id)}>
                    {(id) => <option value={id}>{id}</option>}
                  </For>
                </select>
                <p class="field-help">
                  Use the exact ID returned by <code>GET /v1/models</code>.
                </p>
              </div>
              <div class="field-pair">
                <div>
                  <label class="label">API key</label>
                  <div class="endpoint-value">
                    <code>local</code>
                    <CopyButton text="local" label="Copy placeholder API key" />
                  </div>
                </div>
                <div>
                  <label class="label">Chat endpoint</label>
                  <div class="endpoint-value">
                    <code>POST /v1/chat/completions</code>
                  </div>
                </div>
              </div>
            </div>
            <p class="help-text" style="margin-top: 17px">
              The local hub does not validate API keys. A placeholder satisfies
              clients that require one. Configure authentication at your reverse
              proxy if you expose the hub beyond a trusted network.
            </p>
          </section>
          <section class="panel panel-pad">
            <div class="section-heading">
              <h2>Python client</h2>
              <span class="status-badge neutral">Streaming</span>
            </div>
            <div class="code-panel">
              <CopyButton text={python()} label="Copy Python example" />
              <pre>{python()}</pre>
            </div>
            <p class="field-help">
              Install the OpenAI Python SDK in your client environment. Point
              clients at the hub that knows your workers.
            </p>
          </section>
          <section class="panel panel-pad">
            <h2>Request body</h2>
            <p class="help-text" style="margin: 10px 0 15px">
              Send this JSON to <code>{base()}/chat/completions</code> with{" "}
              <code>Content-Type: application/json</code>.
            </p>
            <div class="code-panel">
              <CopyButton text={request()} label="Copy request JSON" />
              <pre>{request()}</pre>
            </div>
          </section>
        </div>
        <div class="stack">
          <section class="panel panel-pad">
            <h2>Your harness, your tools</h2>
            <div class="integration-list">
              <div>
                <h3>Inference provider</h3>
                <p>
                  Select an OpenAI compatible provider in your client. Paste the
                  base URL, placeholder key, and online model ID.
                </p>
              </div>
              <div>
                <h3>Agent loops and tool execution</h3>
                <p>
                  Your external harness supplies tool schemas and executes
                  calls. Indigo routes inference to a worker; keep orchestration
                  in the client.
                </p>
              </div>
              <div>
                <h3>API scope</h3>
                <p>
                  Use Chat Completions for text and supported multimodal
                  messages. The Responses API and hosted OpenAI tools are
                  separate APIs.
                </p>
              </div>
            </div>
          </section>
          <section class="panel panel-pad">
            <div class="section-heading">
              <h2>Connect another device</h2>
              <Network size={17} class="text-cyan-ng" />
            </div>
            <p class="help-text">
              Start a node on the GPU device and register it with this hub.
              Replace the placeholders with reachable LAN addresses.
            </p>
            <div class="code-panel" style="margin-top: 16px">
              <CopyButton
                text={`indigo-node --hub-url http://HUB_LAN_IP:3002 --set-node-ip 0.0.0.0 --advertise-ip NODE_LAN_IP --model-file /path/to/model.gguf --gpu-layers 999`}
                label="Copy remote worker command"
              />
              <pre>
                {
                  "indigo-node \\\n  --hub-url http://HUB_LAN_IP:3002 \\\n  --set-node-ip 0.0.0.0 \\\n  --advertise-ip NODE_LAN_IP \\\n  --model-file /path/to/model.gguf \\\n  --gpu-layers 999"
                }
              </pre>
            </div>
            <p class="field-help">
              3001 is the client HTTP API; 3002 is hub gRPC registration. The
              hub must reach the node's gRPC port (50050 by default).
            </p>
          </section>
          <div class="notice" style="margin: 0">
            <TriangleAlert size={17} />
            <p>
              RPC peers share model execution across GPUs. Independent Indigo
              workers distribute whole requests. Configure RPC peers when
              launching with upstream llama-server.
            </p>
          </div>
        </div>
      </div>
    </main>
  );
}
