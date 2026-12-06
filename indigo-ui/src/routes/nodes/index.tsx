import {
  createSignal,
  onCleanup,
  onMount,
  Show,
} from "solid-js";
import { A } from "@solidjs/router";
import { ArrowUpRight, RefreshCw, TriangleAlert } from "lucide-solid";
import { settingsStore } from "~/lib/settingsStore";
import { errorMessage, hubRequest } from "~/lib/api";
import type { NodeInfo, ModelInfo } from "~/lib/types";
import NodeGrid from "~/components/Nodes/NodeGrid";
import SpawnNode from "~/components/Nodes/SpawnNode";
import { useHubResource } from "~/lib/hubResource";

export default function NodesDashboard() {
  const [nodes, { refetch: refreshNodes }] = useHubResource(
    (hub, signal) => hubRequest<NodeInfo[]>("/nodes", { signal }, hub),
  );
  const [models, { refetch: refreshModels }] = useHubResource(
    (hub, signal) => hubRequest<ModelInfo[]>("/models", { signal }, hub),
  );
  const [filter, setFilter] = createSignal("all");
  const refresh = () => {
    void refreshNodes();
    void refreshModels();
  };
  onMount(() => {
    const timer = setInterval(() => {
      if (!document.hidden && !nodes.loading) void refreshNodes();
    }, 5000);
    onCleanup(() => clearInterval(timer));
  });
  return (
    <main class="page">
      <header class="page-header">
        <div>
          <span class="eyebrow">Workspace / Compute</span>
          <h1 style="margin-top: 9px">Compute nodes</h1>
          <p>
            Launch workers on the selected hub and manage inference across your
            network.
          </p>
        </div>
        <div class="header-actions">
          <A class="btn-secondary" href="/connect">
            Remote setup <ArrowUpRight size={14} />
          </A>
          <button
            class="btn-secondary"
            disabled={nodes.loading}
            onClick={refresh}
          >
            <RefreshCw size={14} />
            Refresh
          </button>
        </div>
      </header>
      <Show when={nodes.error}>
        <div class="notice error" role="alert">
          <TriangleAlert size={17} />
          <p>
            Could not load workers from {settingsStore.activeHub}.{" "}
            {errorMessage(nodes.error)}
          </p>
          <button class="btn-secondary" onClick={refresh}>
            Retry
          </button>
        </div>
      </Show>
      <div class="compute-layout">
        <section>
          <div class="section-heading">
            <h2>
              Registered workers{" "}
              <span class="help-text">({nodes()?.length || 0})</span>
            </h2>
            <select
              class="input-field"
              style="width: 145px; font-size: 12px"
              aria-label="Filter nodes"
              value={filter()}
              onChange={(e) => setFilter(e.currentTarget.value)}
            >
              <option value="all">All workers</option>
              <option value="Online">Online</option>
              <option value="Starting">Starting</option>
              <option value="Failed">Failed / offline</option>
            </select>
          </div>
          <NodeGrid
            nodes={(nodes() || []).filter(
              (n) =>
                filter() === "all" ||
                (filter() === "Failed"
                  ? !["Online", "Starting"].includes(n.status)
                  : n.status === filter()),
            )}
            loading={nodes.loading}
            error={!!nodes.error}
            onChanged={refresh}
            filtered={filter() !== "all"}
          />
          <div class="notice" style="margin-top: 20px; margin-bottom: 0">
            <TriangleAlert size={16} />
            <p>
              Multiple workers distribute complete requests. To share one model
              across network GPUs, use the llama-server runtime with RPC peers.
            </p>
          </div>
        </section>
        <SpawnNode
          models={() => models() || []}
          modelsLoading={models.loading}
          modelsError={models.error ? errorMessage(models.error) : undefined}
          nodes={() => nodes() || []}
          onSpawned={refresh}
        />
      </div>
    </main>
  );
}
