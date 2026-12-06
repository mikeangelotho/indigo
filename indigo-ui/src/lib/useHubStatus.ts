import { createSignal, createEffect, onCleanup } from "solid-js";
import { settingsStore } from "./settingsStore";

export function useHubStatus() {
  const [isHubOnline, setIsHubOnline] = createSignal<boolean | null>(null);
  const [checkingHub, setCheckingHub] = createSignal(false);
  let generation = 0;
  let controller: AbortController | undefined;
  const checkHubStatus = async () => {
    const run = ++generation;
    controller?.abort();
    const activeController = new AbortController();
    controller = activeController;
    const timeout = setTimeout(() => activeController.abort(), 4000);
    setCheckingHub(true);
    try {
      const response = await fetch(`${settingsStore.activeHub}/health`, {
        signal: activeController.signal,
      });
      if (run === generation) setIsHubOnline(response.ok);
    } catch {
      if (run === generation) setIsHubOnline(false);
    } finally {
      clearTimeout(timeout);
      if (run === generation) setCheckingHub(false);
    }
  };
  createEffect(() => {
    settingsStore.activeHub;
    setIsHubOnline(null);
    void checkHubStatus();
    const interval = setInterval(() => {
      if (!document.hidden) void checkHubStatus();
    }, 15000);
    onCleanup(() => {
      clearInterval(interval);
      controller?.abort();
      generation++;
    });
  });
  return { isHubOnline, checkingHub, checkHubStatus };
}
