// Opt-in UI smoke-test server. No real models, worker processes, or downloads.
// Run: node tests/fixture-hub.mjs, then select http://localhost:3101 in the UI.
import { createServer } from "node:http";

const nodes = [
  {
    id: "fixture-local",
    address: "127.0.0.1",
    port: 50052,
    model_name: "UI fixture model",
    is_local: true,
    managed: true,
    status: "Online",
    last_seen: Math.floor(Date.now() / 1000),
  },
  {
    id: "fixture-remote",
    address: "192.168.1.42",
    port: 50050,
    model_name: "UI fixture model",
    is_local: false,
    managed: false,
    status: "Online",
  },
  {
    id: "fixture-failure",
    address: "127.0.0.1",
    port: 50054,
    model_name: "UI fixture unsupported model",
    is_local: true,
    managed: true,
    status: "Failed",
    error:
      "Fixture startup failure: unknown model architecture. Use a current upstream llama-server runtime.",
  },
];
const models = [
  {
    name: "UI fixture GGUF",
    file: "C:/models/fixture-Q4_K_M.gguf",
    size_bytes: 4500000000,
    is_projector: false,
    source: "local",
  },
  {
    name: "UI fixture projector",
    file: "C:/models/mmproj-fixture.gguf",
    size_bytes: 350000000,
    is_projector: true,
    source: "local",
  },
  {
    name: "Remote fixture model",
    file: "fixture-remote/model.gguf",
    source: "node",
    node_id: "fixture-remote",
  },
];
createServer(async (request, response) => {
  response.setHeader("Access-Control-Allow-Origin", "*");
  response.setHeader("Access-Control-Allow-Methods", "GET,POST,DELETE,OPTIONS");
  response.setHeader("Access-Control-Allow-Headers", "Content-Type");
  if (request.method === "OPTIONS") {
    response.writeHead(204);
    response.end();
    return;
  }
  const json = (body, status = 200) => {
    response.writeHead(status, { "Content-Type": "application/json" });
    response.end(JSON.stringify(body));
  };
  if (request.url === "/health") {
    json({ status: "ok" });
    return;
  }
  if (request.url === "/models") {
    json(models);
    return;
  }
  if (request.url === "/v1/models") {
    json({
      data: [
        { id: "UI fixture model", object: "model", owned_by: "fixture" },
        { id: "Second fixture model", object: "model", owned_by: "fixture" },
      ],
    });
    return;
  }
  if (request.url === "/nodes" && request.method === "GET") {
    json(nodes);
    return;
  }
  if (request.url?.startsWith("/nodes/") && request.method === "DELETE") {
    const id = decodeURIComponent(request.url.split("/").at(-1));
    const index = nodes.findIndex((node) => node.id === id);
    if (index >= 0) nodes.splice(index, 1);
    json({ removed: id });
    return;
  }
  if (request.url === "/nodes" && request.method === "POST") {
    let body = "";
    for await (const chunk of request) body += chunk;
    const payload = JSON.parse(body);
    console.log("Fixture launch payload:", JSON.stringify(payload));
    const node = {
      id: `fixture-spawn-${payload.port}`,
      address: "127.0.0.1",
      port: payload.port,
      model_name:
        payload.model_name || payload.backend_model || payload.model_file,
      is_local: true,
      managed: true,
      status: "Starting",
    };
    nodes.push(node);
    setTimeout(() => {
      node.status = "Online";
    }, 1500);
    json(node, 202);
    return;
  }
  if (request.url === "/v1/chat/completions") {
    let body = "";
    for await (const chunk of request) body += chunk;
    const payload = JSON.parse(body);
    console.log("Fixture inference model:", payload.model);
    response.writeHead(200, { "Content-Type": "text/event-stream" });
    const tokens = [
      "<think>Checking the UI fixture stream.</think>\n\n",
      "Your selected model is **",
      payload.model,
      "**. 🟣\n\n",
      "```python\nprint('Local inference')\n```\n\n",
      "<img src=x onerror=alert('unsafe')><a href=javascript:alert('unsafe')>Blocked unsafe link</a>\n\n",
      "Fixture stream completed.",
    ];
    let index = 0;
    const timer = setInterval(() => {
      if (index < tokens.length)
        response.write(
          `data: ${JSON.stringify({ choices: [{ delta: { content: tokens[index++] } }] })}\r\n\r\n`,
        );
      else {
        response.write("data: [DONE]\r\n\r\n");
        clearInterval(timer);
        response.end();
      }
    }, 180);
    request.on("close", () => clearInterval(timer));
    return;
  }
  json({ error: { message: "Unknown UI fixture route" } }, 404);
}).listen(3101, "127.0.0.1", () =>
  console.log("UI fixture hub listening at http://localhost:3101"),
);
