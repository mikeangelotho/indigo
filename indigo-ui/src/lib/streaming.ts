/** Decode SSE across arbitrary UTF-8 and event boundaries, including CRLF. */
export async function readEventStream(
  response: Response,
  onData: (data: string) => void,
  signal?: AbortSignal,
): Promise<void> {
  if (!response.body)
    throw new Error("The inference server returned an empty stream.");
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";
  let completed = false;
  const dispatch = (event: string) => {
    const data = event
      .split(/\r?\n/)
      .filter((line) => line.startsWith("data:"))
      .map((line) => line.slice(5).replace(/^ /, ""))
      .join("\n");
    if (!data) return;
    if (data.trim() === "[DONE]") {
      completed = true;
      return;
    }
    onData(data);
  };
  const drain = () => {
    let match: RegExpExecArray | null;
    while ((match = /\r?\n\r?\n/.exec(buffer))) {
      dispatch(buffer.slice(0, match.index));
      buffer = buffer.slice(match.index + match[0].length);
      if (completed) return;
    }
  };
  try {
    while (!completed) {
      if (signal?.aborted)
        throw new DOMException("Generation stopped", "AbortError");
      const chunk = await reader.read();
      if (chunk.done) {
        buffer += decoder.decode();
        drain();
        if (buffer.trim()) dispatch(buffer);
        break;
      }
      buffer += decoder.decode(chunk.value, { stream: true });
      drain();
    }
    if (!completed)
      throw new Error(
        "The inference stream ended before completion. Your partial response has been kept.",
      );
  } finally {
    await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}
