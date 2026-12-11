/** Drop-in for `@tauri-apps/api/app` on the gpui-webview host. */
import { invokeHost } from '../runtime';

export async function getVersion(): Promise<string> {
  const version = await invokeHost<string>('app.getVersion').catch(() => null);
  return typeof version === 'string' && version.length > 0 ? version : '0.0.0';
}

export async function getName(): Promise<string> {
  const name = await invokeHost<string>('app.getName').catch(() => null);
  return typeof name === 'string' && name.length > 0 ? name : 'OpenBitFun';
}

export async function getTauriVersion(): Promise<string> {
  return '2.0.0';
}

export async function hide(): Promise<void> {
  await invokeHost('app.hide').catch(() => undefined);
}

export async function show(): Promise<void> {
  await invokeHost('app.show').catch(() => undefined);
}
