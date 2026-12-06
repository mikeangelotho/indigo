import { settingsStore } from "./settingsStore";

export function apiUrl(path: string, hub = settingsStore.activeHub): string {
  return `${hub.replace(/\/$/, "")}${path}`;
}
export async function responseError(response: Response): Promise<Error> {
  const body = await response.text();
  let message = body;
  try {
    const json = JSON.parse(body);
    message = json.error?.message || json.error || json.message || body;
  } catch {
    /* Plain-text errors are also valid. */
  }
  return new Error(
    typeof message === "string" && message
      ? message.slice(0, 2000)
      : `Request failed (${response.status})`,
  );
}
export async function hubRequest<T>(
  path: string,
  options: RequestInit = {},
  hub = settingsStore.activeHub,
): Promise<T> {
  const response = await fetch(apiUrl(path, hub), {
    ...options,
    signal: options.signal || AbortSignal.timeout(15000),
  });
  if (!response.ok) throw await responseError(response);
  if (response.status === 204) return undefined as T;
  const body = await response.text();
  return (body ? JSON.parse(body) : undefined) as T;
}
export const errorMessage = (error: unknown) =>
  error instanceof Error ? error.message : String(error);
