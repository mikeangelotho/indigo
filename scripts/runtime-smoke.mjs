// Optional real-model proof. Uses only an existing local GGUF; never downloads.
// node scripts/runtime-smoke.mjs --model /path/model.gguf --llama-server /path/llama-server
// Add --rpc-server /path/ggml-rpc-server --rpc-device CUDA0 (or Vulkan0) for loopback RPC.
import assert from "node:assert/strict";
import { spawn, execFile } from "node:child_process";
import { mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import net from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs, promisify } from "node:util";

const { values: options } = parseArgs({ options: {
  model: { type: "string" }, "llama-server": { type: "string", default: "llama-server" },
  "rpc-server": { type: "string" }, "rpc-device": { type: "string" },
  "bin-dir": { type: "string" }, context: { type: "string", default: "1024" },
  "gpu-layers": { type: "string", default: "99" }, timeout: { type: "string", default: "180" },
  report: { type: "string" }, "keep-logs": { type: "boolean", default: false },
} });
assert(options.model, "Supply --model with an existing local GGUF path");
assert(!options["rpc-server"] || options["rpc-device"], "Supply --rpc-device when starting an RPC peer");
const modelFile = path.resolve(options.model);
assert((await stat(modelFile)).isFile() && modelFile.toLowerCase().endsWith(".gguf"));
const context = Number(options.context), gpuLayers = Number(options["gpu-layers"]), timeout = Number(options.timeout) * 1000;
assert(Number.isInteger(context) && context >= 256 && context <= 1_048_576);
assert(Number.isInteger(gpuLayers) && gpuLayers >= 0 && gpuLayers <= 999);
assert(Number.isInteger(timeout) && timeout >= 1000 && timeout <= 600000);
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const binDir = path.resolve(options["bin-dir"] ?? path.join(root, "indigo-core", "target", "debug"));
const suffix = process.platform === "win32" ? ".exe" : "";
const scratch = await mkdtemp(path.join(tmpdir(), "indigo-runtime-"));
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const runFile = promisify(execFile);
const processes = [];
const ports = new Set();
let node, hubUrl, peerLog = "", hubLog = "";
const alive = pid => { try { process.kill(pid, 0); return true; } catch (error) { if (error.code === "ESRCH") return false; throw error; } };
function start(binary, args, env = process.env) {
  const child = spawn(binary, args, { cwd: root, env, windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
  child.on("error", error => { child.launchError = error; });
  processes.push(child);
  return child;
}
async function freePort(offsets = [0]) {
  for (let attempt = 0; attempt < 100; attempt++) {
    const probes = [];
    try {
      const primary = net.createServer(); probes.push(primary);
      await new Promise((resolve, reject) => { primary.once("error", reject); primary.listen(0, "127.0.0.1", resolve); });
      const port = primary.address().port;
      if (offsets.some(offset => port + offset > 65535 || ports.has(port + offset))) continue;
      for (const offset of offsets.filter(offset => offset !== 0)) {
        const probe = net.createServer(); probes.push(probe);
        await new Promise((resolve, reject) => { probe.once("error", reject); probe.listen(port + offset, "127.0.0.1", resolve); });
      }
      offsets.forEach(offset => ports.add(port + offset));
      return port;
    } catch {} finally {
      for (const probe of probes) if (probe.listening) await new Promise(resolve => probe.close(resolve));
    }
  }
  throw new Error("Could not allocate required free ports");
}
async function until(predicate, description, duration = timeout) {
  const end = Date.now() + duration;
  while (Date.now() < end) {
    for (const child of processes) {
      if (child.launchError) throw child.launchError;
      if (child.exitCode !== null || child.signalCode !== null) throw new Error(`Owned process ${child.pid} exited while waiting for ${description}`);
    }
    try { if (await predicate()) return; } catch (error) { if (error.failFast) throw error; }
    await sleep(100);
  }
  throw new Error(`Timed out: ${description}`);
}
async function api(route, body, method = body === undefined ? "GET" : "POST") {
  return fetch(hubUrl + route, { method, headers: { "Content-Type": "application/json" }, body: body === undefined ? undefined : JSON.stringify(body), signal: AbortSignal.timeout(route === "/v1/chat/completions" ? timeout : 10000) });
}
async function tcpReachable(port) {
  return new Promise(resolve => {
    const socket = net.connect({ host: "127.0.0.1", port });
    const done = result => { socket.destroy(); resolve(result); };
    socket.once("connect", () => done(true)); socket.once("error", () => done(false)); socket.setTimeout(500, () => done(false));
  });
}
async function childPids(parentPid) {
  if (process.platform === "win32") {
    const script = `Get-CimInstance Win32_Process -Filter 'ParentProcessId=${parentPid}' | Select-Object ProcessId,Name | ConvertTo-Json -Compress`;
    const { stdout } = await runFile("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script], { windowsHide: true, timeout: 10000 });
    const records = stdout.trim() ? JSON.parse(stdout) : [];
    const expectedName = path.basename(options["llama-server"]).replace(/\.exe$/i, "") + ".exe";
    // Windows may also attach a conhost child to the node's redirected console.
    return (Array.isArray(records) ? records : [records]).filter(child => child.Name.toLowerCase() === expectedName.toLowerCase()).map(child => child.ProcessId);
  }
  const { stdout } = await runFile("ps", ["-axo", "pid=,ppid="], { timeout: 10000 });
  return stdout.trim().split(/\n/).map(line => line.trim().split(/\s+/).map(Number)).filter(([, ppid]) => ppid === parentPid).map(([pid]) => pid);
}
async function stopNode() {
  if (!node) return;
  const current = node;
  const response = await api(`/nodes/${current.id}`, undefined, "DELETE");
  assert.equal(response.status, 200, await response.text());
  await until(async () => !alive(current.pid) && current.backendPids.every(pid => !alive(pid)) && !await tcpReachable(current.port + 200), "managed node and llama-server termination", 10000);
  node = undefined;
}
async function stopChild(child) {
  if (!child.pid || child.exitCode !== null || child.signalCode !== null) return;
  child.kill();
  for (let attempt = 0; attempt < 30 && child.exitCode === null && child.signalCode === null; attempt++) await sleep(100);
  if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
}

try {
  const serverVersion = await runFile(options["llama-server"], ["--version"], { windowsHide: true, timeout: 10000 });
  const version = (serverVersion.stdout + serverVersion.stderr).trim();
  const port = await freePort([0, 100, 200]);
  const httpPort = await freePort(), grpcPort = await freePort();
  hubUrl = `http://127.0.0.1:${httpPort}`;
  // Owned runtime children remain offline even if the invoking shell has model URLs configured.
  const env = { ...process.env, LLAMA_ARG_OFFLINE: "1" };
  for (const name of ["LLAMA_ARG_MODEL_URL", "LLAMA_ARG_HF_REPO", "LLAMA_ARG_HF_FILE", "LLAMA_ARG_DOCKER_REPO", "LLAMA_ARG_MMPROJ_URL"]) delete env[name];
  let rpcEndpoint, rpcDevice, devices;
  if (options["rpc-server"]) {
    const rpcPort = await freePort();
    rpcEndpoint = `127.0.0.1:${rpcPort}`;
    const peer = start(options["rpc-server"], ["--host", "127.0.0.1", "--port", String(rpcPort), "--device", options["rpc-device"]], { ...env, GGML_RPC_DEBUG: "1" });
    peer.stdout.on("data", data => peerLog += data); peer.stderr.on("data", data => peerLog += data);
    await until(() => tcpReachable(rpcPort), "loopback RPC peer readiness", 15000);
    const listing = await runFile(options["llama-server"], ["--rpc", rpcEndpoint, "--list-devices"], { env, windowsHide: true, timeout: 15000 });
    devices = listing.stdout + listing.stderr;
    rpcDevice = devices.split(/\r?\n/).map(line => line.trim()).find(line => line.startsWith("RPC") && line.includes(rpcEndpoint))?.split(": ")[0];
    assert(rpcDevice, `RPC device missing from llama-server --list-devices:\n${devices}`);
    // Restrict the owned llama-server to the RPC device. This avoids counting the
    // same physical accelerator twice when the peer runs on this host.
    env.LLAMA_ARG_DEVICE = rpcDevice;
    // Register peers before llama.cpp parses the environment's device selector.
    env.LLAMA_ARG_RPC = rpcEndpoint;
    env.LLAMA_ARG_SPLIT_MODE = "none";
    env.LLAMA_ARG_FIT = "off";
    env.GGML_RPC_DEBUG = "1";
  }
  const hub = start(path.join(binDir, `indigo-hub${suffix}`), ["--http-port", String(httpPort), "--grpc-port", String(grpcPort), "--node-binary", path.join(binDir, `indigo-node${suffix}`), "--model-dir", scratch, "--log-dir", scratch], env);
  hub.stdout.on("data", data => hubLog += data); hub.stderr.on("data", data => hubLog += data);
  await until(async () => (await api("/health")).ok, "hub readiness", 10000);
  const model = path.basename(modelFile);
  const modelStarted = Date.now();
  const response = await api("/nodes", { port, model_file: modelFile, model_name: model, backend_model: model, llama_server: options["llama-server"], gpu_layers: gpuLayers, n_ctx: context, ...(rpcEndpoint ? { rpc_servers: rpcEndpoint } : {}) });
  assert.equal(response.status, 200, await response.clone().text());
  const launched = await response.json();
  assert(Number.isInteger(launched.pid) && launched.pid > 0);
  node = { id: launched.node_id, pid: launched.pid, port, logPath: launched.log_path, backendPids: [] };
  await until(async () => {
    const registration = (await (await api("/nodes")).json()).find(n => n.id === node.id);
    if (!alive(node.pid) || registration?.status === "Error") throw Object.assign(new Error(registration?.error ?? "Managed node exited during startup"), { failFast: true });
    return registration?.status === "Online";
  }, "real model loading and node registration");
  const modelStartupMs = Date.now() - modelStarted;
  node.backendPids = await childPids(node.pid);
  assert.equal(node.backendPids.length, 1, "Managed Indigo node must own exactly one llama-server child");
  const request = { model, messages: [{ role: "user", content: "Reply with exactly OK." }], temperature: 0, max_tokens: 16, chat_template_kwargs: { enable_thinking: false } };
  const started = Date.now();
  const result = await api("/v1/chat/completions", request);
  assert.equal(result.status, 200, await result.clone().text());
  const completion = await result.json();
  assert(completion.choices[0].message.content?.length > 0, JSON.stringify(completion));
  assert(completion.choices[0].finish_reason);
  assert(completion.usage?.completion_tokens > 0);
  const stream = await api("/v1/chat/completions", { ...request, stream: true, stream_options: { include_usage: true } });
  assert.equal(stream.status, 200);
  const events = (await stream.text()).split(/\r?\n\r?\n/).flatMap(block => block.split(/\r?\n/).filter(line => line.startsWith("data:")).map(line => line.slice(5).trim()));
  assert.equal(events.at(-1), "[DONE]");
  const jsonEvents = events.slice(0, -1).map(JSON.parse);
  assert(!jsonEvents.some(event => event.error), JSON.stringify(jsonEvents));
  assert(jsonEvents.some(event => event.choices?.some(choice => choice.finish_reason)));
  assert(jsonEvents.some(event => event.usage?.completion_tokens > 0));
  const streamedContent = jsonEvents.flatMap(event => event.choices ?? []).map(choice => choice.delta?.content ?? "").join("");
  assert(streamedContent.length > 0);
  const nodeLog = await readFile(node.logPath, "utf8");
  const evidence = nodeLog.split(/\r?\n/).filter(line => /architecture|arch\s|offload|RPC|model buffer|KV buffer|load_tensors|backend|ready/i.test(line));
  const peerEvidence = peerLog.split(/\r?\n/).filter(line => /Starting RPC|endpoint|transport|Vulkan\d:|CUDA\d:|\[alloc_buffer\]|\[graph_compute\]|\[graph_recompute\]/.test(line));
  if (rpcEndpoint) {
    assert(peerEvidence.some(line => line.includes("[alloc_buffer]")), "Peer logs must prove remote GPU buffers were allocated");
    assert(peerEvidence.some(line => /\[graph_compute\]|\[graph_recompute\]/.test(line)), "Peer logs must prove remote graphs were executed");
  }
  const report = { passed: true, mode: rpcEndpoint ? "managed-loopback-rpc" : "managed-local", modelFile, modelBytes: (await stat(modelFile)).size,
    serverVersion: version, context, gpuLayers, modelStartupMs, rpcEndpoint, rpcDevice, nodePid: node.pid, backendPids: node.backendPids,
    completion: { content: completion.choices[0].message.content, finishReason: completion.choices[0].finish_reason, usage: completion.usage },
    streamedContent, elapsedMs: Date.now() - started, evidence, peerEvidence,
    scope: rpcEndpoint ? "One physical host, one selected accelerator, loopback TCP. This proves RPC execution, not multi-host scaling or network throughput." : "One physical host; managed llama-server startup and gateway inference." };
  await stopNode();
  report.managedProcessesTerminated = true;
  await writeFile(path.join(scratch, "rpc-peer.log"), peerLog);
  if (options.report) await writeFile(path.resolve(options.report), JSON.stringify(report, null, 2) + "\n");
  console.log(JSON.stringify(report, null, 2));
} catch (error) {
  console.error(`Hub log:\n${hubLog}\nRPC peer log (tail):\n${peerLog.split(/\r?\n/).slice(-50).join("\n")}`);
  if (node) console.error(`Node log:\n${await readFile(node.logPath, "utf8").catch(() => "(unavailable)")}`);
  throw error;
} finally {
  if (node) {
    try { await stopNode(); } catch {
      // Recover the exact owned backend PID even if readiness failed before discovery.
      if (alive(node.pid)) node.backendPids = await childPids(node.pid).catch(() => node.backendPids);
      if (process.platform === "win32" && alive(node.pid)) {
        await runFile("taskkill.exe", ["/PID", String(node.pid), "/T", "/F"], { windowsHide: true, timeout: 10000 }).catch(() => {});
      }
      for (const pid of [...node.backendPids, node.pid]) { try { if (alive(pid)) process.kill(pid); } catch {} }
    }
  }
  for (const child of processes.toReversed()) await stopChild(child);
  await writeFile(path.join(scratch, "rpc-peer.log"), peerLog);
  if (options["keep-logs"]) console.log(`Runtime logs: ${scratch}`);
  else {
    assert(path.dirname(scratch) === path.resolve(tmpdir()) && path.basename(scratch).startsWith("indigo-runtime-"));
    await rm(scratch, { recursive: true, force: true });
  }
}
