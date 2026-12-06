# External clients and tools

Indigo supplies inference. Your application or agent harness supplies tools, executes them, and appends their results to the next request.

## Connect

Use an OpenAI-compatible **Chat Completions** provider with base URL `http://localhost:3001/v1`. Run a worker first and select an exact ID from `GET /v1/models`. Indigo currently has no API-key validation; if your client requires a nonempty key, a placeholder is sufficient for a trusted local connection. This does not enable authentication. Responses-only clients need a separate adapter.

Example using the OpenAI Python SDK against Indigo:

```python
from openai import OpenAI

client = OpenAI(base_url="http://localhost:3001/v1", api_key="local")
model = client.models.list().data[0].id
stream = client.chat.completions.create(
    model=model,
    messages=[{"role": "user", "content": "Explain how this GPU pool works."}],
    max_tokens=512,
    stream=True,
)
for event in stream:
    if event.choices:
        print(event.choices[0].delta.content or "", end="", flush=True)
```

## Tool cycle

1. Send function definitions in `tools`, with `tool_choice` when needed.
2. Receive native `tool_calls` and `finish_reason: "tool_calls"`.
3. Have the harness validate/authorize and execute the calls.
4. Append the assistant tool-call message and a `role: "tool"` result with the matching `tool_call_id`.
5. Send the expanded history for the next model turn.

Use a capable llama-server/external backend for native function calling, JSON schemas, multimodal input, and reasoning. The embedded runtime rejects those unsupported capabilities rather than pretending to execute a call. Ordinary generated JSON stays model text.

MCP servers connect to the harness using its supported transport and permissions. Indigo's previous `/v1/mcp-servers` registration only stored configuration and did not establish a real MCP connection. That surface is deprecated and now reports the limitation explicitly. Indigo inference neither advertises host filesystem/shell tools nor turns arbitrary generated text into operating-system actions.

For the native request/stream contract, see the [OpenAI Chat Completions specification](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create) and [streaming events](https://developers.openai.com/api/reference/resources/chat/subresources/completions/streaming-events). Backend support determines which optional fields are honored.
