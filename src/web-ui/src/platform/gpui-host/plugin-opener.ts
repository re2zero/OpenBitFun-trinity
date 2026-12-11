/** Drop-in for `@tauri-apps/plugin-opener` on the gpui-webview host. */
import { invokeHost } from './runtime';

export async function openUrl(url: string): Promise<void> {
  await invokeHost('plugin:opener|openUrl', { url });
}

export async function openPath(path: string): Promise<void> {
  await invokeHost('plugin:opener|openPath', { path });
}

export async function revealItemInDir(path: string): Promise<void> {
  await invokeHost('plugin:opener|revealItemInDir', { path });
}
