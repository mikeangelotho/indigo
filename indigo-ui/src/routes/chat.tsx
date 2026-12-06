import {
  createEffect,
  createMemo,
  createSignal,
  For,
  Show,
  onCleanup,
  onMount,
  untrack,
} from "solid-js";
import { A } from "@solidjs/router";
import {
  ArrowUpRight,
  MessageSquare,
  Plus,
  Send,
  Settings2,
  Square,
  TriangleAlert,
} from "lucide-solid";
import { settingsStore } from "~/lib/settingsStore";
import { apiUrl, errorMessage, hubRequest, responseError } from "~/lib/api";
import { readEventStream } from "~/lib/streaming";
import type { OpenAIModel } from "~/lib/types";
import type { Message } from "~/lib/chatTypes";
import { generateUUID } from "~/lib/utils";
import MessageItem from "~/components/Chat/MessageItem";
import { useHubResource } from "~/lib/hubResource";

const storageKey = (hub: string, model: string) =>
  `indigo-playground:${hub}:${model}`;
function restoreChat(key: string): Message[] {
  try {
    const value = JSON.parse(localStorage.getItem(key) || "[]");
    return Array.isArray(value)
      ? value
          .filter(
            (m) =>
              m &&
              typeof m.id === "string" &&
              ["user", "assistant"].includes(m.role) &&
              typeof m.content === "string" &&
              typeof m.timestamp === "number",
          )
          .slice(-100)
      : [];
  } catch {
    return [];
  }
}
export default function Playground() {
  const [models, { refetch }] = useHubResource((hub, signal) =>
    hubRequest<{ data: OpenAIModel[] }>("/v1/models", { signal }, hub),
  );
  const [model, setModel] = createSignal("");
  const [messages, setMessages] = createSignal<Message[]>([]);
  const [input, setInput] = createSignal("");
  const [loading, setLoading] = createSignal(false);
  const [error, setError] = createSignal("");
  const [settingsOpen, setSettingsOpen] = createSignal(false);
  const [temperature, setTemperature] = createSignal(0.7);
  const [maxTokens, setMaxTokens] = createSignal(2048);
  const [systemPrompt, setSystemPrompt] = createSignal("");
  const [ready, setReady] = createSignal(false);
  const [elapsed, setElapsed] = createSignal<number | null>(null);
  let controller: AbortController | undefined;
  let scroll: HTMLDivElement | undefined;
  let textArea: HTMLTextAreaElement | undefined;
  let followOutput = true;
  let requestId = 0;
  const available = createMemo(() => models()?.data || []);
  const canSend = () =>
    ready() &&
    model() &&
    !models.loading &&
    !models.error &&
    !loading() &&
    available().some((m) => m.id === model());
  const persist = (
    hub = settingsStore.activeHub,
    selected = model(),
    history = messages(),
  ) => {
    if (!ready() || !selected) return;
    try {
      localStorage.setItem(
        storageKey(hub, selected),
        JSON.stringify(history.slice(-100)),
      );
    } catch {
      setError(
        "Browser storage is unavailable or full. This conversation will remain in memory for this session.",
      );
    }
  };
  onMount(() => {
    setReady(true);
    const timer = setInterval(() => {
      if (!document.hidden && !loading() && !models.loading) void refetch();
    }, 15000);
    onCleanup(() => clearInterval(timer));
  });
  createEffect(() => {
    const list = available();
    if (!list.length) return;
    untrack(() => {
      if (!list.some((m) => m.id === model())) setModel(list[0].id);
    });
  });
  createEffect(() => {
    const hub = settingsStore.activeHub;
    const selected = model();
    const mounted = ready();
    untrack(() => {
      requestId++;
      controller?.abort();
      controller = undefined;
      setLoading(false);
      setError("");
      setElapsed(null);
      setMessages(
        mounted && selected ? restoreChat(storageKey(hub, selected)) : [],
      );
      followOutput = true;
    });
  });
  createEffect(() => {
    messages();
    if (scroll && followOutput)
      queueMicrotask(() => scroll?.scrollTo({ top: scroll.scrollHeight }));
  });
  onCleanup(() => {
    controller?.abort();
    requestId++;
  });
  const stop = () => {
    controller?.abort();
  };
  const generate = async (history: Message[]) => {
    if (!canSend()) return;
    const run = ++requestId;
    const hub = settingsStore.activeHub;
    const selected = model();
    const start = performance.now();
    const activeController = new AbortController();
    controller = activeController;
    const assistant: Message = {
      id: generateUUID(),
      role: "assistant",
      content: "",
      timestamp: Date.now(),
    };
    setMessages([...history, assistant]);
    setLoading(true);
    setError("");
    setElapsed(null);
    followOutput = true;
    let output = "";
    let buffer = "";
    let flushTimer: ReturnType<typeof setTimeout> | undefined;
    let idleTimer: ReturnType<typeof setTimeout> | undefined;
    let timedOut = false;
    const touch = () => {
      clearTimeout(idleTimer);
      idleTimer = setTimeout(() => {
        timedOut = true;
        activeController.abort();
      }, 120000);
    };
    const flush = () => {
      clearTimeout(flushTimer);
      flushTimer = undefined;
      if (!buffer || run !== requestId) return;
      output += buffer;
      buffer = "";
      setMessages((current) =>
        current.map((m) =>
          m.id === assistant.id ? { ...m, content: output } : m,
        ),
      );
    };
    touch();
    try {
      const response = await fetch(apiUrl("/v1/chat/completions", hub), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        signal: activeController.signal,
        body: JSON.stringify({
          model: selected,
          messages: [
            ...(systemPrompt().trim()
              ? [{ role: "system", content: systemPrompt().trim() }]
              : []),
            ...history.map((m) => ({ role: m.role, content: m.content })),
          ],
          stream: true,
          temperature: temperature(),
          max_tokens: maxTokens(),
        }),
      });
      if (!response.ok) throw await responseError(response);
      if (
        !(response.headers.get("content-type") || "").includes(
          "text/event-stream",
        )
      )
        throw new Error("The hub did not return an event stream.");
      await readEventStream(
        response,
        (payload) => {
          touch();
          const chunk = JSON.parse(payload);
          if (chunk.error)
            throw new Error(chunk.error.message || String(chunk.error));
          const delta = chunk.choices?.[0]?.delta;
          if (typeof delta?.content === "string") {
            buffer += delta.content;
            if (!flushTimer) flushTimer = setTimeout(flush, 50);
          }
        },
        activeController.signal,
      );
      flush();
    } catch (e) {
      flush();
      if (run === requestId) {
        if (timedOut)
          setError(
            "The model did not respond for two minutes. Check the worker's health and try again.",
          );
        else if (!activeController.signal.aborted) setError(errorMessage(e));
      }
    } finally {
      clearTimeout(flushTimer);
      clearTimeout(idleTimer);
      if (run === requestId) {
        if (!output)
          setMessages((current) =>
            current.filter((m) => m.id !== assistant.id),
          );
        setLoading(false);
        controller = undefined;
        setElapsed((performance.now() - start) / 1000);
        persist(hub, selected);
      }
    }
  };
  const send = (text = input()) => {
    if (!text.trim() || !canSend()) return;
    const history = [
      ...messages(),
      {
        id: generateUUID(),
        role: "user" as const,
        content: text.trim(),
        timestamp: Date.now(),
      },
    ];
    setInput("");
    if (textArea) textArea.style.height = "auto";
    persist(settingsStore.activeHub, model(), history);
    void generate(history);
  };
  const newChat = () => {
    if (loading()) return;
    if (
      messages().length &&
      !window.confirm(
        "Clear this playground conversation? This removes its saved history for this model.",
      )
    )
      return;
    setMessages([]);
    setError("");
    setElapsed(null);
    persist();
    textArea?.focus();
  };
  const edit = (index: number, text: string) => {
    if (!canSend() || !text.trim()) return;
    const history = messages()
      .slice(0, index + 1)
      .map((m, i) => (i === index ? { ...m, content: text.trim() } : m));
    persist(settingsStore.activeHub, model(), history);
    void generate(history);
  };
  return (
    <main class="playground">
      <header class="playground-header">
        <div>
          <h1>Inference playground</h1>
          <p>Test an online model through your hub's client API.</p>
        </div>
        <div class="button-row">
          <button class="btn-secondary" disabled={loading()} onClick={newChat}>
            <Plus size={14} />
            New chat
          </button>
          <A
            class="icon-button"
            href="/connect"
            aria-label="Connect an external client"
          >
            <ArrowUpRight size={18} />
          </A>
        </div>
      </header>
      <div class="playground-toolbar">
        <label class="label" for="chat-model" style="margin: 0">
          Model
        </label>
        <select
          id="chat-model"
          class="input-field"
          value={model()}
          disabled={loading()}
          onChange={(e) => setModel(e.currentTarget.value)}
        >
          <Show when={!available().length}>
            <option value="">
              {models.loading ? "Loading models…" : "No online models"}
            </option>
          </Show>
          <For each={available().map((m) => m.id)}>
            {(id) => <option value={id}>{id}</option>}
          </For>
        </select>
        <button
          class="btn-secondary"
          onClick={() => refetch()}
          disabled={models.loading || loading()}
        >
          Refresh
        </button>
        <button
          class="icon-button"
          aria-label="Generation settings"
          aria-expanded={settingsOpen()}
          onClick={() => setSettingsOpen(!settingsOpen())}
        >
          <Settings2 size={17} />
        </button>
        <span class="help-text" style="margin-left: auto">
          {loading()
            ? "Generating…"
            : elapsed() !== null
              ? `${elapsed()!.toFixed(1)}s response`
              : "Chat Completions"}
        </span>
      </div>
      <Show when={settingsOpen()}>
        <div class="chat-settings panel panel-pad">
          <div class="field-pair">
            <div>
              <label for="temperature" class="label">
                Temperature
              </label>
              <input
                id="temperature"
                class="input-field"
                type="number"
                min="0"
                max="2"
                step="0.1"
                value={temperature()}
                disabled={loading()}
                onChange={(e) => {
                  const value = e.currentTarget.valueAsNumber;
                  if (Number.isFinite(value))
                    setTemperature(Math.max(0, Math.min(2, value)));
                }}
              />
            </div>
            <div>
              <label for="max-tokens" class="label">
                Max output tokens
              </label>
              <input
                id="max-tokens"
                class="input-field"
                type="number"
                min="1"
                max="32768"
                value={maxTokens()}
                disabled={loading()}
                onChange={(e) => {
                  const value = e.currentTarget.valueAsNumber;
                  if (Number.isFinite(value))
                    setMaxTokens(
                      Math.max(1, Math.min(32768, Math.round(value))),
                    );
                }}
              />
            </div>
            <div>
              <label for="system-prompt" class="label">
                System instruction <span class="help-text">optional</span>
              </label>
              <input
                id="system-prompt"
                class="input-field"
                value={systemPrompt()}
                disabled={loading()}
                placeholder="You are a helpful assistant."
                onInput={(e) => setSystemPrompt(e.currentTarget.value)}
              />
            </div>
          </div>
        </div>
      </Show>
      <div
        class="chat-scroll custom-scrollbar"
        ref={scroll}
        onScroll={(e) => {
          const el = e.currentTarget;
          followOutput = el.scrollHeight - el.scrollTop - el.clientHeight < 100;
        }}
      >
        <div class="chat-messages">
          <Show when={models.error}>
            <div class="notice error" role="alert">
              <TriangleAlert size={17} />
              <p>Could not load online models. {errorMessage(models.error)}</p>
              <button class="btn-secondary" onClick={() => refetch()}>
                Retry
              </button>
            </div>
          </Show>
          <Show when={error()}>
            <div class="notice error" role="alert">
              <TriangleAlert size={17} />
              <p>{error()}</p>
              <Show when={canSend() && messages().at(-1)?.role === "user"}>
                <button
                  class="btn-secondary"
                  onClick={() => generate(messages())}
                >
                  Retry
                </button>
              </Show>
            </div>
          </Show>
          <Show when={!messages().length}>
            <div class="chat-empty">
              <span class="empty-icon">
                <MessageSquare size={29} />
              </span>
              <h2>Meet your local model.</h2>
              <p>
                {available().length
                  ? "Start a conversation, compare a response, or check that your worker is ready for your harness."
                  : "Launch a worker and wait for it to come online. Your available models will appear above."}
              </p>
              <Show
                when={available().length}
                fallback={
                  <A class="btn-primary" href="/nodes" style="margin-top: 22px">
                    Launch a worker <ArrowUpRight size={14} />
                  </A>
                }
              >
                <div class="suggestions">
                  <button
                    disabled={!canSend()}
                    onClick={() =>
                      send(
                        "Explain what a distributed inference hub does in three clear sentences.",
                      )
                    }
                  >
                    Explain distributed inference
                  </button>
                  <button
                    disabled={!canSend()}
                    onClick={() =>
                      send(
                        "Write a short Python function that checks whether a string is a palindrome.",
                      )
                    }
                  >
                    Try a small coding task
                  </button>
                </div>
              </Show>
            </div>
          </Show>
          <For each={messages()}>
            {(message, index) => (
              <MessageItem
                message={message}
                isStreaming={
                  loading() &&
                  index() === messages().length - 1 &&
                  message.role === "assistant"
                }
                onEdit={
                  message.role === "user" && !loading()
                    ? (text) => edit(index(), text)
                    : undefined
                }
              />
            )}
          </For>
        </div>
      </div>
      <form
        class="composer"
        onSubmit={(event) => {
          event.preventDefault();
          send();
        }}
      >
        <div class="composer-inner">
          <div class="composer-row">
            <textarea
              ref={textArea}
              aria-label="Message to model"
              placeholder={
                available().length
                  ? "Message your model…"
                  : "Launch a worker to start chatting…"
              }
              rows={1}
              value={input()}
              disabled={!canSend()}
              onInput={(e) => {
                setInput(e.currentTarget.value);
                e.currentTarget.style.height = "auto";
                e.currentTarget.style.height = `${Math.min(e.currentTarget.scrollHeight, 180)}px`;
              }}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
                  e.preventDefault();
                  send();
                }
              }}
            />
            <Show
              when={loading()}
              fallback={
                <button
                  class="btn-primary"
                  type="submit"
                  aria-label="Send message"
                  disabled={!canSend() || !input().trim()}
                >
                  <Send size={17} />
                </button>
              }
            >
              <button
                class="btn-secondary"
                type="button"
                aria-label="Stop generation"
                onClick={stop}
              >
                <Square size={17} />
              </button>
            </Show>
          </div>
        </div>
        <div class="composer-footer">
          <span>Saved in this browser · scoped to this hub and model</span>
          <span>Enter to send · Shift + Enter for a new line</span>
        </div>
      </form>
    </main>
  );
}
