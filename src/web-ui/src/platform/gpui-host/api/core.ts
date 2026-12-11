/** Drop-in for `@tauri-apps/api/core` on the gpui-webview host. */
import { hasGpuiHost, invokeHost } from '../runtime';

export type InvokeArgs = Record<string, unknown> | number[] | ArrayBuffer | Uint8Array | undefined;

/**
 * Command bridge: one host request per `invoke`. The host maps `cmd` to its
 * own handler; unknown commands answer `null` so startup paths can probe
 * optional capabilities without aborting.
 */
export function invoke<T = unknown>(
  cmd: string,
  args?: InvokeArgs,
  _options?: { headers?: Record<string, string> },
): Promise<T> {
  return invokeHost<T>('invoke', { cmd, args: args ?? null });
}

export function isTauri(): boolean {
  return hasGpuiHost();
}

/** Local files are served by the same custom scheme as the page in this host. */
export function convertFileSrc(filePath: string, protocol = 'asset'): string {
  return `${protocol}://localhost/${encodeURIComponent(filePath)}`;
}
