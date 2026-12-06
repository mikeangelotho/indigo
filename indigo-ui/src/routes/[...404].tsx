import { A } from "@solidjs/router";

export default function NotFound() {
  return (
    <main class="page">
      <div class="panel empty-state">
        <span class="eyebrow">404</span>
        <h1>Page not found</h1>
        <p>The requested page is not available in this workspace.</p>
        <A href="/" class="btn-primary">
          Return to overview
        </A>
      </div>
    </main>
  );
}
