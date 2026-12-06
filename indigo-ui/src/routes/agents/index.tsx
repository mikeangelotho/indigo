import { A } from "@solidjs/router";
import { Cable } from "lucide-solid";

export default function LegacyAgents() {
  return (
    <main class="page">
      <header class="page-header">
        <div>
          <span class="eyebrow">Legacy feature</span>
          <h1 style="margin-top: 9px">Bring your own agent harness</h1>
          <p>
            Indigo now focuses on hosting and distributing inference. Your
            client manages agent instructions, tools, and orchestration.
          </p>
        </div>
      </header>
      <section class="panel empty-state">
        <span class="empty-icon">
          <Cable size={25} />
        </span>
        <h2>Connect the tools you already use</h2>
        <p>
          Point your harness at the hub's OpenAI compatible API, select an
          online model, and keep your agent workflow in your client.
        </p>
        <A href="/connect" class="btn-primary">
          Connect a client
        </A>
        <A href="/chat" class="btn-secondary">
          Try the playground
        </A>
      </section>
    </main>
  );
}
