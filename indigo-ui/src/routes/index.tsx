import { For, Show, onMount, onCleanup } from "solid-js";
import { A } from "@solidjs/router";
import {
  ArrowRight,
  ArrowUpRight,
  Box,
  Cpu,
  Layers,
  Network,
  Plus,
  RefreshCw,
  Server,
  TriangleAlert,
} from "lucide-solid";
import { settingsStore } from "~/lib/settingsStore";
import { errorMessage, hubRequest } from "~/lib/api";
import type { NodeInfo, ModelInfo } from "~/lib/types";
import CopyButton from "~/components/CopyButton";
import { useHubResource } from "~/lib/hubResource";

export default function Home() {
  const [data, { refetch }] = useHubResource(
    async (hub, signal) => {
      const [nodes, models] = await Promise.all([
        hubRequest<NodeInfo[]>("/nodes", { signal }, hub),
        hubRequest<ModelInfo[]>("/models", { signal }, hub),
      ]);
      return { nodes, models };
    },
  );
  onMount(() => {
    const timer = setInterval(() => {
      if (!document.hidden && !data.loading) void refetch();
    }, 10000);
    onCleanup(() => clearInterval(timer));
  });
  const online = () => data()?.nodes.filter((n) => n.status === "Online") || [];
  const modelCount = () => new Set(online().map((n) => n.model_name)).size;
  const pending = () =>
    data()?.nodes.filter((n) => n.status === "Starting").length || 0;
  return (
    <main class="page">
      <header class="page-header">
        <div>
          <span class="eyebrow">Workspace / Overview</span>
          <h1 style="margin-top: 9px">Your inference, connected.</h1>
          <p>
            Manage the hardware behind your models and bring inference to the
            tools you use.
          </p>
        </div>
        <div class="header-actions">
          <button
            class="btn-secondary"
            disabled={data.loading}
            onClick={() => refetch()}
          >
            <RefreshCw size={14} />
            Refresh
          </button>
          <A href="/nodes" class="btn-primary">
            <Plus size={16} />
            Launch a node
          </A>
        </div>
      </header>
      <Show when={data.error}>
        <div class="notice error" role="alert">
          <TriangleAlert size={17} />
          <p>
            Could not reach {settingsStore.activeHub}.{" "}
            {errorMessage(data.error)}
          </p>
          <button class="btn-secondary" onClick={() => refetch()}>
            Retry
          </button>
        </div>
      </Show>
      <div class="stats-grid">
        <div class="panel stat-card">
          <div class="stat-label">
            <Cpu size={16} />
            Online workers
          </div>
          <div class="stat-value">
            {data.loading && !data() ? "—" : data.error ? "—" : online().length}
          </div>
          <div class="stat-caption">
            {pending() ? `${pending()} starting · ` : ""}
            {data()?.nodes.length || 0} registered on this hub
          </div>
        </div>
        <div class="panel stat-card">
          <div class="stat-label">
            <Layers size={16} />
            Models serving
          </div>
          <div class="stat-value">
            {data.error || (data.loading && !data()) ? "—" : modelCount()}
          </div>
          <div class="stat-caption">Distinct models on online workers</div>
        </div>
        <div class="panel stat-card">
          <div class="stat-label">
            <Box size={16} />
            Local model files
          </div>
          <div class="stat-value">
            {data.error || (data.loading && !data())
              ? "—"
              : data()?.models.filter(
                  (m) => m.source !== "node" && !m.is_projector,
                ).length || 0}
          </div>
          <div class="stat-caption">GGUF files available to launch</div>
        </div>
      </div>
      <section class="hero">
        <div>
          <span class="eyebrow">Built for your next workflow</span>
          <h2>Local inference for your workflow.</h2>
          <p>
            Run workers on each device, route requests through one hub, and
            connect your preferred chat app or agent harness using the OpenAI
            compatible endpoint.
          </p>
          <A href="/connect" class="btn-secondary" style="margin-top: 19px">
            Connect a client <ArrowUpRight size={15} />
          </A>
        </div>
        <div class="hero-visual" aria-hidden="true">
          <div class="topology-node">
            <Network size={28} />
          </div>
          <span class="topology-line" />
          <div class="topology-peers">
            <div class="topology-node">
              <Cpu size={20} />
            </div>
            <div class="topology-node">
              <Server size={20} />
            </div>
            <div class="topology-node">
              <Cpu size={20} />
            </div>
          </div>
        </div>
      </section>
      <div class="overview-grid">
        <section class="panel panel-pad">
          <div class="section-heading">
            <h2>Compute workers</h2>
            <A href="/nodes">
              Manage nodes <ArrowRight size={14} />
            </A>
          </div>
          <Show when={data.loading && !data()}>
            <div class="empty-state" role="status">
              <span class="spinner" />
              Loading workers…
            </div>
          </Show>
          <Show when={data() && !data.error && data()!.nodes.length === 0}>
            <div class="empty-state">
              <span class="empty-icon">
                <Cpu size={24} />
              </span>
              <h3>Ready when your hardware is.</h3>
              <p>
                Launch a model on this hub or connect a worker from another
                device to start serving inference.
              </p>
              <A href="/nodes" class="btn-primary">
                <Plus size={15} />
                Launch your first node
              </A>
            </div>
          </Show>
          <For each={data()?.nodes.slice(0, 5)}>
            {(node) => (
              <div class="node-summary">
                <div>
                  <strong>{node.id}</strong>
                  <p>{node.model_name || "Awaiting model"}</p>
                  <p class="mono">
                    {node.address}:{node.port}
                  </p>
                </div>
                <span
                  class={`status-badge ${node.status === "Online" ? "ready" : node.status === "Starting" ? "starting" : "failed"}`}
                >
                  {node.status}
                </span>
              </div>
            )}
          </For>
        </section>
        <div class="stack">
          <section class="panel panel-pad">
            <div class="section-heading">
              <h2>Your API endpoint</h2>
              <Network size={17} class="text-cyan-ng" />
            </div>
            <div class="endpoint-value">
              <code>{settingsStore.activeHub}/v1</code>
              <CopyButton
                text={`${settingsStore.activeHub}/v1`}
                label="Copy API endpoint"
              />
            </div>
            <p class="help-text" style="margin-top: 12px">
              Select an online model and use this base URL in your client.
            </p>
            <A
              class="btn-secondary"
              style="margin-top: 17px; width: 100%"
              href="/chat"
            >
              Test in playground <ArrowRight size={14} />
            </A>
          </section>
          <section class="panel panel-pad">
            <h2>Bring your devices together</h2>
            <div class="steps">
              <div class="step">
                <span class="step-number">1</span>
                <div>
                  <h3>Launch workers where the GPUs are</h3>
                  <p>
                    Choose a hub to spawn on that machine, or register remote
                    workers with a shared hub.
                  </p>
                </div>
              </div>
              <div class="step">
                <span class="step-number">2</span>
                <div>
                  <h3>Choose your distribution strategy</h3>
                  <p>
                    The hub distributes requests across workers. A llama-server with RPC peers
                    can split a model across devices.
                  </p>
                </div>
              </div>
              <div class="step">
                <span class="step-number">3</span>
                <div>
                  <h3>Use your existing harness</h3>
                  <p>
                    The client controls its tools and agent loop. Indigo
                    supplies inference.
                  </p>
                </div>
              </div>
            </div>
          </section>
        </div>
      </div>
    </main>
  );
}
