import {
  createMemo,
  createSignal,
  createEffect,
  For,
  Show,
  onCleanup,
} from "solid-js";
import { Bot, Check, Edit2, User } from "lucide-solid";
import type { Message } from "~/lib/chatTypes";
import { sanitizeMarkdown } from "~/lib/secureHtml";
import CopyButton from "~/components/CopyButton";

export default function MessageItem(props: {
  message: Message;
  isStreaming?: boolean;
  onEdit?: (text: string) => void;
}) {
  const [editing, setEditing] = createSignal(false);
  const [draft, setDraft] = createSignal("");
  const [rendered, setRendered] = createSignal("");
  let pendingText = "";
  let renderTimer: ReturnType<typeof setTimeout> | undefined;
  onCleanup(() => clearTimeout(renderTimer));
  const text = () =>
    typeof props.message.content === "string"
      ? props.message.content
      : props.message.content
          .filter((part) => part.type === "text")
          .map((part) => (part as { text: string }).text)
          .join("\n");
  // Markdown is refreshed at most ten times per second while tokens arrive.
  createEffect(() => {
    const value = text();
    pendingText = value;
    if (!props.isStreaming) {
      clearTimeout(renderTimer);
      renderTimer = undefined;
      setRendered(value);
      return;
    }
    if (!renderTimer)
      renderTimer = setTimeout(() => {
        renderTimer = undefined;
        setRendered(pendingText);
      }, 100);
  });
  const parsed = createMemo(() => {
    const value = rendered();
    const match = value.match(
      /<(think|thought|reasoning)>([\s\S]*?)(?:<\/\1>|$)/i,
    );
    return {
      thought: match?.[2]?.trim(),
      content: match ? value.replace(match[0], "").trim() : value,
    };
  });
  const html = createMemo(() => sanitizeMarkdown(parsed().content));
  return (
    <article class="message-item">
      <span
        class={`message-avatar ${props.message.role === "user" ? "user" : ""}`}
        aria-hidden="true"
      >
        {props.message.role === "user" ? <User size={16} /> : <Bot size={17} />}
      </span>
      <div class="message-body">
        <div class="message-meta">
          <strong>{props.message.role === "user" ? "You" : "Indigo"}</strong>
          <div class="message-actions">
            <CopyButton text={text()} label="Copy message" />
            <Show
              when={
                props.onEdit &&
                props.message.role === "user" &&
                !props.isStreaming
              }
            >
              <button
                class="icon-button"
                aria-label="Edit message"
                onClick={() => {
                  setDraft(text());
                  setEditing(true);
                }}
              >
                <Edit2 size={14} />
              </button>
            </Show>
          </div>
        </div>
        <Show
          when={props.message.attachments?.some(
            (a) => a.url && a.type === "image",
          )}
        >
          <div class="button-row">
            <For
              each={props.message.attachments?.filter(
                (a) => a.url && a.type === "image",
              )}
            >
              {(attachment) => (
                <img
                  src={attachment.url}
                  alt={attachment.name}
                  style="max-width: 240px; max-height: 200px; border-radius: 9px"
                />
              )}
            </For>
          </div>
        </Show>
        <Show
          when={editing()}
          fallback={
            <>
              <Show when={parsed().thought}>
                <details class="reasoning-block">
                  <summary>Model reasoning</summary>
                  <pre>{parsed().thought}</pre>
                </details>
              </Show>
              <Show when={props.message.toolCalls?.length}>
                <For each={props.message.toolCalls}>
                  {(tool) => (
                    <details class="reasoning-block">
                      <summary>
                        {tool.function_name} · {tool.status || "pending"}
                      </summary>
                      <pre>{tool.arguments}</pre>
                      <Show when={tool.result}>
                        <pre>{tool.result}</pre>
                      </Show>
                    </details>
                  )}
                </For>
              </Show>
              <Show
                when={parsed().content && parsed().content !== "..."}
                fallback={
                  <Show when={props.isStreaming}>
                    <span class="help-text" role="status">
                      <span
                        class="spinner"
                        style="vertical-align: middle; margin-right: 8px"
                      />
                      {parsed().thought
                        ? "Thinking…"
                        : "Waiting for the model…"}
                    </span>
                  </Show>
                }
              >
                <div class="message-content" innerHTML={html()} />
              </Show>
            </>
          }
        >
          <textarea
            aria-label="Edit your message"
            class="input-field"
            rows={4}
            value={draft()}
            onInput={(e) => setDraft(e.currentTarget.value)}
          />
          <div
            class="button-row"
            style="justify-content: flex-end; margin-top: 10px"
          >
            <button class="btn-secondary" onClick={() => setEditing(false)}>
              Cancel
            </button>
            <button
              class="btn-primary"
              onClick={() => {
                props.onEdit?.(draft());
                setEditing(false);
              }}
            >
              <Check size={14} />
              Save and regenerate
            </button>
          </div>
        </Show>
      </div>
    </article>
  );
}
