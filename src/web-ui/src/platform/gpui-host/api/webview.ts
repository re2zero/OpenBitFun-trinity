/**
 * Drop-in for `@tauri-apps/api/webview` on the gpui-webview host.
 *
 * The gpui host embeds one native webview created by the Rust side; creating
 * additional child webviews (`new Webview(...)`, used by the embedded browser
 * scene) has no host adapter yet, so it fails loudly instead of silently
 * pretending. Drag-drop and focus calls are routed to the host.
 */
import { invokeHost, type UnlistenFn } from '../runtime';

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
  label: 'main',
  setFocus: () => invokeHost('webview.setFocus'),
  onDragDropEvent: async handler => {
    const { listen } = await import('./event');
    return listen<DragDropEvent>('webview:drag-drop', fired => handler({ payload: fired.payload }));
  },
};

export function getCurrentWebview(): CurrentWebview {
  return current;
}

export function getAllWebviews(): CurrentWebview[] {
  return [current];
}

/**
 * Child webview creation is not part of this host. The embedded browser scene
 * reaches this path only when the user opens it; report the unsupported
 * capability instead of installing a broken native view.
 */
export class WebviewImpl {
  constructor() {
    throw new Error('gpui-host: child webviews are not supported by the adapter');
  }
}

export { WebviewImpl as Webview };
