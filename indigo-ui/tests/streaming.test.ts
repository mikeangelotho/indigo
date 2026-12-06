import test from "node:test";
import assert from "node:assert/strict";
import { readEventStream } from "../src/lib/streaming.ts";

function streamResponse(chunks: Uint8Array[]): Response {
  return new Response(
    new ReadableStream({
      start(controller) {
        for (const chunk of chunks) controller.enqueue(chunk);
        controller.close();
      },
    }),
    { headers: { "Content-Type": "text/event-stream" } },
  );
}
const encode = (text: string) => new TextEncoder().encode(text);

test("SSE decodes Unicode split across byte and CRLF event boundaries", async () => {
  const bytes = encode(
    ': keepalive\r\n\r\ndata: {"token":"🟣"}\r\n\r\ndata: [DONE]\r\n\r\n',
  );
  const chunks = Array.from(bytes, (byte) => new Uint8Array([byte]));
  const values: string[] = [];
  await readEventStream(streamResponse(chunks), (data) =>
    values.push(JSON.parse(data).token),
  );
  assert.deepEqual(values, ["🟣"]);
});
test("SSE joins multiple data lines and ignores metadata", async () => {
  const values: string[] = [];
  await readEventStream(
    streamResponse([
      encode(
        "event: message\nid: 2\ndata: first\ndata: second\n\ndata: [DONE]\n\n",
      ),
    ]),
    (data) => values.push(data),
  );
  assert.deepEqual(values, ["first\nsecond"]);
});
test("A premature stream ending preserves already-delivered tokens and reports failure", async () => {
  const values: string[] = [];
  await assert.rejects(
    readEventStream(
      streamResponse([encode('data: {"token":"partial"}\n\n')]),
      (data) => values.push(JSON.parse(data).token),
    ),
    /ended before completion/,
  );
  assert.deepEqual(values, ["partial"]);
});
test("A final DONE frame without a trailing newline completes", async () => {
  await readEventStream(streamResponse([encode("data: [DONE]")]), () =>
    assert.fail("DONE is not a content event"),
  );
});
test("Abort and upstream parsing failures cancel the reader", async () => {
  const controller = new AbortController();
  controller.abort();
  await assert.rejects(
    readEventStream(
      streamResponse([encode("data: [DONE]\n\n")]),
      () => {},
      controller.signal,
    ),
    { name: "AbortError" },
  );
  await assert.rejects(
    readEventStream(streamResponse([encode("data: invalid\n\n")]), (data) =>
      JSON.parse(data),
    ),
    SyntaxError,
  );
});
