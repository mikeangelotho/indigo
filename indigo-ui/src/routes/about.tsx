import { A } from "@solidjs/router";
import { Network } from "lucide-solid";

export default function About() {
  return (
    <main class="page">
      <header class="page-header">
        <div>
          <span class="eyebrow">About your workspace</span>
          <h1 style="margin-top: 9px">Indigo</h1>
          <p>
            A local inference host and distributor for your hardware, models,
            and agent harnesses.
          </p>
        </div>
      </header>
      <section class="panel panel-pad" style="max-width: 750px">
        <div class="section-heading">
          <h2>One hub. Many workers.</h2>
          <Network size={21} class="text-cyan-ng" />
        </div>
        <p class="help-text">
          The hub manages worker processes, tracks network nodes, and routes
          model requests. Workers run a built-in GGUF engine, a current upstream
          llama-server, or an existing OpenAI compatible backend.
        </p>
        <p class="help-text" style="margin-top: 15px">
          Independent workers serve complete inference requests. Upstream
          llama-server with RPC peers can share model computation across network
          GPUs. Agent orchestration and tool execution belong to your client
          harness.
        </p>
        <div class="button-row" style="margin-top: 22px">
          <A href="/nodes" class="btn-primary">
            Manage workers
          </A>
          <A href="/connect" class="btn-secondary">
            Connect a client
          </A>
        </div>
      </section>
    </main>
  );
}
