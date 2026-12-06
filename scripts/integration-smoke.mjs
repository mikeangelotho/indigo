// Exercise the real hub -> managed nodes -> OpenAI backends without a GPU/model download.
// First build: cargo build --manifest-path indigo-core/Cargo.toml --no-default-features --locked
import assert from "node:assert/strict";
import http from "node:http";
import net from "node:net";
import { spawn } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const suffix = process.platform === "win32" ? ".exe" : "";
const binaries = process.env.INDIGO_SMOKE_BIN_DIR ?? path.join(root, "indigo-core", "target", "debug");
const scratch = await mkdtemp(path.join(tmpdir(), "indigo-smoke-"));
const model = "fixture/Qwen3.5-4B.gguf";
const prettyModel = "fixture/Qwen3.5 4B";
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const fixtures = [];
const managed = new Map();
const occupiedPorts = new Set();
let hub, hubLog = "";

async function listen(server, port = 0) {
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(port, "127.0.0.1", () => { server.off("error", reject); resolve(); });
  });
  return server.address().port;
}
async function close(server) {
  await new Promise(resolve => server.close(resolve));
}
async function freePort() {
  for (let attempt = 0; attempt < 100; attempt++) {
    const server = net.createServer();
    const port = await listen(server);
    await close(server);
    if (!occupiedPorts.has(port)) { occupiedPorts.add(port); return port; }
  }
  throw new Error("Could not allocate a free port");
}
async function nodePort() {
  // The node also claims gRPC + 100 for its health listener.
  for (let attempt = 0; attempt < 100; attempt++) {
    const port = await freePort();
    if (port > 65435 || occupiedPorts.has(port + 100)) continue;
    const probe = net.createServer();
    try {
      await listen(probe, port + 100);
      occupiedPorts.add(port + 100);
      return port;
    } catch {} finally { if (probe.listening) await close(probe); }
  }
  throw new Error("Could not allocate node gRPC and health ports");
}
const parseEvents = text => text.split(/\r?\n\r?\n/).flatMap(block =>
  block.split(/\r?\n/).filter(line => line.startsWith("data:")).map(line => line.slice(5).trim()));

async function fixture(name) {
  const state = { name, received: [], held: new Map(), sockets: new Set() };
  const server = http.createServer(async (req, res) => {
    try {
      if (req.url === "/v1/models") {
        res.setHeader("Content-Type", "application/json");
        res.end(JSON.stringify({ object: "list", data: [{ id: model, object: "model" }] }));
        return;
      }
      if (req.url !== "/v1/chat/completions") { res.writeHead(404).end(); return; }
      let raw = "";
      for await (const chunk of req) raw += chunk;
      const request = JSON.parse(raw);
      state.received.push(request);
      const scenario = request.messages.at(-1)?.content;
      if (typeof scenario === "string" && scenario.startsWith("http-error-")) {
        const status = Number(scenario.slice("http-error-".length));
        res.writeHead(status, { "Content-Type": "application/json" });
        res.end(JSON.stringify({ error: { message: `fixture HTTP ${status}`, type: "fixture_error", code: "fixture" } }));
        return;
      }
      const base = { id: `chatcmpl-${name}`, created: 1, model, object: request.stream ? "chat.completion.chunk" : "chat.completion" };
      const usage = { prompt_tokens: 4, completion_tokens: 3, total_tokens: 7 };
      if (!request.stream) {
        const message = request.tools?.length
          ? { role: "assistant", content: null, reasoning_content: "Checked.", tool_calls: [{ id: "call_fixture", type: "function", function: { name: "fixture_tool", arguments: '{"value":1}' } }] }
          : { role: "assistant", content: "Hello 🌍", reasoning_content: "Checked." };
        res.setHeader("Content-Type", "application/json");
        res.end(JSON.stringify({ ...base, choices: [{ index: 0, message, finish_reason: request.tools?.length ? "tool_calls" : "stop" }], usage, system_fingerprint: `fixture-${name}` }));
        return;
      }
      res.writeHead(200, { "Content-Type": "text/event-stream" });
      if (scenario === "premature-done") { res.end("data: [DONE]\r\n\r\n"); return; }
      if (scenario === "partial-then-done") {
        res.write(`data: ${JSON.stringify({ ...base, choices: [{ index: 0, delta: { content: "partial" }, finish_reason: null }] })}\r\n\r\n`);
        await sleep(15);
        res.end("data: [DONE]\r\n\r\n");
        return;
      }
      if (scenario === "hold-for-cancellation") {
        const held = { closed: false };
        state.held.set(scenario, held);
        // A deadline bounds a failed cancellation test without fabricating a finish chunk.
        const deadline = setTimeout(() => res.destroy(), 15000);
        res.once("close", () => { held.closed = true; clearTimeout(deadline); });
        res.write(`data: ${JSON.stringify({ ...base, choices: [{ index: 0, delta: { content: "held" }, finish_reason: null }] })}\r\n\r\n`);
        return;
      }
      const choices = request.tools?.length
        ? [
          { index: 0, delta: { tool_calls: [{ index: 0, id: "call_fixture", type: "function", function: { name: "fixture_tool", arguments: '{"value":' } }] }, finish_reason: null },
          { index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: "1}" } }] }, finish_reason: "tool_calls" },
        ]
        : [
          { index: 0, delta: { content: "Hello " }, finish_reason: null },
          { index: 0, delta: { content: "🌍" }, finish_reason: null },
          { index: 0, delta: {}, finish_reason: "stop" },
        ];
      const chunks = [
        { ...base, choices: [{ index: 0, delta: { role: "assistant", reasoning_content: "Checked." }, finish_reason: null }] },
        ...choices.map(choice => ({ ...base, choices: [choice] })),
        { ...base, choices: [], usage },
      ];
      // Include comments/CRLF and fragment JSON plus UTF-8 across transport boundaries.
      res.write(": fixture heartbeat\r\n\r\n");
      for (const chunk of chunks) {
        const bytes = Buffer.from(`data: ${JSON.stringify(chunk)}\r\n\r\n`);
        const unicodeStart = bytes.indexOf(Buffer.from("🌍"));
        for (let start = 0; start < bytes.length;) {
          let end = Math.min(start + 7, bytes.length);
          if (unicodeStart >= start && unicodeStart + 1 < end) end = unicodeStart + 1;
          res.write(bytes.subarray(start, end));
          start = end;
          // Yield between writes, including inside the emoji's four-byte encoding.
          await sleep(1);
        }
      }
      res.end("data: [DONE]\r\n\r\n");
    } catch (error) {
      if (!res.headersSent) res.writeHead(500);
      if (!res.destroyed) res.end(String(error));
    }
  });
  server.on("connection", socket => { state.sockets.add(socket); socket.once("close", () => state.sockets.delete(socket)); });
  const port = await listen(server);
  occupiedPorts.add(port);
  state.server = server;
  state.url = `http://127.0.0.1:${port}`;
  fixtures.push(state);
  return state;
}

let hubUrl;
async function api(route, data, method = data === undefined ? "GET" : "POST", signal = AbortSignal.timeout(10000)) {
  return fetch(hubUrl + route, { method, headers: { "Content-Type": "application/json" }, body: data === undefined ? undefined : JSON.stringify(data), signal });
}
async function until(predicate, description, timeout = 10000) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    try { if (await predicate()) return; } catch {}
    if (hub && (hub.exitCode !== null || hub.signalCode !== null)) throw new Error(`Hub exited: ${hubLog}`);
    await sleep(50);
  }
  throw new Error(`Timed out: ${description}\n${hubLog}`);
}
const alive = pid => { try { process.kill(pid, 0); return true; } catch (error) { if (error.code === "ESRCH") return false; throw error; } };
async function health(node) {
  const response = await fetch(`http://127.0.0.1:${node.port + 100}/health`, { signal: AbortSignal.timeout(1000) });
  assert(response.ok);
  return response.json();
}
async function spawnNode(port, backendUrl) {
  const response = await api("/nodes", { port, backend_url: backendUrl, backend_model: model });
  assert.equal(response.status, 200, await response.clone().text());
  const { node_id: id, pid, log_path: logPath } = await response.json();
  assert(pid > 0);
  const node = { id, pid, port, logPath };
  managed.set(id, node);
  await until(async () => (await (await api("/nodes")).json()).some(n => n.id === id && n.status === "Online"), `${id} registration`);
  const registration = (await (await api("/nodes")).json()).find(n => n.id === id);
  assert.equal(registration.protocol_version, 2);
  assert.equal(registration.backend, "openai");
  assert(registration.managed && registration.runtime_version);
  assert.equal((await health(node)).capacity, 1);
  assert((await fetch(`http://127.0.0.1:${port + 100}/ready`, { signal: AbortSignal.timeout(1000) })).ok);
  return node;
}
async function stopNode(node) {
  const response = await api(`/nodes/${node.id}`, undefined, "DELETE");
  assert.equal(response.status, 200, await response.clone().text());
  await until(() => !alive(node.pid), `actual process ${node.pid} termination`);
  managed.delete(node.id);
}
async function waitForExit(child, timeout) {
  if (child.exitCode !== null || child.signalCode !== null) return true;
  return new Promise(resolve => {
    const timer = setTimeout(() => { child.off("exit", onExit); resolve(false); }, timeout);
    const onExit = () => { clearTimeout(timer); resolve(true); };
    child.once("exit", onExit);
  });
}
async function completion(request) {
  const response = await api("/v1/chat/completions", request);
  assert.equal(response.status, 200, await response.clone().text());
  return response.json();
}
async function streamEvents(request) {
  const response = await api("/v1/chat/completions", { ...request, stream: true });
  assert.equal(response.status, 200, await response.clone().text());
  const events = parseEvents(await response.text());
  assert.equal(events.at(-1), "[DONE]");
  return events.slice(0, -1).map(JSON.parse);
}

try {
  const a = await fixture("A"), b = await fixture("B");
  const httpPort = await freePort(), grpcPort = await freePort();
  const portA = await nodePort(), portB = await nodePort();
  hubUrl = `http://127.0.0.1:${httpPort}`;
  hub = spawn(path.join(binaries, `indigo-hub${suffix}`), ["--http-port", String(httpPort), "--grpc-port", String(grpcPort), "--node-binary", path.join(binaries, `indigo-node${suffix}`), "--model-dir", scratch, "--log-dir", scratch], { cwd: root, windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
  hub.stdout.on("data", data => hubLog += data);
  hub.stderr.on("data", data => hubLog += data);
  hub.on("error", error => hubLog += error);
  await until(async () => (await api("/health")).ok, "hub readiness");
  assert.equal((await api("/v1/tools")).status, 404, "Legacy tools are disabled");
  assert.equal((await api("/nodes", { port: 0 })).status, 400);
  const nodeA = await spawnNode(portA, a.url);
  assert.equal((await api("/nodes", { port: portA, backend_url: a.url })).status, 409);
  const models = await (await api("/v1/models")).json();
  assert.deepEqual(models.data.map(m => m.id), [model]);
  const request = { model, messages: [{ role: "user", content: "Hi" }], max_tokens: 32 };
  const tools = [{ type: "function", function: { name: "fixture_tool", parameters: { type: "object", properties: { value: { type: "integer" } } } } }];
  assert.equal((await api("/v1/chat/completions", { ...request, model: "missing" })).status, 404);
  const answer = await completion(request);
  assert.equal(answer.choices[0].message.content, "Hello 🌍");
  assert.equal(answer.choices[0].message.reasoning_content, "Checked.");
  assert.equal(answer.usage.total_tokens, 7);
  assert.equal(answer.system_fingerprint, "fixture-A");
  assert(!a.received.at(-1).tools, "Hub must not inject host tools");
  const aliased = await completion({ ...request, model: prettyModel });
  assert.equal(aliased.model, prettyModel, "Public alias must survive in the response");
  assert.equal(a.received.at(-1).model, model, "Public alias must resolve to the node's canonical serving ID");
  const toolRequest = { ...request, tools, tool_choice: "auto", parallel_tool_calls: false, reasoning_effort: "low", response_format: { type: "json_object" } };
  const toolAnswer = await completion(toolRequest);
  assert.equal(toolAnswer.choices[0].finish_reason, "tool_calls");
  assert.deepEqual(toolAnswer.choices[0].message.tool_calls, [{ id: "call_fixture", type: "function", function: { name: "fixture_tool", arguments: '{"value":1}' } }]);
  assert.deepEqual(a.received.at(-1), toolRequest, "Native request fields must reach the backend unchanged");
  const events = await streamEvents({ ...request, stream_options: { include_usage: true } });
  assert.equal(events.flatMap(e => e.choices).map(c => c.delta.content ?? "").join(""), "Hello 🌍");
  assert(events.some(e => e.choices[0]?.delta.reasoning_content === "Checked."));
  assert(events.some(e => e.usage?.total_tokens === 7));
  const toolEvents = await streamEvents({ ...toolRequest, stream_options: { include_usage: true } });
  const toolDeltas = toolEvents.flatMap(e => e.choices).flatMap(c => c.delta.tool_calls ?? []);
  assert.equal(toolDeltas[0].id, "call_fixture");
  assert.equal(toolDeltas[0].function.name, "fixture_tool");
  assert.equal(toolDeltas.map(delta => delta.function.arguments).join(""), '{"value":1}');
  assert(toolEvents.some(e => e.choices[0]?.finish_reason === "tool_calls"));
  assert(toolEvents.some(e => e.usage?.total_tokens === 7));

  for (const status of [400, 401, 403, 404, 409, 429]) {
    for (const stream of [false, true]) {
      const response = await api("/v1/chat/completions", { ...request, stream, messages: [{ role: "user", content: `http-error-${status}` }] });
      assert.equal(response.status, status, `Upstream HTTP ${status} must survive (stream=${stream}): ${await response.clone().text()}`);
      const error = await response.json();
      assert(error.error.message.includes(`fixture HTTP ${status}`));
    }
  }
  const premature = await api("/v1/chat/completions", { ...request, stream: true, messages: [{ role: "user", content: "premature-done" }] });
  assert.equal(premature.status, 502);
  assert((await premature.json()).error.message.includes("before a completion finish reason"));
  const partialEvents = await streamEvents({ ...request, messages: [{ role: "user", content: "partial-then-done" }] });
  assert.equal(partialEvents[0].choices[0].delta.content, "partial");
  assert(partialEvents.some(e => e.error?.message.includes("before a completion finish reason")), "Truncated stream must expose an error");
  assert(!partialEvents.some(e => e.choices?.some(c => c.finish_reason)), "Truncated stream must not fabricate successful completion");

  // Occupy A before B registers. Two successive requests rotate first candidates:
  // one must encounter A's busy admission limit and retry B before emitting output.
  const cancellation = new AbortController();
  const hold = await api("/v1/chat/completions", { ...request, stream: true, messages: [{ role: "user", content: "hold-for-cancellation" }] }, "POST", cancellation.signal);
  assert.equal(hold.status, 200);
  const reader = hold.body.getReader();
  assert(!(await reader.read()).done, "Held stream must deliver its first chunk");
  await until(async () => (await health(nodeA)).active_requests === 1, "held node at capacity");
  const aHeldCount = a.received.length;
  const busy = await api("/v1/chat/completions", request);
  assert.equal(busy.status, 429, await busy.clone().text());
  assert.equal(a.received.length, aHeldCount, "Saturated node must reject before invoking its backend");
  const nodeB = await spawnNode(portB, `${b.url}/v1`);
  const aBefore = a.received.length, bBefore = b.received.length;
  for (let attempt = 0; attempt < 2; attempt++) {
    assert.equal((await completion(request)).system_fingerprint, "fixture-B", "Busy node must fall back to idle replica");
    await until(async () => (await health(nodeB)).active_requests === 0, "replica slot release");
  }
  assert.equal(a.received.length, aBefore, "Busy A must reject requests before calling its backend");
  assert.equal(b.received.length, bBefore + 2);
  assert.equal((await health(nodeA)).active_requests, 1, "Held stream must still occupy A during retry test");
  cancellation.abort();
  await reader.cancel().catch(() => {});
  await until(() => a.held.get("hold-for-cancellation")?.closed, "client disconnect must cancel upstream HTTP request");
  await until(async () => (await health(nodeA)).active_requests === 0, "cancelled node slot release");
  await stopNode(nodeB);
  assert.equal((await completion(request)).system_fingerprint, "fixture-A", "Cancelled node must accept the next request");
  await stopNode(nodeA);
  assert.deepEqual(await (await api("/nodes")).json(), []);
  console.log("Integration smoke passed: real process lifecycle, readiness, strict models, JSON/tool/reasoning/usage passthrough, fragmented Unicode SSE, upstream HTTP errors, incomplete-stream errors, replica busy retry, and cancellation slot release.");
} catch (error) {
  console.error(`Hub log:\n${hubLog}`);
  for (const node of managed.values()) {
    console.error(`Node ${node.id}:\n${await readFile(node.logPath, "utf8").catch(() => "(log unavailable)")}`);
  }
  throw error;
} finally {
  // Only the hub and exact managed child PIDs created by this run are terminated.
  for (const node of managed.values()) {
    try { await stopNode(node); } catch {
      try { if (alive(node.pid)) process.kill(node.pid); } catch (error) { console.error(`Could not stop owned process ${node.pid}: ${error}`); }
    }
  }
  if (hub && hub.pid && hub.exitCode === null && hub.signalCode === null) {
    hub.kill();
    if (!await waitForExit(hub, 3000)) { hub.kill("SIGKILL"); await waitForExit(hub, 3000); }
  }
  for (const state of fixtures) {
    for (const socket of state.sockets) socket.destroy();
    await close(state.server);
  }
  // scratch comes directly from mkdtemp inside the OS temp directory.
  assert(path.dirname(scratch) === path.resolve(tmpdir()) && path.basename(scratch).startsWith("indigo-smoke-"));
  await rm(scratch, { recursive: true, force: true });
}
