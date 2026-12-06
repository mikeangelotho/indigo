import { createSignal, For, Show, onMount, onCleanup } from "solid-js";
import { Check, Plus, Trash2, X } from "lucide-solid";
import { settingsStore, settingsActions } from "~/lib/settingsStore";
import { errorMessage } from "~/lib/api";

export default function HubManager(props: { onClose: () => void }) {
  const [url, setUrl] = createSignal("");
  const [error, setError] = createSignal("");
  let panel: HTMLDivElement | undefined;
  let input: HTMLInputElement | undefined;
  onMount(() => {
    input?.focus();
    const closeOutside = (event: PointerEvent) => {
      if (panel && !panel.parentElement?.contains(event.target as Node))
        props.onClose();
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape") props.onClose();
    };
    document.addEventListener("pointerdown", closeOutside);
    document.addEventListener("keydown", escape);
    onCleanup(() => {
      document.removeEventListener("pointerdown", closeOutside);
      document.removeEventListener("keydown", escape);
    });
  });
  const add = (event: Event) => {
    event.preventDefault();
    try {
      settingsActions.addHub(url());
      setUrl("");
      setError("");
      props.onClose();
    } catch (e) {
      setError(errorMessage(e));
    }
  };
  return (
    <div
      ref={panel}
      class="hub-panel"
      role="dialog"
      aria-label="Hub connections"
    >
      <div class="section-heading">
        <h3>Hub connections</h3>
        <button
          class="icon-button"
          aria-label="Close hub connections"
          onClick={props.onClose}
        >
          <X size={17} />
        </button>
      </div>
      <p class="help-text">
        Choose the device to manage. New workers launch on the selected hub's
        machine.
      </p>
      <div class="hub-list">
        <For each={settingsStore.hubs}>
          {(hub) => (
            <div class="hub-row">
              <button
                class="hub-option"
                aria-pressed={hub === settingsStore.activeHub}
                onClick={() => {
                  settingsActions.setActiveHub(hub);
                  props.onClose();
                }}
              >
                <span class="truncate">{hub.replace(/^https?:\/\//, "")}</span>
                <Show when={hub === settingsStore.activeHub}>
                  <Check size={16} />
                </Show>
              </button>
              <Show when={settingsStore.hubs.length > 1}>
                <button
                  class="icon-button"
                  aria-label={`Remove ${hub}`}
                  onClick={() => settingsActions.removeHub(hub)}
                >
                  <Trash2 size={15} />
                </button>
              </Show>
            </div>
          )}
        </For>
      </div>
      <form onSubmit={add} class="form-stack">
        <label for="new-hub" class="label">
          Add a hub
        </label>
        <input
          ref={input}
          id="new-hub"
          class="input-field"
          value={url()}
          placeholder="http://192.168.1.50:3001"
          required
          onInput={(e) => setUrl(e.currentTarget.value)}
        />
        <Show when={error()}>
          <p class="error-text" role="alert">
            {error()}
          </p>
        </Show>
        <button class="btn-primary" type="submit">
          <Plus size={16} />
          Add and connect
        </button>
      </form>
    </div>
  );
}
