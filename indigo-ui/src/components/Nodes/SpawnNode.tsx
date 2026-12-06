import { createSignal, createEffect, For, Show } from "solid-js";
import { useSearchParams } from "@solidjs/router";
import { Check, Play, TriangleAlert } from "lucide-solid";
import { settingsStore } from "~/lib/settingsStore";
import { errorMessage, hubRequest } from "~/lib/api";
import type { ModelInfo, NodeInfo } from "~/lib/types";

type Source = "local" | "download" | "server";
export default function SpawnNode(props: {
  models: () => ModelInfo[];
  nodes: () => NodeInfo[];
  modelsLoading?: boolean;
  modelsError?: string;
  onSpawned: () => void;
}) {
  const [query] = useSearchParams();
  const [source, setSource] = createSignal<Source>("local");
  const [runtime, setRuntime] = createSignal("embedded");
  const [port, setPort] = createSignal(50052);
  const [model, setModel] = createSignal("");
  const [repo, setRepo] = createSignal("");
  const [projector, setProjector] = createSignal("");
  const [gpuLayers, setGpuLayers] = createSignal(999);
  const [context, setContext] = createSignal(8192);
  const [serverUrl, setServerUrl] = createSignal("");
  const [serverModel, setServerModel] = createSignal("");
  const [serverPath, setServerPath] = createSignal("");
  const [rpcServers, setRpcServers] = createSignal("");
  const [modelName, setModelName] = createSignal("");
  const [spawning, setSpawning] = createSignal(false);
  const [error, setError] = createSignal("");
  const [success, setSuccess] = createSignal("");
  createEffect(() => {
    if (typeof query.model === "string") setModel(query.model);
    if (query.source === "download" || query.source === "server")
      setSource(query.source);
  });
  const files = () =>
    props
      .models()
      .filter(
        (m) =>
          m.source !== "node" && !(m.is_projector ?? /mmproj/i.test(m.file)),
      );
  const switchSource = (value: Source) => {
    setSource(value);
    setModel("");
    setProjector("");
    setError("");
    setSuccess("");
  };
  const launch = async (event: Event) => {
    event.preventDefault();
    setError("");
    setSuccess("");
    if (!Number.isInteger(port()) || port() < 1024 || port() > 65435) {
      setError(
        "Use a worker port between 1024 and 65435, leaving room for its HTTP port.",
      );
      return;
    }
    if (
      props
        .nodes()
        .some((n) => n.port === port() && n.is_local && n.status !== "Failed")
    ) {
      setError(
        "That port is already used by a local worker. Choose another port.",
      );
      return;
    }
    const body: Record<string, string | number> = {
      port: port(),
      gpu_layers: gpuLayers(),
      n_ctx: context(),
    };
    if (modelName().trim()) body.model_name = modelName().trim();
    if (source() === "server") {
      try {
        const url = new URL(serverUrl());
        if (
          !["http:", "https:"].includes(url.protocol) ||
          url.username ||
          url.password
        )
          throw new Error();
      } catch {
        setError(
          "Enter an HTTP or HTTPS OpenAI compatible server URL without embedded credentials.",
        );
        return;
      }
      body.backend_url = serverUrl().trim().replace(/\/+$/, "");
      body.backend_model = serverModel().trim();
    } else {
      if (!model().trim().toLowerCase().endsWith(".gguf")) {
        setError("Select or enter a GGUF model filename.");
        return;
      }
      body.model_file = model().trim();
      if (source() === "download") body.model_repo = repo().trim();
      if (runtime() === "llama-server") {
        if (!serverPath().trim()) {
          setError(
            "Enter the absolute path to the llama-server executable on this hub.",
          );
          return;
        }
        body.llama_server = serverPath().trim();
        if (projector()) body.mmproj_file = projector();
        if (rpcServers().trim()) body.rpc_servers = rpcServers().trim();
      }
    }
    setSpawning(true);
    try {
      await hubRequest("/nodes", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      setSuccess(
        "Worker launch requested. Follow its startup status in the worker list.",
      );
      setPort((value) => Math.min(value + 1, 65435));
      props.onSpawned();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setSpawning(false);
    }
  };
  return (
    <section class="panel spawn-panel">
      <div class="section-heading">
        <h2>Launch a worker</h2>
        <Play size={16} class="text-cyan-ng" />
      </div>
      <p class="help-text" style="margin-bottom: 19px">
        Runs on{" "}
        <strong style="color: #d2d7e6">
          {settingsStore.activeHub.replace(/^https?:\/\//, "")}
        </strong>
      </p>
      <div
        class="segmented"
        role="group"
        aria-label="Model source"
        style="margin-bottom: 20px"
      >
        <For each={["local", "download", "server"] as const}>
          {(value) => (
            <button
              type="button"
              aria-pressed={source() === value}
              disabled={spawning()}
              onClick={() => switchSource(value)}
            >
              {value === "local"
                ? "Local file"
                : value === "download"
                  ? "Download"
                  : "Attach server"}
            </button>
          )}
        </For>
      </div>
      <form class="form-stack" onSubmit={launch}>
        <fieldset
          disabled={spawning()}
          class="form-stack"
          style="border: 0; padding: 0; margin: 0; min-width: 0"
        >
          <Show when={source() !== "server"}>
            <Show when={source() === "download"}>
              <div>
                <label class="label" for="model-repo">
                  Hugging Face repository
                </label>
                <input
                  id="model-repo"
                  class="input-field"
                  required
                  value={repo()}
                  placeholder="owner/model-GGUF"
                  pattern="[^\s/]+/[^\s]+"
                  onInput={(e) => setRepo(e.currentTarget.value)}
                />
              </div>
            </Show>
            <div>
              <label class="label" for="model-file">
                {source() === "local"
                  ? "Model file on this hub"
                  : "GGUF filename"}
              </label>
              <Show
                when={source() === "local"}
                fallback={
                  <input
                    id="model-file"
                    class="input-field"
                    required
                    value={model()}
                    placeholder="model-Q4_K_M.gguf"
                    onInput={(e) => setModel(e.currentTarget.value)}
                  />
                }
              >
                <select
                  id="model-file"
                  class="input-field"
                  required
                  disabled={props.modelsLoading}
                  value={model()}
                  onChange={(e) => setModel(e.currentTarget.value)}
                >
                  <option value="">
                    {props.modelsLoading
                      ? "Loading files…"
                      : "Select a GGUF model"}
                  </option>
                  <For each={files().map((file) => file.file)}>
                    {(file) => (
                      <option value={file}>
                        {files().find((model) => model.file === file)?.name ||
                          file}
                      </option>
                    )}
                  </For>
                </select>
                <Show when={props.modelsError}>
                  <p class="error-text" style="margin-top: 8px">
                    {props.modelsError}
                  </p>
                </Show>
                <Show when={!props.modelsLoading && !files().length}>
                  <p class="field-help">
                    No local models found. Choose Download or place GGUF files
                    in the hub's model directory.
                  </p>
                </Show>
              </Show>
            </div>
            <div>
              <label class="label" for="worker-runtime">
                Inference runtime
              </label>
              <select
                id="worker-runtime"
                class="input-field"
                value={runtime()}
                onChange={(e) => setRuntime(e.currentTarget.value)}
              >
                <option value="embedded">Built-in llama.cpp</option>
                <option value="llama-server">Upstream llama-server</option>
              </select>
              <p class="field-help">
                Use a current llama-server build for the newest architectures or
                network GPU sharing.
              </p>
            </div>
            <Show when={runtime() === "llama-server"}>
              <div>
                <label class="label" for="server-path">
                  llama-server executable
                </label>
                <input
                  id="server-path"
                  class="input-field"
                  required
                  value={serverPath()}
                  placeholder="C:\llama.cpp\llama-server.exe"
                  onInput={(e) => setServerPath(e.currentTarget.value)}
                />
                <p class="field-help">
                  Absolute path on the hub device, built with the GPU backend
                  you need.
                </p>
              </div>
              <div>
                <label class="label" for="rpc-servers">
                  RPC peers <span class="help-text">optional</span>
                </label>
                <input
                  id="rpc-servers"
                  class="input-field"
                  value={rpcServers()}
                  placeholder="192.168.1.20:50053,192.168.1.21:50053"
                  onInput={(e) => setRpcServers(e.currentTarget.value)}
                />
                <p class="field-help">
                  Start llama.cpp rpc-server on each trusted peer. The model is
                  split by llama-server across these devices.
                </p>
              </div>
            </Show>
          </Show>
          <Show when={source() === "server"}>
            <div>
              <label class="label" for="backend-url">
                Server base URL
              </label>
              <input
                id="backend-url"
                type="url"
                required
                class="input-field"
                placeholder="http://127.0.0.1:8080/v1"
                value={serverUrl()}
                onInput={(e) => setServerUrl(e.currentTarget.value)}
              />
              <p class="field-help">
                OpenAI compatible llama-server, Ollama, or another server
                reachable from the hub's worker process.
              </p>
            </div>
            <div>
              <label class="label" for="backend-model">
                Server model ID
              </label>
              <input
                id="backend-model"
                required
                class="input-field"
                placeholder="Model ID from the server's /v1/models"
                value={serverModel()}
                onInput={(e) => setServerModel(e.currentTarget.value)}
              />
            </div>
          </Show>
          <div class="field-pair">
            <div>
              <label class="label" for="worker-port">
                Worker port
              </label>
              <input
                id="worker-port"
                class="input-field"
                type="number"
                min="1024"
                max="65435"
                step="1"
                required
                value={port()}
                onInput={(e) => setPort(e.currentTarget.valueAsNumber)}
              />
            </div>
            <Show when={source() !== "server"}>
              <div>
                <label class="label" for="gpu-layers">
                  GPU offload
                </label>
                <select
                  id="gpu-layers"
                  class="input-field"
                  value={gpuLayers()}
                  onChange={(e) => setGpuLayers(Number(e.currentTarget.value))}
                >
                  <option value="999">All layers</option>
                  <option value="32">32 layers</option>
                  <option value="16">16 layers</option>
                  <option value="0">CPU only</option>
                </select>
              </div>
            </Show>
          </div>
          <details class="advanced">
            <summary>Advanced options</summary>
            <div class="form-stack">
              <div>
                <label class="label" for="public-model-name">
                  Public model name <span class="help-text">optional</span>
                </label>
                <input
                  id="public-model-name"
                  class="input-field"
                  value={modelName()}
                  placeholder="Use the same name for replicas"
                  onInput={(e) => setModelName(e.currentTarget.value)}
                />
                <p class="field-help">
                  Give replicas the same serving identity to distribute requests
                  between them.
                </p>
              </div>
              <Show when={source() !== "server"}>
                <div>
                  <label class="label" for="context-size">
                    Context window (tokens)
                  </label>
                  <input
                    id="context-size"
                    class="input-field"
                    type="number"
                    min="512"
                    max="1048576"
                    step="1"
                    value={context()}
                    required
                    onInput={(e) => setContext(e.currentTarget.valueAsNumber)}
                  />
                  <p class="field-help">
                    Larger context windows use more memory. Stay within the
                    model's trained context.
                  </p>
                </div>
                <Show
                  when={source() === "local" && runtime() === "llama-server"}
                >
                  <div>
                    <label class="label" for="projector-file">
                      Vision projector <span class="help-text">optional</span>
                    </label>
                    <select
                      id="projector-file"
                      class="input-field"
                      value={projector()}
                      onChange={(e) => setProjector(e.currentTarget.value)}
                    >
                      <option value="">Text only / no projector</option>
                      <For
                        each={props
                          .models()
                          .filter(
                            (m) =>
                              m.source !== "node" &&
                              (m.is_projector ?? /mmproj/i.test(m.file)),
                          )
                          .map((m) => m.file)}
                      >
                        {(file) => (
                          <option value={file}>
                            {props.models().find((model) => model.file === file)
                              ?.name || file}
                          </option>
                        )}
                      </For>
                    </select>
                    <p class="field-help">
                      Choose the matching projector explicitly. Support depends
                      on the runtime and model.
                    </p>
                  </div>
                </Show>
              </Show>
            </div>
          </details>
        </fieldset>
        <Show when={error()}>
          <div class="notice error" role="alert" style="margin: 0">
            <TriangleAlert size={16} />
            <p>{error()}</p>
          </div>
        </Show>
        <Show when={success()}>
          <div class="notice success" role="status" style="margin: 0">
            <Check size={16} />
            <p>{success()}</p>
          </div>
        </Show>
        <button
          class="btn-primary"
          type="submit"
          disabled={spawning()}
          style="width: 100%"
        >
          <Show when={spawning()} fallback={<Play size={15} />}>
            <span class="spinner" />
          </Show>
          {spawning()
            ? "Requesting launch…"
            : source() === "server"
              ? "Attach inference server"
              : "Launch worker"}
        </button>
      </form>
    </section>
  );
}
