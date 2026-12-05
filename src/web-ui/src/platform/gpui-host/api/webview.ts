/**
 * Drop-in for `@tauri-apps/api/webview` on the gpui-webview host.
 *
 * The gpui host embeds the app page in one native webview of the main window
 * (`getCurrentWebview`). The embedded browser scene additionally creates
 * native child webviews over the page: the host maps those onto its
 * `browser_webview_*` commands and the Tauri webview-handle plugin methods
 * (`plugin:webview|get_all_webviews` / `webview_close|hide|show`,
 * `set_webview_focus`). A label the host does not know resolves to `null`, so
 * a panel can detect a stale handle instead of talking to a dead native view.
 */
import { invokeHost, type UnlistenFn } from '../runtime';
import { invoke } from './core';

/** The host-injected label of the webview that runs this page (r7 T17). */
function resolveWebviewLabel(): string {
  if (typeof window === 'undefined') return 'main';
  const injected = (window as unknown as { __OPENBITFUN_WINDOW_LABEL__?: unknown })
    .__OPENBITFUN_WINDOW_LABEL__;
  return typeof injected === 'string' && injected.length > 0 ? injected : 'main';
}

export interface DragDropEvent {
  type: 'enter' | 'over' | 'drop' | 'leave';
  paths?: string[];
  position?: { x: number; y: number };
}

export interface CurrentWebview {
  label: string;
  setFocus(): Promise<void>;
  onDragDropEvent(handler: (event: { payload: DragDropEvent }) => void): Promise<UnlistenFn>;
}

const current: CurrentWebview = {
  label: resolveWebviewLabel(),
  setFocus: () => invokeHost('webview.setFocus'),
  onDragDropEvent: async handler => {
    const { listen } = await import('./event');
    return listen<DragDropEvent>('webview:drag-drop', fired => handler({ payload: fired.payload }));
  },
};

export function getCurrentWebview(): CurrentWebview {
  return current;
}

/** Tauri's options object for `new Webview(window, label, options)`. */
export interface WebviewOptions {
  url?: string;
  x?: number;
  y?: number;
  width?: number;
  height?: number;
  /** Presentation lifecycle metadata used by the built-in browser scene. */
  openRequestId?: string;
  conversationId?: string;
  /** Internal Tauri flag: build the facade without creating a native view. */
  skip?: boolean;
}

interface WebviewInfo {
  label: string;
  windowLabel?: string;
}

interface WebviewEvent {
  event: string;
  id: number;
  payload: unknown;
}

type WebviewEventHandler = (event: WebviewEvent) => void;

/** `tauri://created` / `tauri://error` are emitted by the facade itself. */
const LOCAL_EVENTS = ['tauri://created', 'tauri://error'] as const;

function toError(value: unknown): Error {
  if (value instanceof Error) return value;
  if (typeof value === 'string') return new Error(value);
  return new Error(String(value));
}

/**
 * A handle to one native webview of the main window. The embedded browser
 * scene reaches this through `browser_webview_create` + `Webview.getByLabel`;
 * the constructor maps directly onto the same native child creation.
 */
export class WebviewImpl {
  readonly label: string;
  readonly window: { label: string };
  private readonly listeners = new Map<string, Set<WebviewEventHandler>>();
  private localEventSeq = 0;
  /** Settles when the native child exists (immediately for `skip`). */
  readonly created: Promise<void>;

  constructor(
    windowLike: { label?: string } | undefined,
    label: string,
    options?: WebviewOptions,
  ) {
    this.label = label;
    this.window = { label: windowLike?.label ?? 'main' };
    if (options?.skip) {
      this.created = Promise.resolve();
      return;
    }
    const request = {
      label,
      url: options?.url,
      x: options?.x ?? 0,
      y: options?.y ?? 0,
      width: options?.width ?? 800,
      height: options?.height ?? 600,
      openRequestId: options?.openRequestId,
      conversationId: options?.conversationId,
    };
    this.created = invoke('browser_webview_create', { request }).then(
      () => {
        this.emitLocal('tauri://created', null);
      },
      (error: unknown) => {
        this.emitLocal('tauri://error', toError(error).message);
      },
    );
  }

  /**
   * Gets the Webview for the associated label, or null when the host has no
   * native view with that label (the panel's stale-handle path).
   */
  static async getByLabel(label: string): Promise<WebviewImpl | null> {
    if (label === current.label) {
      return new WebviewImpl({ label: 'main' }, label, { skip: true });
    }
    const views = await invokeHost<WebviewInfo[]>('plugin:webview|get_all_webviews').catch(
      () => [] as WebviewInfo[],
    );
    const found = Array.isArray(views) ? views.find(view => view && view.label === label) : undefined;
    return found
      ? new WebviewImpl({ label: found.windowLabel ?? 'main' }, found.label, { skip: true })
      : null;
  }

  /** All webviews the host currently knows (the app page plus browser children). */
  static async getAll(): Promise<WebviewImpl[]> {
    const views = await invokeHost<WebviewInfo[]>('plugin:webview|get_all_webviews').catch(
      () => [] as WebviewInfo[],
    );
    if (!Array.isArray(views)) return [];
    return views
      .filter(view => view && typeof view.label === 'string')
      .map(view => new WebviewImpl({ label: view.windowLabel ?? 'main' }, view.label, { skip: true }));
  }

  static getCurrent(): WebviewImpl {
    return new WebviewImpl({ label: 'main' }, current.label, { skip: true });
  }

  async listen(event: string, handler: WebviewEventHandler): Promise<UnlistenFn> {
    if ((LOCAL_EVENTS as readonly string[]).includes(event)) {
      return this.addLocalListener(event, handler);
    }
    const { listen } = await import('./event');
    return listen(event, fired => handler({ event, id: fired.id, payload: fired.payload }));
  }

  async once(event: string, handler: WebviewEventHandler): Promise<UnlistenFn> {
    const unlisten = await this.listen(event, fired => {
      unlisten();
      handler(fired);
    });
    return unlisten;
  }

  async emit(event: string, payload?: unknown): Promise<void> {
    if ((LOCAL_EVENTS as readonly string[]).includes(event)) {
      for (const handler of [...(this.listeners.get(event) ?? [])]) {
        handler({ event, id: -1, payload });
      }
      return;
    }
    const { emit } = await import('./event');
    await emit(event, payload);
  }

  async close(): Promise<void> {
    await invokeHost('plugin:webview|webview_close', { label: this.label });
  }

  async hide(): Promise<void> {
    await invokeHost('plugin:webview|webview_hide', { label: this.label });
  }

  async show(): Promise<void> {
    await invokeHost('plugin:webview|webview_show', { label: this.label });
  }

  async setFocus(): Promise<void> {
    await invokeHost('plugin:webview|set_webview_focus', { label: this.label });
  }

  /** The embedded browser surface never mounts GPUI-side drag hooks yet. */
  async onDragDropEvent(handler: (event: { payload: DragDropEvent }) => void): Promise<UnlistenFn> {
    return current.onDragDropEvent(handler);
  }

  private addLocalListener(event: string, handler: WebviewEventHandler): UnlistenFn {
    let group = this.listeners.get(event);
    if (!group) {
      group = new Set();
      this.listeners.set(event, group);
    }
    group.add(handler);
    return () => {
      group!.delete(handler);
      if (group!.size === 0) this.listeners.delete(event);
    };
  }

  private emitLocal(event: string, payload: unknown): void {
    const group = this.listeners.get(event);
    if (!group) return;
    const id = ++this.localEventSeq;
    for (const handler of [...group]) {
      try {
        handler({ event, id, payload });
      } catch {
        // A listener must not break delivery to the others.
      }
    }
  }
}

export { WebviewImpl as Webview };

export function getAllWebviews(): CurrentWebview[] {
  return [current];
}
