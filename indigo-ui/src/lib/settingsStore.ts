import { createStore } from "solid-js/store";
import { createEffect, createRoot } from "solid-js";

interface SettingsState {
  hubs: string[];
  activeHub: string;
}
const STORAGE_KEY = "indigo-settings";
export function normalizeHubUrl(value: string): string {
  const url = new URL(
    /^https?:\/\//i.test(value.trim())
      ? value.trim()
      : `http://${value.trim()}`,
  );
  if (
    !["http:", "https:"].includes(url.protocol) ||
    url.username ||
    url.password ||
    url.search ||
    url.hash
  )
    throw new Error(
      "Use an HTTP or HTTPS hub URL without credentials, a query, or a fragment.",
    );
  return url.toString().replace(/\/+$/, "");
}
function defaultHub(): string {
  if (typeof window === "undefined") return "http://localhost:3001";
  const url = new URL(window.location.origin);
  url.port = "3001";
  return url.origin;
}
function loadState(): SettingsState {
  const fallback = { hubs: [defaultHub()], activeHub: defaultHub() };
  if (typeof window === "undefined") return fallback;
  try {
    const parsed = JSON.parse(localStorage.getItem(STORAGE_KEY) || "null");
    if (!parsed || !Array.isArray(parsed.hubs)) return fallback;
    const hubs = [
      ...new Set<string>(
        parsed.hubs
          .filter((h: unknown) => typeof h === "string")
          .flatMap((h: string) => {
            try {
              return [normalizeHubUrl(h)];
            } catch {
              return [];
            }
          }),
      ),
    ];
    if (!hubs.length) return fallback;
    return {
      hubs,
      activeHub: hubs.includes(parsed.activeHub) ? parsed.activeHub : hubs[0],
    };
  } catch {
    return fallback;
  }
}
export const [settingsStore, setSettingsStore] =
  createStore<SettingsState>(loadState());
createRoot(() =>
  createEffect(() => {
    if (typeof window !== "undefined") {
      try {
        localStorage.setItem(STORAGE_KEY, JSON.stringify(settingsStore));
      } catch {
        /* Settings remain usable if storage is unavailable. */
      }
    }
  }),
);
export const settingsActions = {
  addHub: (value: string) => {
    const url = normalizeHubUrl(value);
    if (!settingsStore.hubs.includes(url))
      setSettingsStore("hubs", (hubs) => [...hubs, url]);
    setSettingsStore("activeHub", url);
  },
  removeHub: (url: string) => {
    if (settingsStore.hubs.length <= 1) return;
    const hubs = settingsStore.hubs.filter((h) => h !== url);
    setSettingsStore("hubs", hubs);
    if (settingsStore.activeHub === url) setSettingsStore("activeHub", hubs[0]);
  },
  setActiveHub: (url: string) => {
    if (settingsStore.hubs.includes(url)) setSettingsStore("activeHub", url);
  },
};
