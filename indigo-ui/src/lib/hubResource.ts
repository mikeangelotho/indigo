import {
  createEffect,
  createSignal,
  onCleanup,
  untrack,
  type Accessor,
} from "solid-js";
import { settingsStore } from "./settingsStore";

interface HubResource<T> extends Accessor<T | undefined> {
  readonly loading: boolean;
  readonly error: unknown;
}

/** Keep failures in the view and never expose another hub's stale data. */
export function useHubResource<T>(
  fetcher: (hub: string, signal: AbortSignal) => Promise<T>,
): [HubResource<T>, { refetch: () => Promise<void> }] {
  const [state, setState] = createSignal<{
    hub: string;
    data?: T;
    loading: boolean;
    error?: unknown;
  }>({ hub: "", loading: true });
  let controller: AbortController | undefined;
  let generation = 0;
  const refetch = async () => {
    const hub = settingsStore.activeHub;
    const run = ++generation;
    controller?.abort();
    const activeController = new AbortController();
    controller = activeController;
    setState((previous) => ({
      hub,
      data: previous.hub === hub ? previous.data : undefined,
      loading: true,
    }));
    let timedOut = false;
    const timer = setTimeout(() => {
      timedOut = true;
      activeController.abort();
    }, 15000);
    try {
      const data = await fetcher(hub, activeController.signal);
      if (run === generation) setState({ hub, data, loading: false });
    } catch (error) {
      if (run === generation)
        setState({
          hub,
          loading: false,
          error: timedOut
            ? new Error(
                "The hub request timed out. Check the connection and try again.",
              )
            : error,
        });
    } finally {
      clearTimeout(timer);
    }
  };
  createEffect(() => {
    settingsStore.activeHub;
    untrack(() => void refetch());
    onCleanup(() => {
      generation++;
      controller?.abort();
    });
  });
  const read = (() =>
    state().hub === settingsStore.activeHub
      ? state().data
      : undefined) as HubResource<T>;
  Object.defineProperties(read, {
    loading: {
      get: () => state().hub !== settingsStore.activeHub || state().loading,
    },
    error: {
      get: () =>
        state().hub === settingsStore.activeHub ? state().error : undefined,
    },
  });
  return [read, { refetch }];
}
