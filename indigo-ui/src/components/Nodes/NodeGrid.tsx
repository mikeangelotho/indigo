import { createSignal, For, Show } from "solid-js";
import { Cpu, Server, Square, TriangleAlert } from "lucide-solid";
import type { NodeInfo } from "~/lib/types";
import { errorMessage, hubRequest } from "~/lib/api";

export default function NodeGrid(props: {
  nodes: NodeInfo[];
  loading: boolean;
  error?: boolean;
  filtered?: boolean;
  onChanged: () => void;
}) {
  const [stopping, setStopping] = createSignal<string[]>([]);
  const [error, setError] = createSignal("");
  const stop = async (node: NodeInfo) => {
    if (
      !window.confirm(
        node.managed
          ? `Stop ${node.id}? Active requests on this worker will be interrupted.`
          : `Remove ${node.id}'s registration? Its process continues running and its next heartbeat may register it again. Stop it on its own host to keep it offline.`,
      )
    )
      return;
    setStopping((current) => [...current, node.id]);
    setError("");
    try {
      await hubRequest(`/nodes/${encodeURIComponent(node.id)}`, {
        method: "DELETE",
      });
      props.onChanged();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setStopping((current) => current.filter((id) => id !== node.id));
    }
  };
  return (
    <div>
      <Show when={error()}>
        <div class="notice error" role="alert">
          <TriangleAlert size={16} />
          <p>{error()}</p>
        </div>
      </Show>
      <Show when={props.loading && !props.nodes.length && !props.error}>
        <div class="panel empty-state" role="status">
          <span class="spinner" />
          Loading workers…
        </div>
      </Show>
      <Show when={!props.loading && !props.nodes.length && !props.error}>
        <div class="panel empty-state">
          <span class="empty-icon">
            <Server size={24} />
          </span>
          <h3>
            {props.filtered
              ? "No workers match this filter"
              : "Launch your first worker"}
          </h3>
          <p>
            {props.filtered
              ? "Choose another status to see your registered workers."
              : "Choose a local GGUF, download from Hugging Face, or attach an existing inference server. New nodes launch on your active hub."}
          </p>
        </div>
      </Show>
      <For each={props.nodes}>
        {(node) => (
          <article class="panel node-card">
            <div class="node-card-header">
              <div class="node-identity">
                <span class="node-icon">
                  <Cpu size={20} />
                </span>
                <div>
                  <h3>{node.id}</h3>
                  <p class="mono">
                    {node.address}:{node.port}
                  </p>
                </div>
              </div>
              <div class="button-row">
                <span
                  class={`status-badge ${node.status === "Online" ? "ready" : node.status === "Starting" ? "starting" : "failed"}`}
                >
                  <span
                    class={`status-dot ${node.status === "Online" ? "online" : node.status === "Starting" ? "pending" : "offline"}`}
                  />
                  {node.status}
                </span>
                <span class="status-badge neutral">
                  {node.managed
                    ? "Managed"
                    : node.is_local
                      ? "Local"
                      : "Remote"}
                </span>
              </div>
            </div>
            <div class="node-detail">
              <div>
                <span class="eyebrow" style="color: #939bb3">
                  Model
                </span>
                <p class="node-model">
                  {node.model_name || "Waiting for registration"}
                </p>
                <Show when={node.last_seen}>
                  <p class="field-help">
                    Last seen{" "}
                    {new Date(node.last_seen! * 1000).toLocaleTimeString([], {
                      hour: "2-digit",
                      minute: "2-digit",
                    })}
                  </p>
                </Show>
              </div>
              <button
                class="btn-secondary"
                disabled={stopping().includes(node.id)}
                onClick={() => stop(node)}
              >
                <Square size={13} />
                {stopping().includes(node.id)
                  ? "Updating…"
                  : node.managed
                    ? "Stop"
                    : "Remove registration"}
              </button>
            </div>
            <Show when={node.error}>
              <p class="node-error error-text" role="status">
                {node.error}
              </p>
            </Show>
            <Show when={node.status === "Starting"}>
              <p class="field-help" role="status">
                Downloading or loading the model. Large files may take several
                minutes.
              </p>
            </Show>
          </article>
        )}
      </For>
    </div>
  );
}
