# UI validation

Verified on October 14, 2026 using the installed Node runtime and the Codex in-app browser.

## Automated checks

- `npm run typecheck`: passed strict TypeScript checking.
- `npm test`: all five streaming tests passed, covering fragmented Unicode and CRLF boundaries, multi-line SSE payloads, premature EOF with preserved output, final DONE without newline, and reader cancellation.
- `npm run build`: passed and emitted route-split static assets. The initial application JavaScript is approximately 28 KB before gzip; the Markdown playground loads in its own chunk.
- `npm audit` and `npm audit --omit=dev`: zero reported vulnerabilities.

## Browser checks

Tested the Vite application on port 3100 because port 3000 was already occupied by another local application. The opt-in server in `indigo-ui/tests/fixture-hub.mjs` supplied clearly labeled fixture data on port 3101, without creating real worker processes or downloading models.

- Overview, Compute nodes, Model library, Playground, Connect, About, legacy agent/tool routes, and the missing-page fallback all rendered and navigated correctly.
- The disconnected hub state showed a useful retry action. Switching to the fixture hub loaded real responses without stale data from the previous hub.
- Worker status distinguished managed, remote, starting, and failed workers. An upstream-runtime form submission sent `port`, `gpu_layers`, `n_ctx`, `model_name`, `model_file`, `llama_server`, `rpc_servers`, and `mmproj_file` with the expected names.
- File and model selections stayed selected after resource refreshes. The model-library download action opened Download mode.
- Playground used the selected second model, streamed a response to completion, preserved Unicode and code formatting, and separated model reasoning. Injected image/event-handler and JavaScript-link markup remained inert. Browser warning/error logs were empty during the fixture checks.
- Connect, Compute, and Playground were inspected at a 390 by 844 viewport. Document width matched the available viewport width. Navigation closed after selecting a route, and the collapsed sidebar was absent from the accessibility tree.

Browser testing found and repaired unstable option selection during refreshes, an incorrectly active Overview link, mobile sidebar focusability, and mobile Connect grid overflow. The temporary viewport override was reset; the fixture hub was removed from the browser's connections and its server stopped. The preview is configured to use the normal local hub at port 3001.

## Limits

These UI checks verify frontend behavior against a protocol fixture, rather than GPU inference or distributed execution. Runtime and hub integration validation are documented separately. A hub used with a UI on port 3100 must allow that browser origin with `--cors-origin http://127.0.0.1:3100`.
