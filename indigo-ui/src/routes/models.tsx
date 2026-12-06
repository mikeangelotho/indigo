import { createSignal, For, Show } from "solid-js";
import { A } from "@solidjs/router";
import { Box, Download, Play, RefreshCw, TriangleAlert } from "lucide-solid";
import { settingsStore } from "~/lib/settingsStore";
import { errorMessage, hubRequest } from "~/lib/api";
import type { ModelInfo } from "~/lib/types";
import { useHubResource } from "~/lib/hubResource";

const formatSize = (bytes?: number) =>
  bytes
    ? bytes >= 1024 ** 3
      ? `${(bytes / 1024 ** 3).toFixed(1)} GB`
      : `${(bytes / 1024 ** 2).toFixed(0)} MB`
    : "—";
export default function Models() {
  const [models, { refetch }] = useHubResource((hub, signal) =>
    hubRequest<ModelInfo[]>("/models", { signal }, hub),
  );
  const [search, setSearch] = createSignal("");
  const visible = () =>
    (models() || []).filter((m) =>
      `${m.name} ${m.file}`.toLowerCase().includes(search().toLowerCase()),
    );
  return (
    <main class="page">
      <header class="page-header">
        <div>
          <span class="eyebrow">Workspace / Models</span>
          <h1 style="margin-top: 9px">Model library</h1>
          <p>Your hub's GGUF files and models reported by connected workers.</p>
        </div>
        <div class="header-actions">
          <button
            class="btn-secondary"
            disabled={models.loading}
            onClick={() => refetch()}
          >
            <RefreshCw size={14} />
            Refresh
          </button>
          <A href="/nodes?source=download" class="btn-primary">
            <Download size={15} />
            Download a model
          </A>
        </div>
      </header>
      <Show when={models.error}>
        <div class="notice error" role="alert">
          <TriangleAlert size={16} />
          <p>{errorMessage(models.error)}</p>
          <button class="btn-secondary" onClick={() => refetch()}>
            Retry
          </button>
        </div>
      </Show>
      <div class="filter-bar">
        <input
          class="input-field search-field"
          type="search"
          aria-label="Search model files"
          placeholder="Search models or filenames…"
          value={search()}
          onInput={(e) => setSearch(e.currentTarget.value)}
        />
        <span class="help-text">
          {models.loading
            ? "Refreshing library…"
            : `${visible().length} model files`}
        </span>
      </div>
      <Show when={models.loading && !models()}>
        <div class="panel empty-state" role="status">
          <span class="spinner" />
          Loading model library…
        </div>
      </Show>
      <Show when={!models.loading && !visible().length && !models.error}>
        <div class="panel empty-state">
          <span class="empty-icon">
            <Box size={24} />
          </span>
          <h2>
            {search() ? "No matching models" : "Make room for your first model"}
          </h2>
          <p>
            {search()
              ? "Try a different name or filename."
              : "Download a GGUF from Hugging Face when you launch a worker, or add a file to the hub's model directory."}
          </p>
          <Show when={!search()}>
            <A href="/nodes?source=download" class="btn-primary">
              <Download size={15} />
              Launch and download
            </A>
          </Show>
        </div>
      </Show>
      <Show when={visible().length}>
        <section class="panel model-table-wrap">
          <table class="model-table">
            <thead>
              <tr>
                <th scope="col">Model</th>
                <th scope="col">Source</th>
                <th scope="col">Size</th>
                <th scope="col">Action</th>
              </tr>
            </thead>
            <tbody>
              <For each={visible()}>
                {(model) => (
                  <tr>
                    <td>
                      <div class="model-name">{model.name}</div>
                      <div class="model-file mono">{model.file}</div>
                      <Show when={model.is_projector}>
                        <span
                          class="status-badge neutral"
                          style="margin-top: 8px"
                        >
                          Vision projector
                        </span>
                      </Show>
                    </td>
                    <td>
                      <span
                        class={`status-badge ${model.source === "node" ? "ready" : "neutral"}`}
                      >
                        {model.source === "node" ? "Worker" : "Hub file"}
                      </span>
                    </td>
                    <td style="white-space: nowrap">
                      {formatSize(model.size_bytes)}
                    </td>
                    <td class="action-cell">
                      <Show
                        when={model.source !== "node" && !model.is_projector}
                        fallback={
                          <span class="help-text">
                            {model.is_projector
                              ? "Select in worker options"
                              : model.node_id || "Remote worker"}
                          </span>
                        }
                      >
                        <A
                          class="btn-secondary"
                          href={`/nodes?model=${encodeURIComponent(model.file)}`}
                        >
                          <Play size={13} />
                          Launch
                        </A>
                      </Show>
                    </td>
                  </tr>
                )}
              </For>
            </tbody>
          </table>
        </section>
      </Show>
      <div class="notice" style="margin-top: 23px">
        <TriangleAlert size={16} />
        <p>
          A downloaded file becomes available for inference after a worker
          finishes loading it. If an architecture is newer than the built-in
          runtime, launch with an updated upstream llama-server.
        </p>
      </div>
    </main>
  );
}
