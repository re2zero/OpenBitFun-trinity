/** Drop-in for `@tauri-apps/plugin-clipboard-manager` on the gpui-webview host. */
import { invokeHost } from './runtime';

export async function readText(): Promise<string> {
  const value = await invokeHost<string>('plugin:clipboard|readText').catch(() => null);
  return typeof value === 'string' ? value : '';
}

export async function writeText(text: string): Promise<void> {
  await invokeHost('plugin:clipboard|writeText', { text });
}

export async function readImage(): Promise<null> {
  return null;
}

export async function writeImage(): Promise<void> {
  throw new Error('gpui-host: writeImage is not implemented by the adapter');
}
