/**
 * gpui-webview host runtime (T9).
 *
 * Thin adapter replacing the `@tauri-apps/*` packages when the OpenBitFun web
 * UI runs inside a gpui-webview host. The transport is wry's native IPC
 * channel (`window.ipc.postMessage`, installed by lb-wry) and the host's
 * `dtk:response` / `dtk:event` CustomEvent replies. There is no Tauri runtime
 * here: no `__TAURI_INTERNALS__`, no macros, no protocol emulation.
 *
 * Wire protocol (see dtk-gpui `webview/src/bridge/capability.rs`):
 *   request : `{id, method, params}` (JSON string over window.ipc.postMessage)
 *   reply   : `dtk:response` CustomEvent, detail `{id, result}` | `{id, error}`
 *   events  : `dtk:event` CustomEvent, detail `{event, payload}`
 *
 * The adapter only knows this protocol; the host maps commands to its own
 * backend. It is inert outside a gpui host (returns rejected promises / no-op
 * subscriptions) so the same bundle still runs in a plain browser.
 */

type HostWindow = Window & {
  ipc?: { postMessage(message: string): void };
};

export function hasGpuiHost(): boolean {
  if (typeof window === 'undefined') return false;
  return typeof (window as HostWindow).ipc?.postMessage === 'function';
}

type Pending = {
  resolve(value: unknown): void;
  reject(error: Error): void;
};

let requestSeq = 0;
const pending = new Map<number, Pending>();
let repliesInstalled = false;

/**
 * The sole key of the acknowledgement the host answers a deferred command
 * with: the command runs off the UI thread, so the first reply only carries
 * the token the real outcome arrives under.
 */
const DEFERRED_REPLY_KEY = '__gpuiHostDeferred__';

/**
 * Host → page delivery of a deferred reply (`{token, result}` or
 * `{token, error}`). A transport control event, never a product event.
 */
export const INVOKE_RESULT_EVENT = 'host:invoke-result';

const deferredReplies = new Map<number, Pending>();
let deferredListenerInstalled = false;

function toError(value: unknown): Error {
  if (value instanceof Error) return value;
  if (typeof value === 'string') return new Error(value);
  try {
    return new Error(JSON.stringify(value));
  } catch {
    return new Error(String(value));
  }
}

function isToken(value: unknown): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
}

/** A reply whose only content is the deferred token; any other shape is a result. */
function deferredTokenOf(value: unknown): number | undefined {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return undefined;
  const record = value as Record<string, unknown>;
  const keys = Object.keys(record);
  if (keys.length !== 1 || keys[0] !== DEFERRED_REPLY_KEY) return undefined;
  return isToken(record[DEFERRED_REPLY_KEY]) ? record[DEFERRED_REPLY_KEY] : undefined;
}

function installReplyListener(): void {
  if (repliesInstalled || typeof window === 'undefined') return;
  repliesInstalled = true;
  window.addEventListener('dtk:response', event => {
    const detail = (event as CustomEvent).detail as
      | { id?: unknown; result?: unknown; error?: unknown }
      | undefined;
    if (!detail || typeof detail !== 'object') return;
    const id = typeof detail.id === 'number' ? detail.id : Number(detail.id);
    const entry = pending.get(id);
    if (!entry) return;
    pending.delete(id);
    // `result: null` is a valid reply; only the presence of `error` matters.
    if (Object.prototype.hasOwnProperty.call(detail, 'error')) {
      entry.reject(toError(detail.error));
      return;
    }
    // The host took the command to a worker thread: hold this promise until
    // the outcome event names the token.
    const token = deferredTokenOf(detail.result);
    if (token !== undefined) {
      installDeferredListener();
      deferredReplies.set(token, entry);
      return;
    }
    entry.resolve(detail.result);
  });
}

/**
 * Register the outcome handler before the host can finish the background
 * command. The host delivers this event without a subscription, so the
 * handler must exist by the time the acknowledgement was processed.
 */
function installDeferredListener(): void {
  if (deferredListenerInstalled) return;
  deferredListenerInstalled = true;
  let group = listeners.get(INVOKE_RESULT_EVENT);
  if (!group) {
    group = new Set();
    listeners.set(INVOKE_RESULT_EVENT, group);
  }
  installEventListener();
  group.add(payload => {
    const detail = payload as { token?: unknown; result?: unknown; error?: unknown } | undefined;
    if (!detail || !isToken(detail.token)) return;
    const entry = deferredReplies.get(detail.token);
    if (!entry) return;
    deferredReplies.delete(detail.token);
    if (Object.prototype.hasOwnProperty.call(detail, 'error')) {
      entry.reject(toError(detail.error));
    } else {
      entry.resolve(detail.result);
    }
  });
}

/** Post one host request; resolves with the host reply. */
export function invokeHost<T = unknown>(method: string, params?: unknown): Promise<T> {
  if (!hasGpuiHost()) {
    return Promise.reject(
      new Error('gpui-host: window.ipc unavailable (not running inside the gpui-webview host)'),
    );
  }
  installReplyListener();
  const id = ++requestSeq;
  return new Promise<T>((resolve, reject) => {
    pending.set(id, { resolve: resolve as (value: unknown) => void, reject });
    try {
      (window as HostWindow).ipc!.postMessage(JSON.stringify({ id, method, params }));
    } catch (error) {
      pending.delete(id);
      reject(toError(error));
    }
  });
}

export type UnlistenFn = () => void;

type HostListener = (payload: unknown) => void;

const listeners = new Map<string, Set<HostListener>>();
let eventsInstalled = false;

function installEventListener(): void {
  if (eventsInstalled || typeof window === 'undefined') return;
  eventsInstalled = true;
  window.addEventListener('dtk:event', event => {
    const detail = (event as CustomEvent).detail as
      | { event?: unknown; payload?: unknown }
      | undefined;
    if (!detail || typeof detail.event !== 'string') return;
    const group = listeners.get(detail.event);
    if (!group) return;
    for (const listener of [...group]) {
      try {
        listener(detail.payload);
      } catch {
        // A listener must not break delivery to the others.
      }
    }
  });
}

/** Subscribe to a host-pushed event (Tauri `listen` shape: `{event, id, payload}`). */
export function listenHost(event: string, handler: (payload: unknown) => void): Promise<UnlistenFn> {
  installEventListener();
  let group = listeners.get(event);
  if (!group) {
    group = new Set();
    listeners.set(event, group);
  }
  group.add(handler);
  // Tell the host the page is interested; failures only cost host-side pushes.
  void invokeHost('event.listen', { event }).catch(() => {});
  return Promise.resolve(() => {
    group!.delete(handler);
    if (group!.size === 0) listeners.delete(event);
  });
}

/** Deliver locally (Tauri emits to listeners in the same window too) and to the host. */
export function emitHost(event: string, payload?: unknown): Promise<void> {
  const group = listeners.get(event);
  if (group) {
    for (const listener of [...group]) {
      try {
        listener(payload);
      } catch {
        // ignore
      }
    }
  }
  return invokeHost('event.emit', { event, payload }).then(
    () => undefined,
    () => undefined,
  );
}
