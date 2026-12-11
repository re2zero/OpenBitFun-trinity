/** Drop-in for `@tauri-apps/api/event` on the gpui-webview host. */
import { emitHost, listenHost, type UnlistenFn } from '../runtime';

export type { UnlistenFn };

export interface Event<T> {
  /** Event name. */
  event: string;
  /** Monotonic id assigned by the emitter side (0 for host pushes). */
  id: number;
  payload: T;
}

let eventId = 0;

export async function listen<T>(
  event: string,
  handler: (event: Event<T>) => void,
): Promise<UnlistenFn> {
  const id = ++eventId;
  return listenHost(event, payload => {
    handler({ event, id, payload: payload as T });
  });
}

export async function once<T>(
  event: string,
  handler: (event: Event<T>) => void,
): Promise<UnlistenFn> {
  let unlisten: UnlistenFn | null = null;
  unlisten = await listen<T>(event, fired => {
    unlisten?.();
    handler(fired);
  });
  return unlisten;
}

/** Emit to every window; the host echoes back to this page's listeners. */
export async function emit(event: string, payload?: unknown): Promise<void> {
  await emitHost(event, payload);
}

/** Window-targeted emit. The gpui host is single-window: target is ignored. */
export async function emitTo(
  _target: string | { kind: string; label: string },
  event: string,
  payload?: unknown,
): Promise<void> {
  await emitHost(event, payload);
}

export async function emitToAny(event: string, payload?: unknown): Promise<void> {
  await emitHost(event, payload);
}
