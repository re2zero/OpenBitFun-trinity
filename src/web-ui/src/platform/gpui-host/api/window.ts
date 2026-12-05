/**
 * Drop-in for `@tauri-apps/api/window` on the gpui-webview host.
 *
 * Window state lives in the host; every method is a thin `window.*` request.
 * Methods that only exist to drive native decorations/backdrops resolve
 * successfully as no-ops so UI code paths that set them stay unconditional.
 *
 * Multi-window (r7 T17): every webview is its own window. The host injects
 * `__OPENBITFUN_WINDOW_LABEL__` before the bundle runs, and the window events
 * are namespaced with that label on auxiliary faces so one window's bounds
 * never surface as another's. `getCurrentWindow()` keeps the Tauri contract:
 * one stable facade per page, with the real label.
 */
import { invokeHost } from '../runtime';
import type { UnlistenFn } from '../runtime';
import { LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize } from './dpi';

export { LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize };

/** The window label the host assigned to this page. */
function resolveWindowLabel(): string {
  if (typeof window === 'undefined') return 'main';
  const injected = (window as unknown as { __OPENBITFUN_WINDOW_LABEL__?: unknown })
    .__OPENBITFUN_WINDOW_LABEL__;
  if (typeof injected === 'string' && injected.length > 0) return injected;
  // Fallback for a page that missed the bootstrap script (reload, manual
  // navigation): derive the label from the window-kind query.
  const params = new URLSearchParams(window.location.search);
  const kind = params.get('openbitfunWindow');
  if (kind === 'agent-companion') return 'agent-companion-pet';
  if (kind === 'desktop-card') return `desktop-card-${params.get('cardId') ?? ''}`;
  if (kind === 'spotlight') return 'spotlight';
  return 'main';
}

const windowLabel = resolveWindowLabel();

/** The main face keeps the plain event names; auxiliary faces append their label. */
function windowEventName(name: string): string {
  return windowLabel === 'main' ? name : `${name}:${windowLabel}`;
}

/** Tauri's size/position unions (logical or physical) accepted by the setters. */
export type Size = LogicalSize | PhysicalSize;
export type Position = LogicalPosition | PhysicalPosition;

export interface Monitor {
  name: string | null;
  size: PhysicalSize;
  position: PhysicalPosition;
  scaleFactor: number;
}

export type CursorPosition = PhysicalPosition;

/** Tauri's Window interface, narrowed to what the web UI consumes. */
export interface Window {
  label: string;
  hide(): Promise<void>;
  show(): Promise<void>;
  close(): Promise<void>;
  setFocus(): Promise<void>;
  isVisible(): Promise<boolean>;
  isMinimized(): Promise<boolean>;
  isMaximized(): Promise<boolean>;
  isFullscreen(): Promise<boolean>;
  minimize(): Promise<void>;
  maximize(): Promise<void>;
  unmaximize(): Promise<void>;
  setFullscreen(fullscreen: boolean): Promise<void>;
  startDragging(): Promise<void>;
  startResizeDragging(direction?: unknown): Promise<void>;
  setTitle(title: string): Promise<void>;
  setSize(size: Size): Promise<void>;
  setPosition(position: Position): Promise<void>;
  setAlwaysOnTop(value: boolean): Promise<void>;
  setDecorations(value: boolean): Promise<void>;
  setResizable(value: boolean): Promise<void>;
  setSkipTaskbar(value: boolean): Promise<void>;
  setVisibleOnAllWorkspaces(value: boolean): Promise<void>;
  setTitleBarStyle(style: string): Promise<void>;
  setShadow(value: boolean): Promise<void>;
  outerSize(): Promise<PhysicalSize>;
  innerSize(): Promise<PhysicalSize>;
  outerPosition(): Promise<PhysicalPosition>;
  innerPosition(): Promise<PhysicalPosition>;
  scaleFactor(): Promise<number>;
  theme(): Promise<'light' | 'dark' | null>;
  onResized(handler: () => void): Promise<UnlistenFn>;
  onMoved(handler: () => void): Promise<UnlistenFn>;
  onFocusChanged(handler: (focused: boolean) => void): Promise<UnlistenFn>;
  onScaleChanged(handler: (payload: { scaleFactor: number; size: PhysicalSize }) => void): Promise<UnlistenFn>;
  onThemeChanged(handler: (theme: 'light' | 'dark' | null) => void): Promise<UnlistenFn>;
  onCloseRequested(handler: () => void): Promise<UnlistenFn>;
}

/** Size/position literals cross the IPC boundary as plain numbers. */
function encode(value: Size | Position): Record<string, number> {
  return { ...(value as unknown as Record<string, number>) };
}

async function request<T = void>(method: string, params?: unknown): Promise<T> {
  return invokeHost<T>(method, params);
}

function simple<A extends unknown[], T = void>(
  method: string,
  mapArgs: (...args: A) => unknown = () => null,
) {
  return (...args: A): Promise<T> => request<T>(method, mapArgs(...args));
}

const windowApi: Window = {
  label: windowLabel,
  hide: simple('window.hide'),
  show: simple('window.show'),
  close: simple('window.close'),
  setFocus: simple('window.setFocus'),
  isVisible: simple('window.isVisible', () => null),
  isMinimized: simple('window.isMinimized', () => null),
  isMaximized: simple('window.isMaximized', () => null),
  isFullscreen: simple('window.isFullscreen', () => null),
  minimize: simple('window.minimize'),
  maximize: simple('window.maximize'),
  unmaximize: simple('window.unmaximize'),
  setFullscreen: simple('window.setFullscreen', (fullscreen: boolean) => ({ fullscreen })),
  startDragging: simple('window.startDragging'),
  startResizeDragging: simple('window.startResizeDragging'),
  setTitle: simple('window.setTitle', (title: string) => ({ title })),
  setSize: simple('window.setSize', (size: Size) => ({ size: encode(size) })),
  setPosition: simple('window.setPosition', (position: Position) => ({ position: encode(position) })),
  setAlwaysOnTop: simple('window.setAlwaysOnTop', (alwaysOnTop: boolean) => ({ alwaysOnTop })),
  setDecorations: simple('window.setDecorations', (decorations: boolean) => ({ decorations })),
  setResizable: simple('window.setResizable', (resizable: boolean) => ({ resizable })),
  setSkipTaskbar: simple('window.setSkipTaskbar', (skip: boolean) => ({ skip })),
  setVisibleOnAllWorkspaces: simple('window.setVisibleOnAllWorkspaces', (visible: boolean) => ({ visible })),
  setTitleBarStyle: simple('window.setTitleBarStyle', (style: string) => ({ style })),
  setShadow: simple('window.setShadow', (shadow: boolean) => ({ shadow })),
  outerSize: async () => {
    const raw = await request<{ width: number; height: number }>('window.outerSize').catch(() => ({ width: 0, height: 0 }));
    return new PhysicalSize(raw.width, raw.height);
  },
  innerSize: async () => {
    const raw = await request<{ width: number; height: number }>('window.innerSize').catch(() => ({ width: 0, height: 0 }));
    return new PhysicalSize(raw.width, raw.height);
  },
  outerPosition: async () => {
    const raw = await request<{ x: number; y: number }>('window.outerPosition').catch(() => ({ x: 0, y: 0 }));
    return new PhysicalPosition(raw.x, raw.y);
  },
  innerPosition: async () => {
    const raw = await request<{ x: number; y: number }>('window.innerPosition').catch(() => ({ x: 0, y: 0 }));
    return new PhysicalPosition(raw.x, raw.y);
  },
  scaleFactor: async () => {
    const scale = await request<number>('window.scaleFactor').catch(() => 1);
    return typeof scale === 'number' && scale > 0 ? scale : 1;
  },
  theme: async () => {
    const theme = await request<'light' | 'dark' | null>('window.theme').catch(() => null);
    return theme === 'light' || theme === 'dark' ? theme : null;
  },
  onResized: async handler => listenWindowEvent('window:resized', handler),
  onMoved: async handler => listenWindowEvent('window:moved', handler),
  onFocusChanged: async handler =>
    listenWindowEvent('window:focus', (payload) => handler(Boolean((payload as { focused?: boolean })?.focused))),
  onScaleChanged: async handler => listenWindowEvent('window:scale', handler as (payload: unknown) => void),
  onThemeChanged: async handler => listenWindowEvent('window:theme', handler as (payload: unknown) => void),
  onCloseRequested: async handler => listenWindowEvent('window:close-requested', handler),
};

async function listenWindowEvent(event: string, handler: (payload: unknown) => void): Promise<UnlistenFn> {
  const { listen } = await import('./event');
  return listen(windowEventName(event), fired => handler(fired.payload));
}

/** One gpui host window per page; the object is a stable facade. */
export function getCurrentWindow(): Window {
  return windowApi;
}

/**
 * This host exposes the current window only: the page cannot enumerate other
 * OS windows through the Tauri contract here, and the in-app multi-window
 * surfaces (pet/cards/spotlight) address one another through host commands
 * and events, not through this list.
 */
export function getAllWindows(): Window[] {
  return [windowApi];
}

export async function currentMonitor(): Promise<Monitor | null> {
  const raw = await invokeHost<{
    name?: string | null;
    width?: number;
    height?: number;
    x?: number;
    y?: number;
    scaleFactor?: number;
  }>('window.currentMonitor').catch(() => null);
  if (!raw) {
    return null;
  }
  return {
    name: raw.name ?? null,
    size: new PhysicalSize(Number(raw.width ?? 0), Number(raw.height ?? 0)),
    position: new PhysicalPosition(Number(raw.x ?? 0), Number(raw.y ?? 0)),
    scaleFactor: Number(raw.scaleFactor ?? 1),
  };
}

export async function availableMonitors(): Promise<Monitor[]> {
  const monitor = await currentMonitor();
  return monitor ? [monitor] : [];
}

export async function primaryMonitor(): Promise<Monitor | null> {
  return currentMonitor();
}

export async function cursorPosition(): Promise<PhysicalPosition> {
  const raw = await invokeHost<{ x?: number; y?: number }>('window.cursorPosition').catch(() => null);
  return new PhysicalPosition(Number(raw?.x ?? 0), Number(raw?.y ?? 0));
}
